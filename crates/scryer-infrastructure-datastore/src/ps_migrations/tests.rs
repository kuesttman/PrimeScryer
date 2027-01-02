//! Behaviour of the PrimeScryer migration track on both engines.
//!
//! Runner tests use `TEST_TRACK`, a registry that never ships, so they hold
//! whatever the production registry contains. Tests that open the database
//! through the services use the production registry, `PS_MIGRATIONS`.
//! PostgreSQL tests return early without `SCRYER_TEST_POSTGRES_URL` and give
//! each test its own schema.

use std::collections::BTreeSet;

use scryer_application::{AppError, RefusalFactValue};
use sqlx::SqlitePool;
use sqlx::sqlite::SqlitePoolOptions;

use super::{
    CHECKSUM_ALGO, LEDGER_TABLE, MIGRATION_TRACK, OBJECT_PREFIX, PS_MIGRATIONS, PsMigration,
    validate_registry,
};
use crate::MigrationMode;
use crate::error_reasons::{
    DATASTORE_DATABASE_MIGRATION_CHECK_FAILED, DATASTORE_MIGRATION_APPLY_FAILED,
    DATASTORE_MIGRATION_CHECKSUM_MISMATCH, DATASTORE_MIGRATION_LEDGER_GAP,
    DATASTORE_MIGRATION_VERSION_TOO_NEW, DATASTORE_MIGRATION_VERSION_UNKNOWN,
};
use crate::sqlite::SqliteServices;

mod acquisition_sources;
mod agent;
mod catalog_sources;
mod file_journal;
mod identify;
mod maintenance_indexes;

/// One `ps_schema_migrations` row as `(checksum, checksum_algo, description)`.
type LedgerRow = (Vec<u8>, String, String);

// ---------------------------------------------------------------------------
// Test registry
// ---------------------------------------------------------------------------

const TEST_WIDGETS: PsMigration = PsMigration {
    version: 1,
    description: "test_widgets",
    sqlite: "CREATE TABLE ps_test_widgets (id TEXT PRIMARY KEY NOT NULL, name TEXT NOT NULL);\nCREATE INDEX ps_idx_test_widgets_name ON ps_test_widgets (name);",
    postgres: "CREATE TABLE ps_test_widgets (id text PRIMARY KEY NOT NULL, name text NOT NULL);\nCREATE INDEX ps_idx_test_widgets_name ON ps_test_widgets (name);",
};

const TEST_GADGETS: PsMigration = PsMigration {
    version: 2,
    description: "test_gadgets",
    sqlite: "CREATE TABLE ps_test_gadgets (id TEXT PRIMARY KEY NOT NULL, widget_id TEXT NOT NULL REFERENCES ps_test_widgets (id) ON DELETE CASCADE);\nCREATE INDEX ps_idx_test_gadgets_widget ON ps_test_gadgets (widget_id);",
    postgres: "CREATE TABLE ps_test_gadgets (id text PRIMARY KEY NOT NULL, widget_id text NOT NULL REFERENCES ps_test_widgets (id) ON DELETE CASCADE);\nCREATE INDEX ps_idx_test_gadgets_widget ON ps_test_gadgets (widget_id);",
};

/// Creates a table and then fails, so the test can prove the transaction
/// leaves neither the table nor a ledger row behind.
const TEST_BROKEN: PsMigration = PsMigration {
    version: 2,
    description: "test_broken",
    sqlite: "CREATE TABLE ps_test_broken (id TEXT PRIMARY KEY NOT NULL);\nINSERT INTO ps_test_missing (id) VALUES ('x');",
    postgres: "CREATE TABLE ps_test_broken (id text PRIMARY KEY NOT NULL);\nINSERT INTO ps_test_missing (id) VALUES ('x');",
};

/// Version 2 whose SQL succeeds and whose ledger row is written, but whose
/// commit fails: the self-reference is checked only at commit.
const TEST_DEFERRED: PsMigration = PsMigration {
    version: 2,
    description: "test_deferred",
    sqlite: "CREATE TABLE ps_test_deferred (id TEXT PRIMARY KEY NOT NULL, parent_id TEXT REFERENCES ps_test_deferred (id) DEFERRABLE INITIALLY DEFERRED);\nINSERT INTO ps_test_deferred (id, parent_id) VALUES ('child', 'missing-parent');",
    postgres: "CREATE TABLE ps_test_deferred (id text PRIMARY KEY NOT NULL, parent_id text REFERENCES ps_test_deferred (id) DEFERRABLE INITIALLY DEFERRED);\nINSERT INTO ps_test_deferred (id, parent_id) VALUES ('child', 'missing-parent');",
};

const TEST_TRACK: &[PsMigration] = &[TEST_WIDGETS, TEST_GADGETS];

/// Checksums of released migrations, `(version, BLAKE3 hex)`. A released
/// migration is immutable: editing its SQL or description breaks every
/// installed ledger. Append the checksum when a migration ships.
const RELEASED_CHECKSUMS: &[(i64, &str)] = &[
    (
        1,
        "d396fbc8deb2dce5f4275364ad9dd087615e8f5c01e932f3fa634f95a5ce0e5a",
    ),
    (
        2,
        "2f3ed3d4c5f884046c09483e1b1ba035b265100b7402de60053dfe98aee71075",
    ),
    (
        3,
        "dc7341f59e0abad6862f34697c52568567b8c7663096fa3ea6ec1cbeb3cace12",
    ),
    (
        4,
        "92cb9a9063451ac175add3f3f5c04cabe95b5fe51b303b0653409239d11c87eb",
    ),
    (
        5,
        "59e51113f685c12c71b8707d45a9b40c678304619b824758e1010f44f122e66f",
    ),
    (
        6,
        "0dd3cfe525bf51a2e42573a945fb44e8534250051c4323f4aa0c26a38824c662",
    ),
    (
        7,
        "71476b337abb1b3ea66aa0be7a6ea7a0159cc5a84845368ad4fd8e899ea314e5",
    ),
    (
        8,
        "06a8087c1206831f7fb12c76deec777732a295aec9d9a7dffcd734dac5ffaef5",
    ),
    (
        9,
        "ab6695ebda34fe54c44dbdf6cbfcf104a9065ac8db882e2671ee890295514e3f",
    ),
    (
        10,
        "cbe603532edb2856fa6fc4e97c03754de29931203ba0fc67e07a2e06864097ce",
    ),
    (
        11,
        "1fe18f435d2597232472e6966a8895a538633db870071113f1908379ff486ef1",
    ),
    (
        12,
        "42ce902d6b350e86fb11cbe17f86bee276a4a4035811578737d0f4b7530d189a",
    ),
    (
        13,
        "209e98e840566c72da161830651de8a6a9e5061e8ed49868e6efda411588974b",
    ),
    (
        14,
        "6cc5ab315519013ef0dc55acdae473d73d3db71251851cbeeda1bdb24c24bef4",
    ),
    (
        15,
        "ccd2156bfa232b907096c45712755dd9cf2c9c7be68caaececddfa60ab0364a2",
    ),
    (
        16,
        "e8903420a9b3c8498113b44f051e1584d3a8b7a4953631fed44c2cd6ccf7f3f0",
    ),
    (
        17,
        "103754dfe671bb31a9e79eedc50dabaaa7c59b26727233b97e73a5ef3d7ec052",
    ),
    (
        18,
        "ad45297977cdcb5a95a1e8beb4c0c684061c4756d4aff5ff16824e03aee107c2",
    ),
    (
        19,
        "424fa8ecc62f332d0e89cee7b3305f3364f87f976b9f2b3f7b0bdbd4f2a7271d",
    ),
    (
        20,
        "6263456ee1b890edc463395ff1d95c6eb2d8a1c75e6a89bd0e873dfec5407f77",
    ),
    (
        21,
        "3e06473ae27e2506f0187d8807ca7e8a7c4416b44459938391978e5e2f5b230b",
    ),
    (
        22,
        "a85244d1e0cf46290e57a2ff4825826eeb4795fea4fcfaf6776b0f8c802c9078",
    ),
    (
        23,
        "c49d91bf5f1df33783ae6bb62f708d6ffc52ecd5031d9110c331e0876b03576f",
    ),
    (
        24,
        "1f78a74079f93fee06f2e2a3a7bd4f59ca9db5b80434a1d0cef37ab680c1380a",
    ),
    (
        25,
        "d1a5d99bbd9afc4b66d116d99e982998dc4098cc7c12dd1ebb943d98444a2f3d",
    ),
    (
        26,
        "e6d82970955cc983f511ac47b5e6a70f6fe16520f40102de4695840e299a2437",
    ),
    (
        27,
        "6e5148701f55ce29227caa7961294b349227752bb44bbcd9040737b325066641",
    ),
    (
        28,
        "9a965e8111853915c925013f66709e628f64236f83f3263409db0344dcb82f94",
    ),
    (
        29,
        "e5e7fe57b25ca400142b39c837fe7bd61d509a3a50c62206dd563593fa9026d9",
    ),
    (
        30,
        "4b0454858b5d45a2c86a0f1e45052546d6f002d3e44e6df06c0f98aeb82a0a0a",
    ),
    (
        31,
        "7b74f8c18585a3dc05e5a80ab7d67bcafeca217478c5e3eff648a91fe5d44b7c",
    ),
    (
        32,
        "41c7eba58c2741495f1e5c281fdaa1f4763e7b83afe1265b959ebaa6fac82757",
    ),
    (
        33,
        "7e2fb26dcf62d0e781a5c1c1e4c8318cdfba685c909f948a5299e1426612bbf7",
    ),
    (
        34,
        "cbc45b42d0df3837d538bd9684f1f3631ef9c4ad8c8839fbeb6a47d023b034d7",
    ),
    (
        35,
        "be98a21b222e0d171f855306c81312484ed2ec870318867153c5e1f8e8541a28",
    ),
    (
        36,
        "3c03b00101eca6ee33c7b101e083313e1a14da7e43b3e68de2f0719f93165c84",
    ),
    (
        37,
        "dde658a8954fe32f333efed820311e19b9aa4b749c198768e4f80f31e299cb50",
    ),
    (
        38,
        "9b24839049ba28e5a897f962deab3c7157a8bb28be768e7b9fbeb8011ce69256",
    ),
    (
        39,
        "68f01fc7486278e580f3a680553975d113f45585a1802a3ff595cb742dcd30d2",
    ),
    (
        40,
        "85efc740ccffda0d787cfc0b99b320c573961270ede72819e4b51b140aa59b84",
    ),
    (
        41,
        "43e2c02458ae562a7d8792c0c072d8fd4c4d44715b4d1db7411d0fbb7ad3a0b9",
    ),
    (
        42,
        "b5bc0b80ee3064cca1805199b253fa87dba7808deb951e62db8c47c13754ad52",
    ),
];

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn to_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn registry_rows(registry: &[PsMigration]) -> Vec<(i64, String)> {
    registry
        .iter()
        .map(|migration| (migration.version, migration.description.to_string()))
        .collect()
}

fn assert_track_fact(error: &AppError) {
    let track = error
        .refusal_facts()
        .iter()
        .find(|fact| fact.key == "migrationTrack")
        .unwrap_or_else(|| panic!("refusal must name its track: {error:?}"));
    assert_eq!(
        track.value,
        RefusalFactValue::Text(MIGRATION_TRACK.to_string())
    );
}

fn listed_fact(error: &AppError, key: &str) -> Vec<String> {
    match error
        .refusal_facts()
        .iter()
        .find(|fact| fact.key == key)
        .map(|fact| &fact.value)
    {
        Some(RefusalFactValue::List(values)) => values.clone(),
        other => panic!("expected list fact {key}, found {other:?} in {error:?}"),
    }
}

fn assert_ledger_refusal(error: &AppError, reason: &str, migrations: &[&str]) {
    assert_eq!(error.reason(), Some(reason), "{error:?}");
    assert_track_fact(error);
    assert_eq!(listed_fact(error, "migrations"), migrations, "{error:?}");
}

fn assert_apply_failure(error: &AppError, version: i64, key: &str) {
    assert_eq!(
        error.reason(),
        Some(DATASTORE_MIGRATION_APPLY_FAILED),
        "{error:?}"
    );
    assert_track_fact(error);
    let fact = error
        .refusal_facts()
        .iter()
        .find(|fact| fact.key == "migrationVersion")
        .unwrap_or_else(|| panic!("apply failure names its version: {error:?}"));
    assert_eq!(fact.value, RefusalFactValue::Text(version.to_string()));
    assert_eq!(listed_fact(error, "migrations"), [key], "{error:?}");
}

fn assert_gap_refusal(error: &AppError, missing: &[&str]) {
    assert_eq!(
        error.reason(),
        Some(DATASTORE_MIGRATION_LEDGER_GAP),
        "{error:?}"
    );
    assert_track_fact(error);
    assert_eq!(
        listed_fact(error, "missingMigrations"),
        missing,
        "{error:?}"
    );
}

fn assert_pending_refusal(error: &AppError, pending: &[&str]) {
    assert_eq!(
        error.validation_reason(),
        Some(DATASTORE_DATABASE_MIGRATION_CHECK_FAILED),
        "{error:?}"
    );
    assert_track_fact(error);
    assert_eq!(
        listed_fact(error, "pendingMigrations"),
        pending,
        "{error:?}"
    );
}

async fn memory_pool() -> SqlitePool {
    // One connection that never expires: the database lives in it.
    SqlitePoolOptions::new()
        .max_connections(1)
        .min_connections(1)
        .idle_timeout(None)
        .max_lifetime(None)
        .test_before_acquire(false)
        .connect("sqlite::memory:")
        .await
        .expect("in-memory SQLite pool")
}

async fn file_pool(path: &std::path::Path) -> SqlitePool {
    SqlitePoolOptions::new()
        .max_connections(1)
        .connect(&crate::sqlite_url_with_create(&path.to_string_lossy()))
        .await
        .expect("file SQLite pool")
}

async fn sqlite_ledger(pool: &SqlitePool) -> Vec<(i64, String)> {
    sqlx::query_as("SELECT version, description FROM ps_schema_migrations ORDER BY version")
        .fetch_all(pool)
        .await
        .expect("read the PrimeScryer ledger")
}

async fn sqlite_table_exists(pool: &SqlitePool, table: &str) -> bool {
    let count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?1")
            .bind(table)
            .fetch_one(pool)
            .await
            .expect("read sqlite_master");
    count == 1
}

/// `(checksum, checksum_algo, description)` of one ledger row.
async fn sqlite_ledger_row(pool: &SqlitePool, version: i64) -> LedgerRow {
    sqlx::query_as(
        "SELECT checksum, checksum_algo, description FROM ps_schema_migrations WHERE version = ?1",
    )
    .bind(version)
    .fetch_one(pool)
    .await
    .expect("read one ledger row")
}

async fn sqlite_upstream_max(pool: &SqlitePool) -> i64 {
    sqlx::query_scalar("SELECT MAX(version) FROM _sqlx_migrations")
        .fetch_one(pool)
        .await
        .expect("read the upstream ledger")
}

fn upstream_max_version() -> i64 {
    crate::migrations::embedded_catalog()
        .expect("embedded upstream catalog")
        .max_version()
}

// ---------------------------------------------------------------------------
// Static guards over the SQL of the track
// ---------------------------------------------------------------------------

/// Tokens of `sql` for the guard: lowercased words and quoted identifiers,
/// `<string>` and `<number>` placeholders, and punctuation. Comments are
/// dropped. Enough to read the statements the track accepts; not a parser.
fn sql_tokens(sql: &str) -> Vec<String> {
    let bytes = sql.as_bytes();
    let mut tokens = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'-' if bytes.get(i + 1) == Some(&b'-') => {
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
            }
            b'/' if bytes.get(i + 1) == Some(&b'*') => {
                i += 2;
                while i + 1 < bytes.len() && &bytes[i..i + 2] != b"*/" {
                    i += 1;
                }
                i += 2;
            }
            b'\'' => {
                i += 1;
                while i < bytes.len() {
                    if bytes[i] == b'\'' {
                        if bytes.get(i + 1) == Some(&b'\'') {
                            i += 2;
                            continue;
                        }
                        break;
                    }
                    i += 1;
                }
                i += 1;
                tokens.push("<string>".to_string());
            }
            b'$' => {
                // A PostgreSQL dollar-quoted string, or a `$1` parameter.
                let mut tag_end = i + 1;
                while tag_end < bytes.len()
                    && (bytes[tag_end].is_ascii_alphanumeric() || bytes[tag_end] == b'_')
                {
                    tag_end += 1;
                }
                if bytes.get(tag_end) == Some(&b'$') {
                    let tag = &sql[i..=tag_end];
                    let body = tag_end + 1;
                    i = sql[body..]
                        .find(tag)
                        .map_or(bytes.len(), |offset| body + offset + tag.len());
                    tokens.push("<string>".to_string());
                } else {
                    tokens.push("$".to_string());
                    i += 1;
                }
            }
            open @ (b'"' | b'`' | b'[') => {
                let close = if open == b'[' { b']' } else { open };
                let start = i + 1;
                i = start;
                while i < bytes.len() && bytes[i] != close {
                    i += 1;
                }
                tokens.push(sql[start..i.min(bytes.len())].to_ascii_lowercase());
                i += 1;
            }
            byte if byte.is_ascii_digit() => {
                while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'.') {
                    i += 1;
                }
                tokens.push("<number>".to_string());
            }
            byte if byte.is_ascii_alphabetic() || byte == b'_' => {
                let start = i;
                // Both engines accept `$` inside an identifier, so `c$q$` is
                // one name, never the start of a dollar-quoted string.
                while i < bytes.len()
                    && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_' || bytes[i] == b'$')
                {
                    i += 1;
                }
                let word = &sql[start..i];
                if word.eq_ignore_ascii_case("e") && bytes.get(i) == Some(&b'\'') {
                    // E'...': a backslash escapes the next byte, so `\'` does
                    // not end the string.
                    i += 1;
                    while i < bytes.len() {
                        match bytes[i] {
                            b'\\' => i += 2,
                            b'\'' if bytes.get(i + 1) == Some(&b'\'') => i += 2,
                            b'\'' => break,
                            _ => i += 1,
                        }
                    }
                    i += 1;
                    tokens.push("<string>".to_string());
                } else {
                    tokens.push(word.to_ascii_lowercase());
                }
            }
            byte if byte.is_ascii_whitespace() => i += 1,
            _ => {
                let start = i;
                i += 1;
                while i < bytes.len() && !sql.is_char_boundary(i) {
                    i += 1;
                }
                tokens.push(sql[start..i].to_string());
            }
        }
    }
    tokens
}

/// The statements of `sql`, split on top-level semicolons.
fn sql_statements(sql: &str) -> Vec<Vec<String>> {
    let mut statements = Vec::new();
    let mut current = Vec::new();
    let mut depth = 0_usize;
    for token in sql_tokens(sql) {
        match token.as_str() {
            "(" => depth += 1,
            ")" => depth = depth.saturating_sub(1),
            ";" if depth == 0 => {
                if !current.is_empty() {
                    statements.push(std::mem::take(&mut current));
                }
                continue;
            }
            _ => {}
        }
        current.push(token);
    }
    if !current.is_empty() {
        statements.push(current);
    }
    statements
}

fn word_at(tokens: &[String], index: usize) -> &str {
    tokens.get(index).map(String::as_str).unwrap_or("")
}

/// The index after `phrase` when `phrase` starts at `index`, else `index`.
fn skip_phrase(tokens: &[String], index: usize, phrase: &[&str]) -> usize {
    let present = phrase
        .iter()
        .enumerate()
        .all(|(offset, expected)| word_at(tokens, index + offset) == *expected);
    if present { index + phrase.len() } else { index }
}

fn is_name(token: &str) -> bool {
    token
        .bytes()
        .next()
        .is_some_and(|byte| byte.is_ascii_alphabetic() || byte == b'_')
}

/// Checks the object name at `index`: a plain `ps_` name, not
/// schema-qualified. Returns the index after the name.
fn check_target(
    tokens: &[String],
    index: usize,
    what: &str,
    violations: &mut Vec<String>,
) -> usize {
    let name = word_at(tokens, index);
    if !is_name(name) {
        violations.push(format!("{what}: expected a name, found {name:?}"));
        return index + 1;
    }
    if word_at(tokens, index + 1) == "." {
        violations.push(format!(
            "{what} {name}.{} is schema-qualified",
            word_at(tokens, index + 2)
        ));
        return index + 3;
    }
    if !name.starts_with(OBJECT_PREFIX) {
        violations.push(format!("{what} {name} does not start with {OBJECT_PREFIX}"));
    }
    if name == LEDGER_TABLE {
        violations.push(format!(
            "{what} {name} is the track's ledger; only the runner writes it"
        ));
    }
    index + 1
}

/// Words that end a table reference in a FROM list instead of aliasing it.
const NOT_AN_ALIAS: &[&str] = &[
    "where",
    "on",
    "join",
    "inner",
    "left",
    "right",
    "full",
    "cross",
    "natural",
    "group",
    "order",
    "limit",
    "offset",
    "returning",
    "union",
    "except",
    "intersect",
    "set",
    "values",
    "select",
    "using",
    "having",
    "window",
    "do",
];

fn check_create(tokens: &[String], violations: &mut Vec<String>, created: &mut Vec<String>) {
    let unique = word_at(tokens, 1) == "unique";
    let kind = if unique { 2 } else { 1 };
    match word_at(tokens, kind) {
        "table" if !unique => {
            let name = skip_phrase(tokens, kind + 1, &["if", "not", "exists"]);
            let after = check_target(tokens, name, "created table", violations);
            let table = word_at(tokens, name);
            if word_at(tokens, after) == "(" {
                check_table_body(tokens, after, table, violations);
            } else {
                violations.push(format!("CREATE TABLE {table} must list its columns"));
            }
            created.push(table.to_string());
        }
        "index" => {
            let name = skip_phrase(tokens, kind + 1, &["if", "not", "exists"]);
            let after = check_target(tokens, name, "created index", violations);
            if word_at(tokens, after) == "on" {
                check_target(tokens, after + 1, "indexed table", violations);
            } else {
                violations.push("CREATE INDEX must name its table with ON".to_string());
            }
        }
        other => violations.push(format!("CREATE {other} is not accepted by the track")),
    }
}

/// The index of the `)` that closes the `(` at `open`.
fn closing_paren(tokens: &[String], open: usize) -> Option<usize> {
    let mut depth = 0_usize;
    for (index, token) in tokens.iter().enumerate().skip(open) {
        match token.as_str() {
            "(" => depth += 1,
            ")" => {
                depth -= 1;
                if depth == 0 {
                    return Some(index);
                }
            }
            _ => {}
        }
    }
    None
}

/// `tokens`, split on commas outside parentheses.
fn top_level_parts(tokens: &[String]) -> Vec<&[String]> {
    let mut parts = Vec::new();
    let mut depth = 0_usize;
    let mut start = 0;
    for (index, token) in tokens.iter().enumerate() {
        match token.as_str() {
            "(" => depth += 1,
            ")" => depth = depth.saturating_sub(1),
            "," if depth == 0 => {
                parts.push(&tokens[start..index]);
                start = index + 1;
            }
            _ => {}
        }
    }
    parts.push(&tokens[start..]);
    parts
}

/// The column list of `CREATE TABLE` and what follows it. The list must not
/// copy another table (`LIKE`), and nothing may follow it but the SQLite
/// table options `WITHOUT ROWID` and `STRICT`: `INHERITS`, `PARTITION BY`,
/// `WITH`, `TABLESPACE` and the rest are refused.
fn check_table_body(tokens: &[String], open: usize, table: &str, violations: &mut Vec<String>) {
    let Some(close) = closing_paren(tokens, open) else {
        violations.push(format!(
            "CREATE TABLE {table} does not close its column list"
        ));
        return;
    };
    for element in top_level_parts(&tokens[open + 1..close]) {
        if element.first().is_some_and(|word| word == "like") {
            violations.push(format!(
                "CREATE TABLE {table} (LIKE ...) copies another table"
            ));
        }
    }
    let tail = &tokens[close + 1..];
    if tail.is_empty() {
        return;
    }
    for option in top_level_parts(tail) {
        let accepted = matches!(
            option
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>()
                .as_slice(),
            ["without", "rowid"] | ["strict"]
        );
        if !accepted {
            violations.push(format!(
                "CREATE TABLE {table} ... {} is not accepted by the track",
                option.join(" ")
            ));
        }
    }
}

/// Table constraints that `ADD` must introduce with `CONSTRAINT name`, so a
/// clause like `ADD UNIQUE (...)` is never read as a column.
const CONSTRAINT_WORDS: &[&str] = &["check", "unique", "primary", "foreign", "exclude"];

/// One subcommand of `ALTER TABLE`, from the accepted list:
/// `ADD [COLUMN] name ...`, `ADD CONSTRAINT ...`, `DROP COLUMN ...` and
/// `ALTER [COLUMN] name` with `SET DEFAULT`, `DROP DEFAULT`, `SET NOT NULL`,
/// `DROP NOT NULL`, `TYPE` or `SET DATA TYPE`.
fn alter_clause_is_accepted(clause: &[String]) -> bool {
    let word = move |index: usize| word_at(clause, index);
    match word(0) {
        "add" => match word(1) {
            "constraint" => is_name(word(2)),
            "column" => {
                let name = skip_phrase(clause, 2, &["if", "not", "exists"]);
                is_name(word(name))
            }
            column => is_name(column) && !CONSTRAINT_WORDS.contains(&column),
        },
        "drop" => word(1) == "column",
        "alter" => {
            let column = if word(1) == "column" { 2 } else { 1 };
            is_name(word(column))
                && matches!(
                    (word(column + 1), word(column + 2), word(column + 3)),
                    ("set", "default", _)
                        | ("drop", "default", _)
                        | ("set", "not", "null")
                        | ("drop", "not", "null")
                        | ("type", _, _)
                        | ("set", "data", "type")
                )
        }
        _ => false,
    }
}

/// `ALTER TABLE` on a `ps_` table, with every comma-separated subcommand
/// from the accepted list. Renames, inheritance, partitions, triggers,
/// replication, ownership and schema moves are refused.
fn check_alter_table(tokens: &[String], violations: &mut Vec<String>) {
    let name = skip_phrase(tokens, 2, &["if", "exists"]);
    let first = check_target(tokens, name, "altered table", violations);
    for clause in top_level_parts(&tokens[first.min(tokens.len())..]) {
        if !alter_clause_is_accepted(clause) {
            violations.push(format!(
                "ALTER TABLE ... {} is not accepted by the track",
                clause.iter().take(3).cloned().collect::<Vec<_>>().join(" ")
            ));
        }
    }
}

fn check_drop(tokens: &[String], violations: &mut Vec<String>) {
    let kind = word_at(tokens, 1).to_string();
    let what = format!("dropped {kind}");
    let mut index = skip_phrase(tokens, 2, &["if", "exists"]);
    loop {
        index = check_target(tokens, index, &what, violations);
        if word_at(tokens, index) != "," {
            break;
        }
        index += 1;
    }
    match word_at(tokens, index) {
        "" | "restrict" => {}
        other => violations.push(format!(
            "DROP {kind} ... {other} is not accepted by the track"
        )),
    }
}

/// Every table a DML statement reads or writes through FROM, JOIN or
/// DELETE ... USING is a `ps_` table, subqueries included.
fn check_read_sources(tokens: &[String], violations: &mut Vec<String>) {
    for index in 0..tokens.len() {
        let source = matches!(word_at(tokens, index), "from" | "join")
            || (word_at(tokens, index) == "using" && word_at(tokens, 0) == "delete");
        if !source {
            continue;
        }
        let mut next = index + 1;
        loop {
            let mut open = next;
            while word_at(tokens, open) == "(" {
                open += 1;
            }
            if open > next && matches!(word_at(tokens, open), "select" | "values" | "with") {
                // A subquery: its own FROM is checked where it appears.
                break;
            }
            // A parenthesised name, `FROM (titles)`, is still a table.
            let parens = open - next;
            next = check_target(tokens, open, "table read by the statement", violations);
            for _ in 0..parens {
                if word_at(tokens, next) == ")" {
                    next += 1;
                }
            }
            if word_at(tokens, next) == "as" {
                next += 1;
            }
            let alias = word_at(tokens, next);
            if is_name(alias) && !NOT_AN_ALIAS.contains(&alias) {
                next += 1;
            }
            if word_at(tokens, next) != "," {
                break;
            }
            next += 1;
        }
    }
}

/// Checks one statement against the grammar the track accepts:
/// `CREATE TABLE`, `CREATE [UNIQUE] INDEX`, `ALTER TABLE`, `DROP TABLE`,
/// `DROP INDEX`, `INSERT`, `UPDATE` and `DELETE`, each on `ps_` objects only.
/// Anything else, transaction control included, is refused.
fn check_statement(tokens: &[String], violations: &mut Vec<String>, created: &mut Vec<String>) {
    match (word_at(tokens, 0), word_at(tokens, 1)) {
        ("create", _) => check_create(tokens, violations, created),
        ("alter", "table") => check_alter_table(tokens, violations),
        ("drop", "table" | "index") => check_drop(tokens, violations),
        ("insert", _) => {
            let into = if word_at(tokens, 1) == "or" { 3 } else { 1 };
            if word_at(tokens, into) == "into" {
                check_target(tokens, into + 1, "insert target", violations);
            } else {
                violations.push("INSERT must be INSERT INTO a ps_ table".to_string());
            }
        }
        ("update", _) => {
            let target = if word_at(tokens, 1) == "or" { 3 } else { 1 };
            check_target(tokens, target, "update target", violations);
        }
        ("delete", "from") => {
            check_target(tokens, 2, "delete target", violations);
        }
        _ => violations.push(format!(
            "statement not accepted by the track: {}",
            tokens.iter().take(3).cloned().collect::<Vec<_>>().join(" ")
        )),
    }
    for (index, token) in tokens.iter().enumerate() {
        if token == "references" {
            check_target(tokens, index + 1, "referenced table", violations);
        }
        // CASCADE is accepted only as a foreign key action.
        if token == "cascade"
            && !matches!(word_at(tokens, index.wrapping_sub(1)), "delete" | "update")
        {
            violations.push(
                "CASCADE outside a foreign key action reaches objects outside the statement"
                    .to_string(),
            );
        }
    }
    if matches!(word_at(tokens, 0), "insert" | "update" | "delete") {
        check_read_sources(tokens, violations);
    }
}

/// Checks every statement of `sql`. Returns the violations and the tables the
/// SQL creates.
fn ps_sql_check(sql: &str) -> (Vec<String>, Vec<String>) {
    let mut violations = Vec::new();
    let mut created_tables = Vec::new();
    for statement in sql_statements(sql) {
        check_statement(&statement, &mut violations, &mut created_tables);
    }
    (violations, created_tables)
}

/// Tables the production registry creates, from its SQLite files.
pub(super) fn registered_tables() -> BTreeSet<String> {
    PS_MIGRATIONS
        .iter()
        .flat_map(|migration| ps_sql_check(migration.sqlite).1)
        .collect()
}

fn assert_track_sql_is_confined(registry: &[PsMigration]) {
    for migration in registry {
        for (engine, sql) in [
            ("sqlite", migration.sqlite),
            ("postgres", migration.postgres),
        ] {
            assert!(
                !sql.trim().is_empty(),
                "{} has no {engine} SQL",
                migration.key()
            );
            let (violations, _) = ps_sql_check(sql);
            assert!(
                violations.is_empty(),
                "{} ({engine}) leaves the ps_ namespace: {violations:?}",
                migration.key()
            );
            // The upstream primary-key guard exempts versions up to 0211;
            // the track numbers from 1, so it is checked as a post-0211 file.
            crate::migrations::assets::key_constraints::validate(i64::MAX, &migration.key(), sql)
                .unwrap_or_else(|error| panic!("{error}"));
        }
        let (_, sqlite_tables) = ps_sql_check(migration.sqlite);
        let (_, postgres_tables) = ps_sql_check(migration.postgres);
        assert_eq!(
            sqlite_tables,
            postgres_tables,
            "{} must create the same tables on both engines",
            migration.key()
        );
    }
}

#[test]
fn production_registry_is_contiguous_and_confined_to_ps_objects() {
    validate_registry(PS_MIGRATIONS).expect("production registry shape");
    assert_track_sql_is_confined(PS_MIGRATIONS);
}

#[test]
fn test_registry_passes_the_same_guards() {
    validate_registry(TEST_TRACK).expect("test registry shape");
    assert_track_sql_is_confined(TEST_TRACK);
    assert_track_sql_is_confined(&[TEST_BROKEN, TEST_DEFERRED]);
    assert!(
        PS_MIGRATIONS
            .iter()
            .all(|migration| !migration.description.starts_with("test_")),
        "test migrations never ship in the production registry"
    );
}

#[test]
fn sql_guard_refuses_what_the_track_does_not_accept() {
    for sql in [
        // Objects outside the prefix or outside the schema.
        "CREATE TABLE widgets (id TEXT PRIMARY KEY NOT NULL);",
        "CREATE TABLE IF NOT EXISTS main.ps_widgets (id TEXT PRIMARY KEY NOT NULL);",
        "CREATE INDEX ps_idx_titles_name ON titles (name);",
        "CREATE INDEX ps_idx_widgets_id ON public.ps_widgets (id);",
        "CREATE UNIQUE INDEX idx_ps_widgets ON ps_widgets (id);",
        "CREATE TABLE ps_widgets (id TEXT PRIMARY KEY NOT NULL, title_id TEXT REFERENCES titles (id));",
        "ALTER TABLE titles ADD COLUMN ps_flag INTEGER;",
        "ALTER TABLE ps_widgets ADD COLUMN title_id TEXT REFERENCES titles (id);",
        "DROP TABLE IF EXISTS titles;",
        "DROP INDEX idx_titles_name;",
        "INSERT INTO settings_values (id) VALUES ('x');",
        "INSERT OR IGNORE INTO settings_values (id) VALUES ('x');",
        "UPDATE titles SET name = 'x';",
        "DELETE FROM titles;",
        // Transaction control: the runner owns the transaction.
        "BEGIN;",
        "BEGIN TRANSACTION; CREATE TABLE ps_a (id TEXT PRIMARY KEY NOT NULL); COMMIT;",
        "CREATE TABLE ps_a (id TEXT PRIMARY KEY NOT NULL); COMMIT;",
        "END;",
        "ROLLBACK;",
        "SAVEPOINT ps_step;",
        "RELEASE SAVEPOINT ps_step;",
        // Truncation, renames out of the prefix, moves and cascades.
        "TRUNCATE ps_widgets;",
        "TRUNCATE TABLE titles;",
        "ALTER TABLE ps_widgets RENAME TO widgets;",
        "ALTER TABLE ps_widgets SET SCHEMA public;",
        "ALTER TABLE ps_widgets OWNER TO someone;",
        "ALTER TABLE ps_widgets ADD COLUMN note TEXT, RENAME TO widgets;",
        "DROP TABLE ps_widgets CASCADE;",
        "DROP SCHEMA public CASCADE;",
        "DROP FUNCTION ps_touch();",
        "DROP TYPE ps_state;",
        // Several targets: every one is checked.
        "DROP TABLE ps_widgets, titles;",
        "INSERT INTO ps_widgets (id) SELECT id FROM titles;",
        "UPDATE ps_widgets SET name = t.name FROM titles t WHERE t.id = ps_widgets.id;",
        "DELETE FROM ps_widgets USING titles WHERE titles.id = ps_widgets.id;",
        "DELETE FROM ps_widgets WHERE id IN (SELECT id FROM titles);",
        "INSERT INTO ps_widgets (id) SELECT a.id FROM ps_parents a JOIN titles b ON b.id = a.id;",
        // Constructs the track does not recognise.
        "CREATE TABLE ps_copy AS SELECT * FROM ps_widgets;",
        "CREATE TEMP TABLE ps_scratch (id TEXT PRIMARY KEY NOT NULL);",
        "CREATE TRIGGER ps_trg AFTER INSERT ON ps_widgets BEGIN DELETE FROM titles; END;",
        "CREATE VIEW ps_view AS SELECT 1;",
        "CREATE EXTENSION pg_trgm;",
        "CREATE FUNCTION ps_touch() RETURNS trigger AS $$ BEGIN RETURN NEW; END $$ LANGUAGE plpgsql;",
        "WITH gone AS (DELETE FROM titles RETURNING id) INSERT INTO ps_widgets (id) SELECT id FROM gone;",
        "DO $$ BEGIN EXECUTE 'DROP TABLE titles'; END $$;",
        "SELECT pg_terminate_backend(1);",
        "PRAGMA foreign_keys = OFF;",
        "ATTACH DATABASE 'other.db' AS other;",
        "VACUUM;",
        "GRANT SELECT ON ps_widgets TO PUBLIC;",
        "REPLACE INTO ps_widgets (id) VALUES ('x');",
        // Rechecking B9: inheritance, an E'' string and `$` inside a name.
        "CREATE TABLE ps_title_extras (id TEXT PRIMARY KEY NOT NULL) INHERITS (titles);",
        "ALTER TABLE ps_x ADD COLUMN y TEXT, INHERIT titles;",
        "INSERT INTO ps_widgets (id) VALUES (E'\\''); DELETE FROM titles; --');",
        "CREATE TABLE ps_a (c$q$ TEXT PRIMARY KEY NOT NULL); DELETE FROM titles; CREATE TABLE ps_b (d$q$ TEXT PRIMARY KEY NOT NULL);",
        // Rechecking 9: a parenthesised source and inheritance.
        "INSERT INTO ps_probe (id) SELECT id FROM (upstream_fixture);",
        "CREATE TABLE ps_probe (id INTEGER PRIMARY KEY) INHERITS (upstream_fixture);",
        // CREATE TABLE copies, partitions and storage options.
        "CREATE TABLE ps_copy (LIKE titles INCLUDING ALL);",
        "CREATE TABLE ps_copy (id TEXT PRIMARY KEY NOT NULL, LIKE titles);",
        "CREATE TABLE ps_part PARTITION OF titles FOR VALUES IN ('x');",
        "CREATE TABLE ps_part (id TEXT PRIMARY KEY NOT NULL) PARTITION BY LIST (id);",
        "CREATE TABLE ps_opts (id TEXT PRIMARY KEY NOT NULL) WITH (fillfactor = 70);",
        "CREATE TABLE ps_opts (id TEXT PRIMARY KEY NOT NULL) TABLESPACE pg_default;",
        "CREATE TABLE ps_opts (id TEXT PRIMARY KEY NOT NULL) WITHOUT ROWID, INHERITS (titles);",
        // ALTER TABLE subcommands outside the accepted list.
        "ALTER TABLE ps_widgets RENAME TO ps_gizmos;",
        "ALTER TABLE ps_widgets RENAME COLUMN total TO amount;",
        "ALTER TABLE ps_widgets INHERIT titles;",
        "ALTER TABLE ps_widgets ATTACH PARTITION titles FOR VALUES IN ('x');",
        "ALTER TABLE ps_widgets ENABLE TRIGGER ALL;",
        "ALTER TABLE ps_widgets DISABLE TRIGGER ALL;",
        "ALTER TABLE ps_widgets REPLICA IDENTITY FULL;",
        "ALTER TABLE ps_widgets ADD COLUMN note TEXT, OWNER TO someone;",
        "ALTER TABLE ps_widgets ALTER COLUMN total SET DEFAULT 0, SET SCHEMA public;",
        "ALTER TABLE ps_widgets DROP CONSTRAINT ps_widgets_pkey;",
        "ALTER TABLE ps_widgets ADD UNIQUE (total);",
        "ALTER TABLE ps_widgets ALTER COLUMN total SET STATISTICS 100;",
        "ALTER TABLE ps_widgets;",
        // The ledger belongs to the runner.
        "INSERT INTO ps_schema_migrations (version) VALUES (99);",
        "UPDATE ps_schema_migrations SET checksum = X'00';",
        "DELETE FROM ps_schema_migrations;",
        "DROP TABLE ps_schema_migrations;",
        "ALTER TABLE ps_schema_migrations ADD COLUMN note TEXT;",
        "CREATE INDEX ps_idx_ledger ON ps_schema_migrations (version);",
        "INSERT INTO ps_widgets (id) SELECT description FROM ps_schema_migrations;",
    ] {
        let (violations, _) = ps_sql_check(sql);
        assert!(!violations.is_empty(), "guard accepted: {sql}");
    }
}

#[test]
fn sql_guard_accepts_ps_objects_and_ignores_comments_and_literals() {
    let sql = "-- titles are never touched here\n\
        /* DROP TABLE titles; */\n\
        CREATE TABLE ps_widgets (\n\
            id TEXT PRIMARY KEY NOT NULL,\n\
            parent_id TEXT REFERENCES ps_parents (id) ON DELETE CASCADE ON UPDATE CASCADE,\n\
            note TEXT NOT NULL DEFAULT 'UPDATE titles; COMMIT'\n\
        );\n\
        CREATE INDEX IF NOT EXISTS ps_idx_widgets_parent ON ps_widgets (parent_id);\n\
        INSERT INTO ps_widgets (id, note) VALUES ('x', 'DELETE FROM titles');";
    let (violations, tables) = ps_sql_check(sql);
    assert!(violations.is_empty(), "{violations:?}");
    assert_eq!(tables, ["ps_widgets"]);

    for sql in [
        "INSERT INTO ps_widgets (id, total) VALUES ('a', 1) ON CONFLICT (id) DO UPDATE SET total = excluded.total;",
        "INSERT INTO ps_widgets (id) VALUES ('a') ON CONFLICT (id) DO NOTHING;",
        "INSERT OR IGNORE INTO ps_widgets (id) VALUES ('a');",
        "INSERT INTO ps_widgets (id) SELECT b.id FROM ps_parents AS b JOIN ps_links c ON c.parent_id = b.id WHERE b.weight > 1.5;",
        "UPDATE ps_widgets SET total = total + 1 WHERE id IN (SELECT widget_id FROM ps_links);",
        "UPDATE ps_widgets SET note = p.note FROM ps_parents p WHERE p.id = ps_widgets.parent_id;",
        "DELETE FROM ps_widgets WHERE id = 'x';",
        "ALTER TABLE ps_widgets ADD COLUMN link_id TEXT REFERENCES ps_links (id) ON DELETE CASCADE;",
        "ALTER TABLE ps_widgets ALTER COLUMN total SET DEFAULT 0, ADD COLUMN weight INTEGER;",
        "ALTER TABLE ps_widgets DROP COLUMN weight;",
        "DROP TABLE IF EXISTS ps_widgets, ps_links;",
        "DROP INDEX IF EXISTS ps_idx_widgets_parent;",
        "CREATE UNIQUE INDEX IF NOT EXISTS ps_idx_one_active ON ps_widgets (parent_id) WHERE status = 'active';",
        "CREATE INDEX ps_idx_widgets_total ON ps_widgets USING btree (total);",
        "CREATE TABLE ps_notes (id TEXT PRIMARY KEY NOT NULL, body TEXT NOT NULL DEFAULT $$DROP TABLE titles$$);",
        "CREATE TABLE ps_compact (id TEXT PRIMARY KEY NOT NULL) WITHOUT ROWID, STRICT;",
        "CREATE TABLE ps_strict (id TEXT PRIMARY KEY NOT NULL, note TEXT CHECK (note NOT LIKE '%x%')) STRICT;",
        "CREATE TABLE ps_dollar (c$q$ TEXT PRIMARY KEY NOT NULL, d$q$ TEXT);",
        "INSERT INTO ps_widgets (id, note) VALUES ('a', E'it\\'s; DELETE FROM titles');",
        "INSERT INTO ps_widgets (id) SELECT id FROM (SELECT id FROM ps_parents) AS p;",
        "INSERT INTO ps_widgets (id) SELECT id FROM (ps_parents) p;",
        "ALTER TABLE ps_widgets ADD weight INTEGER;",
        "ALTER TABLE ps_widgets ADD COLUMN IF NOT EXISTS weight INTEGER;",
        "ALTER TABLE ps_widgets ADD CONSTRAINT ps_widgets_total_check CHECK (total >= 0);",
        "ALTER TABLE ps_widgets DROP COLUMN IF EXISTS weight, ALTER total DROP DEFAULT;",
        "ALTER TABLE ps_widgets ALTER COLUMN total SET NOT NULL, ALTER COLUMN note DROP NOT NULL;",
        "ALTER TABLE ps_widgets ALTER COLUMN total TYPE bigint, ALTER COLUMN note SET DATA TYPE text;",
    ] {
        let (violations, _) = ps_sql_check(sql);
        assert!(violations.is_empty(), "guard refused {sql}: {violations:?}");
    }
}

#[test]
fn registry_validation_refuses_gaps_and_bad_descriptions() {
    let gap = [TEST_GADGETS];
    assert!(validate_registry(&gap).is_err());
    let unordered = [TEST_GADGETS, TEST_WIDGETS];
    assert!(validate_registry(&unordered).is_err());
    let bad_description = [PsMigration {
        description: "Test Widgets",
        ..TEST_WIDGETS
    }];
    assert!(validate_registry(&bad_description).is_err());
    validate_registry(&[]).expect("an empty registry is valid");
}

// ---------------------------------------------------------------------------
// Checksums
// ---------------------------------------------------------------------------

#[test]
fn checksum_encoding_is_stable() {
    // Fixed by an independent BLAKE3 implementation over the documented
    // encoding. If this changes, every installed ledger stops matching.
    assert_eq!(
        to_hex(&TEST_WIDGETS.checksum()),
        "fe2a80a367903be93a3aac9a78721f83ab4f9dd63fe313cda51a89ac3bcb237c"
    );
    assert_eq!(CHECKSUM_ALGO, "blake3");
}

#[test]
fn checksum_covers_version_description_and_both_engines() {
    let base = TEST_WIDGETS.checksum();
    for changed in [
        PsMigration {
            version: 2,
            ..TEST_WIDGETS
        },
        PsMigration {
            description: "test_widget",
            ..TEST_WIDGETS
        },
        PsMigration {
            sqlite: "CREATE TABLE ps_test_widgets (id TEXT PRIMARY KEY NOT NULL);",
            ..TEST_WIDGETS
        },
        PsMigration {
            postgres: "CREATE TABLE ps_test_widgets (id text PRIMARY KEY NOT NULL);",
            ..TEST_WIDGETS
        },
    ] {
        assert_ne!(changed.checksum(), base, "{changed:?}");
    }
}

#[test]
fn released_migrations_are_immutable() {
    for migration in PS_MIGRATIONS {
        let actual = to_hex(&migration.checksum());
        let released = RELEASED_CHECKSUMS
            .iter()
            .find(|(version, _)| *version == migration.version)
            .map(|(_, checksum)| *checksum);
        assert_eq!(
            released,
            Some(actual.as_str()),
            "{} must be listed in RELEASED_CHECKSUMS as ({}, \"{actual}\"); a released migration never changes",
            migration.key(),
            migration.version
        );
    }
    for (version, _) in RELEASED_CHECKSUMS {
        assert!(
            PS_MIGRATIONS
                .iter()
                .any(|migration| migration.version == *version),
            "released migration {version} was removed from the registry"
        );
    }
}

#[tokio::test]
async fn sqlite_episode_merge_migration_upgrades_the_released_track() {
    let pool = memory_pool().await;
    super::sqlite::run_ps_migrations_with(&pool, MigrationMode::Apply, &PS_MIGRATIONS[..11])
        .await
        .unwrap();
    assert!(!sqlite_table_exists(&pool, "ps_episode_merges").await);
    super::sqlite::run_ps_migrations(&pool, MigrationMode::Apply)
        .await
        .unwrap();
    super::sqlite::run_ps_migrations(&pool, MigrationMode::ValidateOnly)
        .await
        .unwrap();
    assert!(sqlite_table_exists(&pool, "ps_episode_merges").await);
    assert!(sqlite_table_exists(&pool, "ps_episode_merge_kept_apart").await);
    for table in [
        "ps_episode_file_segment_batches",
        "ps_episode_file_segments",
        "ps_episode_file_segment_links",
        "ps_episode_file_segment_merge_links",
    ] {
        assert!(sqlite_table_exists(&pool, table).await);
    }
    assert_eq!(sqlite_ledger(&pool).await, registry_rows(PS_MIGRATIONS));
}

#[tokio::test]
async fn postgres_episode_merge_migration_upgrades_the_released_track() {
    let Some(scratch) = PgScratch::create("postgres_episode_merge_migration").await else {
        return;
    };
    let pool = scratch.pool().await;
    super::postgres::run_ps_migrations_with(&pool, MigrationMode::Apply, &PS_MIGRATIONS[..11])
        .await
        .unwrap();
    assert!(!pg_table_exists(&pool, "ps_episode_merges").await);
    super::postgres::run_ps_migrations(&pool, MigrationMode::Apply)
        .await
        .unwrap();
    super::postgres::run_ps_migrations(&pool, MigrationMode::ValidateOnly)
        .await
        .unwrap();
    assert!(pg_table_exists(&pool, "ps_episode_merges").await);
    assert!(pg_table_exists(&pool, "ps_episode_merge_kept_apart").await);
    for table in [
        "ps_episode_file_segment_batches",
        "ps_episode_file_segments",
        "ps_episode_file_segment_links",
        "ps_episode_file_segment_merge_links",
    ] {
        assert!(pg_table_exists(&pool, table).await);
    }
    assert_eq!(pg_ledger(&pool).await, registry_rows(PS_MIGRATIONS));
    pool.close().await;
    scratch.finish().await;
}

// ---------------------------------------------------------------------------
// SQLite
// ---------------------------------------------------------------------------

#[tokio::test]
async fn sqlite_fresh_install_runs_the_track_after_upstream() {
    let dir = tempfile::tempdir().expect("scratch directory");
    let path = dir.path().join("fresh.db");
    let services = SqliteServices::new_with_mode(path.to_string_lossy(), MigrationMode::Apply)
        .await
        .expect("fresh install");
    let pool = services.pool();

    assert_eq!(sqlite_ledger(pool).await, registry_rows(PS_MIGRATIONS));
    for table in registered_tables() {
        assert!(sqlite_table_exists(pool, &table).await, "{table} missing");
    }
    assert_eq!(
        sqlite_upstream_max(pool).await,
        upstream_max_version(),
        "the upstream ledger is untouched by the track"
    );
    drop(services);

    SqliteServices::new_with_mode(path.to_string_lossy(), MigrationMode::ValidateOnly)
        .await
        .expect("a fresh install passes validation");
}

#[tokio::test]
async fn sqlite_upgrade_from_upstream_adds_the_track_and_keeps_rows() {
    let dir = tempfile::tempdir().expect("scratch directory");
    let path = dir.path().join("upstream.db");
    let pool = file_pool(&path).await;
    crate::migrations::run_migrations(&pool, MigrationMode::Apply)
        .await
        .expect("upstream-only database");
    sqlx::query(
        "INSERT INTO application_migrations (migration_id, description, applied_at, execution_time_ms)
         VALUES ('ps-track-synthetic', 'synthetic row', '2026-01-01T00:00:00Z', 7)",
    )
    .execute(&pool)
    .await
    .expect("synthetic upstream row");
    assert!(!sqlite_table_exists(&pool, LEDGER_TABLE).await);
    pool.close().await;

    let services = SqliteServices::new_with_mode(path.to_string_lossy(), MigrationMode::Apply)
        .await
        .expect("upgrade from upstream");
    let pool = services.pool();
    assert_eq!(sqlite_ledger(pool).await, registry_rows(PS_MIGRATIONS));
    for table in registered_tables() {
        assert!(sqlite_table_exists(pool, &table).await, "{table} missing");
    }
    let kept: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM application_migrations WHERE migration_id = 'ps-track-synthetic'",
    )
    .fetch_one(pool)
    .await
    .expect("read the synthetic row");
    assert_eq!(kept, 1);
    assert_eq!(sqlite_upstream_max(pool).await, upstream_max_version());
}

#[tokio::test]
async fn sqlite_track_upgrade_applies_each_version_once() {
    let pool = memory_pool().await;
    super::sqlite::run_ps_migrations_with(&pool, MigrationMode::Apply, &TEST_TRACK[..1])
        .await
        .expect("track through version 1");
    assert_eq!(sqlite_ledger(&pool).await, registry_rows(&TEST_TRACK[..1]));
    assert!(sqlite_table_exists(&pool, "ps_test_widgets").await);
    assert!(!sqlite_table_exists(&pool, "ps_test_gadgets").await);
    sqlx::query("INSERT INTO ps_test_widgets (id, name) VALUES ('w1', 'kept')")
        .execute(&pool)
        .await
        .expect("row in version 1 table");

    // Version 1 has no IF NOT EXISTS: running it twice would fail.
    super::sqlite::run_ps_migrations_with(&pool, MigrationMode::Apply, TEST_TRACK)
        .await
        .expect("track through version 2");
    super::sqlite::run_ps_migrations_with(&pool, MigrationMode::Apply, TEST_TRACK)
        .await
        .expect("nothing pending");
    assert_eq!(sqlite_ledger(&pool).await, registry_rows(TEST_TRACK));
    assert!(sqlite_table_exists(&pool, "ps_test_gadgets").await);
    let kept: String = sqlx::query_scalar("SELECT name FROM ps_test_widgets WHERE id = 'w1'")
        .fetch_one(&pool)
        .await
        .expect("row survives the upgrade");
    assert_eq!(kept, "kept");
    super::sqlite::run_ps_migrations_with(&pool, MigrationMode::ValidateOnly, TEST_TRACK)
        .await
        .expect("an up-to-date ledger validates");
}

#[tokio::test]
async fn sqlite_track_survives_a_later_upstream_migration() {
    let dir = tempfile::tempdir().expect("scratch directory");
    let path = dir.path().join("coexist.db");
    let pool = file_pool(&path).await;
    let bundle = crate::migrations::load_source_migration_catalog().expect("source catalog");
    let max = bundle.catalog.max_version();
    crate::migrations::replay_catalog_into_fresh_db(
        &pool,
        &bundle.catalog,
        &bundle.payload_bytes,
        Some(max - 1),
        true,
    )
    .await
    .expect("upstream through its previous release");
    super::sqlite::run_ps_migrations(&pool, MigrationMode::Apply)
        .await
        .expect("track before the newest upstream migration");
    sqlx::raw_sql(
        "CREATE TABLE ps_test_probe (id TEXT PRIMARY KEY NOT NULL);
         INSERT INTO ps_test_probe (id) VALUES ('kept');",
    )
    .execute(&pool)
    .await
    .expect("ps_ data present before the upstream migration");
    assert_eq!(sqlite_upstream_max(&pool).await, max - 1);
    pool.close().await;

    let services = SqliteServices::new_with_mode(path.to_string_lossy(), MigrationMode::Apply)
        .await
        .expect("upstream applies its newest migration over ps_ objects");
    let pool = services.pool();
    assert_eq!(sqlite_upstream_max(pool).await, max);
    assert_eq!(sqlite_ledger(pool).await, registry_rows(PS_MIGRATIONS));
    let kept: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM ps_test_probe WHERE id = 'kept'")
        .fetch_one(pool)
        .await
        .expect("read the probe");
    assert_eq!(kept, 1);
    drop(services);

    SqliteServices::new_with_mode(path.to_string_lossy(), MigrationMode::ValidateOnly)
        .await
        .expect("both tracks validate");
}

#[tokio::test]
async fn sqlite_tampered_ledger_stops_the_run_without_repair() {
    let pool = memory_pool().await;
    super::sqlite::run_ps_migrations_with(&pool, MigrationMode::Apply, TEST_TRACK)
        .await
        .expect("track applied");
    let original = TEST_WIDGETS.checksum();

    // Each tamper and the row it must leave behind: the runner refuses and
    // repairs nothing.
    let cases: [(&str, &str, LedgerRow); 3] = [
        (
            "UPDATE ps_schema_migrations SET checksum = X'00' WHERE version = 1",
            "ps_0001_test_widgets",
            (vec![0], "blake3".into(), "test_widgets".into()),
        ),
        (
            "UPDATE ps_schema_migrations SET checksum_algo = 'sha384' WHERE version = 1",
            "ps_0001_test_widgets",
            (original.clone(), "sha384".into(), "test_widgets".into()),
        ),
        (
            "UPDATE ps_schema_migrations SET description = 'test_gizmos' WHERE version = 1",
            "ps_0001_test_gizmos",
            (original.clone(), "blake3".into(), "test_gizmos".into()),
        ),
    ];
    for (tamper, key, tampered_row) in cases {
        sqlx::query(tamper).execute(&pool).await.expect(tamper);
        for mode in [MigrationMode::Apply, MigrationMode::ValidateOnly] {
            let error = super::sqlite::run_ps_migrations_with(&pool, mode, TEST_TRACK)
                .await
                .expect_err(tamper);
            assert_ledger_refusal(&error, DATASTORE_MIGRATION_CHECKSUM_MISMATCH, &[key]);
        }
        assert_eq!(
            sqlite_ledger_row(&pool, 1).await,
            tampered_row,
            "the refusal leaves the tampered row as it was"
        );
        assert!(sqlite_table_exists(&pool, "ps_test_widgets").await);
        assert!(sqlite_table_exists(&pool, "ps_test_gadgets").await);
        assert_eq!(
            sqlite_ledger(&pool).await.len(),
            2,
            "no ledger row is removed"
        );
        sqlx::query(
            "UPDATE ps_schema_migrations
                SET checksum = ?1, checksum_algo = 'blake3', description = 'test_widgets'
              WHERE version = 1",
        )
        .bind(&original)
        .execute(&pool)
        .await
        .expect("restore the ledger row");
        super::sqlite::run_ps_migrations_with(&pool, MigrationMode::ValidateOnly, TEST_TRACK)
            .await
            .expect("restored ledger validates");
    }

    for (version, description, reason, key) in [
        (
            0,
            "test_ghost",
            DATASTORE_MIGRATION_VERSION_UNKNOWN,
            "ps_0000_test_ghost",
        ),
        (
            3,
            "test_future",
            DATASTORE_MIGRATION_VERSION_TOO_NEW,
            "ps_0003_test_future",
        ),
    ] {
        sqlx::query(
            "INSERT INTO ps_schema_migrations (version, description, checksum, checksum_algo, execution_time)
             VALUES (?1, ?2, X'00', 'blake3', 0)",
        )
        .bind(version)
        .bind(description)
        .execute(&pool)
        .await
        .expect("foreign ledger row");
        let error = super::sqlite::run_ps_migrations_with(&pool, MigrationMode::Apply, TEST_TRACK)
            .await
            .expect_err(description);
        assert_ledger_refusal(&error, reason, &[key]);
        let still_there: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM ps_schema_migrations WHERE version = ?1")
                .bind(version)
                .fetch_one(&pool)
                .await
                .expect("read the foreign row");
        assert_eq!(still_there, 1, "the runner never repairs the ledger");
        sqlx::query("DELETE FROM ps_schema_migrations WHERE version = ?1")
            .bind(version)
            .execute(&pool)
            .await
            .expect("remove the foreign row");
    }
}

#[tokio::test]
async fn sqlite_ledger_gap_stops_the_run_before_any_write() {
    let pool = memory_pool().await;
    super::sqlite::run_ps_migrations_with(&pool, MigrationMode::Apply, TEST_TRACK)
        .await
        .expect("track applied");
    sqlx::query("DELETE FROM ps_schema_migrations WHERE version = 1")
        .execute(&pool)
        .await
        .expect("open a gap below version 2");
    for mode in [MigrationMode::Apply, MigrationMode::ValidateOnly] {
        let error = super::sqlite::run_ps_migrations_with(&pool, mode, TEST_TRACK)
            .await
            .expect_err("a gap is refused");
        assert_gap_refusal(&error, &["ps_0001_test_widgets"]);
    }
    assert_eq!(
        sqlite_ledger(&pool).await,
        vec![(2, "test_gadgets".to_string())],
        "the runner neither reapplies nor repairs version 1"
    );
    assert!(sqlite_table_exists(&pool, "ps_test_widgets").await);
}

#[tokio::test]
async fn sqlite_validate_only_refuses_pending_migrations_without_writing() {
    let pool = memory_pool().await;
    let error =
        super::sqlite::run_ps_migrations_with(&pool, MigrationMode::ValidateOnly, TEST_TRACK)
            .await
            .expect_err("pending track");
    assert_pending_refusal(&error, &["ps_0001_test_widgets", "ps_0002_test_gadgets"]);
    assert!(
        !sqlite_table_exists(&pool, LEDGER_TABLE).await,
        "validation never creates the ledger"
    );

    super::sqlite::run_ps_migrations_with(&pool, MigrationMode::Apply, &TEST_TRACK[..1])
        .await
        .expect("track through version 1");
    let error =
        super::sqlite::run_ps_migrations_with(&pool, MigrationMode::ValidateOnly, TEST_TRACK)
            .await
            .expect_err("version 2 pending");
    assert_pending_refusal(&error, &["ps_0002_test_gadgets"]);
    assert!(!sqlite_table_exists(&pool, "ps_test_gadgets").await);

    super::sqlite::run_ps_migrations_with(&pool, MigrationMode::ValidateOnly, &[])
        .await
        .expect_err("a ledger row the empty registry does not know");
}

#[tokio::test]
async fn sqlite_failed_migration_rolls_back_its_table_and_ledger_row() {
    let pool = memory_pool().await;
    let error = super::sqlite::run_ps_migrations_with(
        &pool,
        MigrationMode::Apply,
        &[TEST_WIDGETS, TEST_BROKEN],
    )
    .await
    .expect_err("version 2 fails");
    assert_apply_failure(&error, 2, "ps_0002_test_broken");
    assert_eq!(sqlite_ledger(&pool).await, registry_rows(&[TEST_WIDGETS]));
    assert!(sqlite_table_exists(&pool, "ps_test_widgets").await);
    assert!(
        !sqlite_table_exists(&pool, "ps_test_broken").await,
        "the failed migration leaves nothing behind"
    );
}

#[tokio::test]
async fn sqlite_failed_commit_rolls_back_the_written_ledger_row_and_table() {
    // Version 2 runs its SQL and inserts its ledger row; the deferred foreign
    // key then fails the commit.
    let pool = memory_pool().await;
    let error = super::sqlite::run_ps_migrations_with(
        &pool,
        MigrationMode::Apply,
        &[TEST_WIDGETS, TEST_DEFERRED],
    )
    .await
    .expect_err("the commit of version 2 fails");
    assert_apply_failure(&error, 2, "ps_0002_test_deferred");
    assert_eq!(sqlite_ledger(&pool).await, registry_rows(&[TEST_WIDGETS]));
    assert!(sqlite_table_exists(&pool, "ps_test_widgets").await);
    assert!(
        !sqlite_table_exists(&pool, "ps_test_deferred").await,
        "the table and the ledger row go together"
    );
}

// ---------------------------------------------------------------------------
// PostgreSQL
// ---------------------------------------------------------------------------

/// One isolated schema of the test database, dropped at the end of the test.
struct PgScratch {
    admin: sqlx::PgPool,
    schema: String,
    url: String,
}

impl PgScratch {
    async fn create(test: &str) -> Option<Self> {
        let Some(raw_url) = std::env::var("SCRYER_TEST_POSTGRES_URL")
            .ok()
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
        else {
            eprintln!(
                "skipped {test}: SCRYER_TEST_POSTGRES_URL must name an isolated test database"
            );
            return None;
        };
        let admin = sqlx::PgPool::connect(&raw_url)
            .await
            .expect("connect to the PostgreSQL test database");
        let schema = format!("ps_track_{}", uuid::Uuid::new_v4().simple());
        sqlx::query(sqlx::AssertSqlSafe(format!("CREATE SCHEMA {schema}")))
            .execute(&admin)
            .await
            .expect("create the test schema");
        let mut url = url::Url::parse(&raw_url).expect("PostgreSQL test URL");
        url.query_pairs_mut()
            .append_pair("options", &format!("-csearch_path={schema}"));
        Some(Self {
            admin,
            schema,
            url: url.to_string(),
        })
    }

    async fn pool(&self) -> sqlx::PgPool {
        sqlx::postgres::PgPoolOptions::new()
            .max_connections(2)
            .connect(&self.url)
            .await
            .expect("connect to the test schema")
    }

    /// A one-connection pool whose sessions carry `application_name`, so the
    /// test can find them in `pg_stat_activity`.
    async fn named_pool(&self, application_name: &str) -> sqlx::PgPool {
        let options = self
            .url
            .parse::<sqlx::postgres::PgConnectOptions>()
            .expect("PostgreSQL test URL")
            .application_name(application_name);
        sqlx::postgres::PgPoolOptions::new()
            .max_connections(1)
            .connect_with(options)
            .await
            .expect("connect to the test schema")
    }

    async fn finish(self) {
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "DROP SCHEMA {} CASCADE",
            self.schema
        )))
        .execute(&self.admin)
        .await
        .expect("drop the test schema");
        self.admin.close().await;
    }
}

async fn pg_ledger(pool: &sqlx::PgPool) -> Vec<(i64, String)> {
    sqlx::query_as("SELECT version, description FROM ps_schema_migrations ORDER BY version")
        .fetch_all(pool)
        .await
        .expect("read the PrimeScryer ledger")
}

async fn pg_table_exists(pool: &sqlx::PgPool, table: &str) -> bool {
    sqlx::query_scalar(
        "SELECT EXISTS (
            SELECT 1 FROM information_schema.tables
             WHERE table_schema = current_schema() AND table_name = $1
        )",
    )
    .bind(table)
    .fetch_one(pool)
    .await
    .expect("read information_schema")
}

/// `(checksum, checksum_algo, description)` of one ledger row.
async fn pg_ledger_row(pool: &sqlx::PgPool, version: i64) -> LedgerRow {
    sqlx::query_as(
        "SELECT checksum, checksum_algo, description FROM ps_schema_migrations WHERE version = $1",
    )
    .bind(version)
    .fetch_one(pool)
    .await
    .expect("read one ledger row")
}

async fn pg_upstream_max(pool: &sqlx::PgPool) -> i64 {
    sqlx::query_scalar("SELECT MAX(version) FROM _sqlx_migrations")
        .fetch_one(pool)
        .await
        .expect("read the upstream ledger")
}

#[tokio::test]
async fn postgres_fresh_install_runs_the_track_after_upstream() {
    let Some(scratch) =
        PgScratch::create("postgres_fresh_install_runs_the_track_after_upstream").await
    else {
        return;
    };
    let services =
        crate::postgres::PostgresServices::new_with_mode(&scratch.url, MigrationMode::Apply)
            .await
            .expect("fresh install");
    let pool = services.pool();
    assert_eq!(pg_ledger(pool).await, registry_rows(PS_MIGRATIONS));
    for table in registered_tables() {
        assert!(pg_table_exists(pool, &table).await, "{table} missing");
    }
    assert_eq!(pg_upstream_max(pool).await, upstream_max_version());
    pool.close().await;

    let validated =
        crate::postgres::PostgresServices::new_with_mode(&scratch.url, MigrationMode::ValidateOnly)
            .await
            .expect("a fresh install passes validation");
    validated.pool().close().await;
    scratch.finish().await;
}

#[tokio::test]
async fn postgres_upgrade_from_upstream_adds_the_track_and_keeps_rows() {
    let Some(scratch) =
        PgScratch::create("postgres_upgrade_from_upstream_adds_the_track_and_keeps_rows").await
    else {
        return;
    };
    let pool = scratch.pool().await;
    crate::postgres::replay_source_catalog_for_fresh_install(&pool, None)
        .await
        .expect("upstream-only database");
    sqlx::query(
        "INSERT INTO application_migrations (migration_id, description, applied_at, execution_time_ms)
         VALUES ('ps-track-synthetic', 'synthetic row', NOW(), 7)",
    )
    .execute(&pool)
    .await
    .expect("synthetic upstream row");
    assert!(!pg_table_exists(&pool, LEDGER_TABLE).await);
    pool.close().await;

    let services =
        crate::postgres::PostgresServices::new_with_mode(&scratch.url, MigrationMode::Apply)
            .await
            .expect("upgrade from upstream");
    let pool = services.pool();
    assert_eq!(pg_ledger(pool).await, registry_rows(PS_MIGRATIONS));
    for table in registered_tables() {
        assert!(pg_table_exists(pool, &table).await, "{table} missing");
    }
    let kept: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM application_migrations WHERE migration_id = 'ps-track-synthetic'",
    )
    .fetch_one(pool)
    .await
    .expect("read the synthetic row");
    assert_eq!(kept, 1);
    assert_eq!(pg_upstream_max(pool).await, upstream_max_version());
    pool.close().await;
    scratch.finish().await;
}

#[tokio::test]
async fn postgres_track_upgrade_applies_each_version_once() {
    let Some(scratch) = PgScratch::create("postgres_track_upgrade_applies_each_version_once").await
    else {
        return;
    };
    let pool = scratch.pool().await;
    super::postgres::run_ps_migrations_with(&pool, MigrationMode::Apply, &TEST_TRACK[..1])
        .await
        .expect("track through version 1");
    assert_eq!(pg_ledger(&pool).await, registry_rows(&TEST_TRACK[..1]));
    assert!(pg_table_exists(&pool, "ps_test_widgets").await);
    assert!(!pg_table_exists(&pool, "ps_test_gadgets").await);
    sqlx::query("INSERT INTO ps_test_widgets (id, name) VALUES ('w1', 'kept')")
        .execute(&pool)
        .await
        .expect("row in version 1 table");

    super::postgres::run_ps_migrations_with(&pool, MigrationMode::Apply, TEST_TRACK)
        .await
        .expect("track through version 2");
    super::postgres::run_ps_migrations_with(&pool, MigrationMode::Apply, TEST_TRACK)
        .await
        .expect("nothing pending");
    assert_eq!(pg_ledger(&pool).await, registry_rows(TEST_TRACK));
    assert!(pg_table_exists(&pool, "ps_test_gadgets").await);
    let kept: String = sqlx::query_scalar("SELECT name FROM ps_test_widgets WHERE id = 'w1'")
        .fetch_one(&pool)
        .await
        .expect("row survives the upgrade");
    assert_eq!(kept, "kept");
    super::postgres::run_ps_migrations_with(&pool, MigrationMode::ValidateOnly, TEST_TRACK)
        .await
        .expect("an up-to-date ledger validates");
    pool.close().await;
    scratch.finish().await;
}

#[tokio::test]
async fn postgres_two_instances_apply_a_first_run_once() {
    let Some(scratch) = PgScratch::create("postgres_two_instances_apply_a_first_run_once").await
    else {
        return;
    };
    // The test holds the migration lock, so both instances queue behind it
    // before either reads the ledger.
    let holder = scratch.pool().await;
    let mut lock = holder.begin().await.expect("begin the lock holder");
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(super::postgres::MIGRATION_LOCK_KEY)
        .execute(&mut *lock)
        .await
        .expect("take the migration lock");

    let names = vec![
        format!("{}_a", scratch.schema),
        format!("{}_b", scratch.schema),
    ];
    let mut runners = Vec::new();
    for name in &names {
        let pool = scratch.named_pool(name).await;
        runners.push(tokio::spawn(async move {
            let result =
                super::postgres::run_ps_migrations_with(&pool, MigrationMode::Apply, TEST_TRACK)
                    .await;
            pool.close().await;
            result
        }));
    }

    // Barrier: both instances wait on the advisory lock.
    tokio::time::timeout(std::time::Duration::from_secs(120), async {
        loop {
            let waiting: i64 = sqlx::query_scalar(
                "SELECT COUNT(*)
                   FROM pg_locks l
                   JOIN pg_stat_activity a ON a.pid = l.pid
                  WHERE l.locktype = 'advisory'
                    AND NOT l.granted
                    AND a.application_name = ANY($1)",
            )
            .bind(&names)
            .fetch_one(&holder)
            .await
            .expect("read pg_locks");
            if waiting == 2 {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("both instances queue on the migration lock");
    lock.rollback().await.expect("release the migration lock");

    for runner in runners {
        tokio::time::timeout(std::time::Duration::from_secs(120), runner)
            .await
            .expect("the instance finishes")
            .expect("the instance task completes")
            .expect("both instances succeed");
    }
    assert_eq!(pg_ledger(&holder).await, registry_rows(TEST_TRACK));
    assert!(pg_table_exists(&holder, "ps_test_widgets").await);
    assert!(pg_table_exists(&holder, "ps_test_gadgets").await);
    holder.close().await;
    scratch.finish().await;
}

#[tokio::test]
async fn postgres_track_survives_a_later_upstream_migration() {
    let Some(scratch) =
        PgScratch::create("postgres_track_survives_a_later_upstream_migration").await
    else {
        return;
    };
    let pool = scratch.pool().await;
    let bundle = crate::migrations::load_source_migration_catalog().expect("source catalog");
    let max = bundle.catalog.max_version();
    crate::postgres::replay_catalog_into_fresh_db(
        &pool,
        &bundle.catalog,
        &bundle.payload_bytes,
        Some(max - 1),
    )
    .await
    .expect("upstream through its previous release");
    super::postgres::run_ps_migrations(&pool, MigrationMode::Apply)
        .await
        .expect("track before the newest upstream migration");
    sqlx::raw_sql(
        "CREATE TABLE ps_test_probe (id text PRIMARY KEY NOT NULL);
         INSERT INTO ps_test_probe (id) VALUES ('kept');",
    )
    .execute(&pool)
    .await
    .expect("ps_ data present before the upstream migration");
    assert_eq!(pg_upstream_max(&pool).await, max - 1);
    pool.close().await;

    let services =
        crate::postgres::PostgresServices::new_with_mode(&scratch.url, MigrationMode::Apply)
            .await
            .expect("upstream applies its newest migration over ps_ objects");
    let pool = services.pool();
    assert_eq!(pg_upstream_max(pool).await, max);
    assert_eq!(pg_ledger(pool).await, registry_rows(PS_MIGRATIONS));
    let kept: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM ps_test_probe WHERE id = 'kept'")
        .fetch_one(pool)
        .await
        .expect("read the probe");
    assert_eq!(kept, 1);
    pool.close().await;

    let validated =
        crate::postgres::PostgresServices::new_with_mode(&scratch.url, MigrationMode::ValidateOnly)
            .await
            .expect("both tracks validate");
    validated.pool().close().await;
    scratch.finish().await;
}

#[tokio::test]
async fn postgres_tampered_ledger_stops_the_run_without_repair() {
    let Some(scratch) =
        PgScratch::create("postgres_tampered_ledger_stops_the_run_without_repair").await
    else {
        return;
    };
    let pool = scratch.pool().await;
    super::postgres::run_ps_migrations_with(&pool, MigrationMode::Apply, TEST_TRACK)
        .await
        .expect("track applied");
    let original = TEST_WIDGETS.checksum();

    // Each tamper and the row it must leave behind: the runner refuses and
    // repairs nothing.
    let cases: [(&str, &str, LedgerRow); 3] = [
        (
            "UPDATE ps_schema_migrations SET checksum = '\\x00'::bytea WHERE version = 1",
            "ps_0001_test_widgets",
            (vec![0], "blake3".into(), "test_widgets".into()),
        ),
        (
            "UPDATE ps_schema_migrations SET checksum_algo = 'sha384' WHERE version = 1",
            "ps_0001_test_widgets",
            (original.clone(), "sha384".into(), "test_widgets".into()),
        ),
        (
            "UPDATE ps_schema_migrations SET description = 'test_gizmos' WHERE version = 1",
            "ps_0001_test_gizmos",
            (original.clone(), "blake3".into(), "test_gizmos".into()),
        ),
    ];
    for (tamper, key, tampered_row) in cases {
        sqlx::query(tamper).execute(&pool).await.expect(tamper);
        for mode in [MigrationMode::Apply, MigrationMode::ValidateOnly] {
            let error = super::postgres::run_ps_migrations_with(&pool, mode, TEST_TRACK)
                .await
                .expect_err(tamper);
            assert_ledger_refusal(&error, DATASTORE_MIGRATION_CHECKSUM_MISMATCH, &[key]);
        }
        assert_eq!(
            pg_ledger_row(&pool, 1).await,
            tampered_row,
            "the refusal leaves the tampered row as it was"
        );
        assert!(pg_table_exists(&pool, "ps_test_widgets").await);
        assert!(pg_table_exists(&pool, "ps_test_gadgets").await);
        assert_eq!(pg_ledger(&pool).await.len(), 2, "no ledger row is removed");
        sqlx::query(
            "UPDATE ps_schema_migrations
                SET checksum = $1, checksum_algo = 'blake3', description = 'test_widgets'
              WHERE version = 1",
        )
        .bind(&original)
        .execute(&pool)
        .await
        .expect("restore the ledger row");
        super::postgres::run_ps_migrations_with(&pool, MigrationMode::ValidateOnly, TEST_TRACK)
            .await
            .expect("restored ledger validates");
    }

    // The upstream PostgreSQL runner ignores unknown versions below its
    // maximum; this track refuses them like SQLite does.
    for (version, description, reason, key) in [
        (
            0_i64,
            "test_ghost",
            DATASTORE_MIGRATION_VERSION_UNKNOWN,
            "ps_0000_test_ghost",
        ),
        (
            3_i64,
            "test_future",
            DATASTORE_MIGRATION_VERSION_TOO_NEW,
            "ps_0003_test_future",
        ),
    ] {
        sqlx::query(
            "INSERT INTO ps_schema_migrations (version, description, checksum, checksum_algo, execution_time)
             VALUES ($1, $2, '\\x00'::bytea, 'blake3', 0)",
        )
        .bind(version)
        .bind(description)
        .execute(&pool)
        .await
        .expect("foreign ledger row");
        let error =
            super::postgres::run_ps_migrations_with(&pool, MigrationMode::Apply, TEST_TRACK)
                .await
                .expect_err(description);
        assert_ledger_refusal(&error, reason, &[key]);
        let still_there: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM ps_schema_migrations WHERE version = $1")
                .bind(version)
                .fetch_one(&pool)
                .await
                .expect("read the foreign row");
        assert_eq!(still_there, 1, "the runner never repairs the ledger");
        sqlx::query("DELETE FROM ps_schema_migrations WHERE version = $1")
            .bind(version)
            .execute(&pool)
            .await
            .expect("remove the foreign row");
    }
    pool.close().await;
    scratch.finish().await;
}

#[tokio::test]
async fn postgres_ledger_gap_stops_the_run_before_any_write() {
    let Some(scratch) =
        PgScratch::create("postgres_ledger_gap_stops_the_run_before_any_write").await
    else {
        return;
    };
    let pool = scratch.pool().await;
    super::postgres::run_ps_migrations_with(&pool, MigrationMode::Apply, TEST_TRACK)
        .await
        .expect("track applied");
    sqlx::query("DELETE FROM ps_schema_migrations WHERE version = 1")
        .execute(&pool)
        .await
        .expect("open a gap below version 2");
    for mode in [MigrationMode::Apply, MigrationMode::ValidateOnly] {
        let error = super::postgres::run_ps_migrations_with(&pool, mode, TEST_TRACK)
            .await
            .expect_err("a gap is refused");
        assert_gap_refusal(&error, &["ps_0001_test_widgets"]);
    }
    assert_eq!(
        pg_ledger(&pool).await,
        vec![(2, "test_gadgets".to_string())],
        "the runner neither reapplies nor repairs version 1"
    );
    assert!(pg_table_exists(&pool, "ps_test_widgets").await);
    pool.close().await;
    scratch.finish().await;
}

#[tokio::test]
async fn postgres_validate_only_refuses_pending_migrations_without_writing() {
    let Some(scratch) =
        PgScratch::create("postgres_validate_only_refuses_pending_migrations_without_writing")
            .await
    else {
        return;
    };
    let pool = scratch.pool().await;
    let error =
        super::postgres::run_ps_migrations_with(&pool, MigrationMode::ValidateOnly, TEST_TRACK)
            .await
            .expect_err("pending track");
    assert_pending_refusal(&error, &["ps_0001_test_widgets", "ps_0002_test_gadgets"]);
    assert!(
        !pg_table_exists(&pool, LEDGER_TABLE).await,
        "validation never creates the ledger"
    );

    super::postgres::run_ps_migrations_with(&pool, MigrationMode::Apply, &TEST_TRACK[..1])
        .await
        .expect("track through version 1");
    let error =
        super::postgres::run_ps_migrations_with(&pool, MigrationMode::ValidateOnly, TEST_TRACK)
            .await
            .expect_err("version 2 pending");
    assert_pending_refusal(&error, &["ps_0002_test_gadgets"]);
    assert!(!pg_table_exists(&pool, "ps_test_gadgets").await);
    pool.close().await;
    scratch.finish().await;
}

#[tokio::test]
async fn postgres_failed_migration_rolls_back_its_table_and_ledger_row() {
    let Some(scratch) =
        PgScratch::create("postgres_failed_migration_rolls_back_its_table_and_ledger_row").await
    else {
        return;
    };
    let pool = scratch.pool().await;
    let error = super::postgres::run_ps_migrations_with(
        &pool,
        MigrationMode::Apply,
        &[TEST_WIDGETS, TEST_BROKEN],
    )
    .await
    .expect_err("version 2 fails");
    assert_apply_failure(&error, 2, "ps_0002_test_broken");
    assert_eq!(pg_ledger(&pool).await, registry_rows(&[TEST_WIDGETS]));
    assert!(pg_table_exists(&pool, "ps_test_widgets").await);
    assert!(
        !pg_table_exists(&pool, "ps_test_broken").await,
        "the failed migration leaves nothing behind"
    );
    pool.close().await;
    scratch.finish().await;
}

#[tokio::test]
async fn postgres_failed_commit_rolls_back_the_written_ledger_row_and_table() {
    let Some(scratch) =
        PgScratch::create("postgres_failed_commit_rolls_back_the_written_ledger_row_and_table")
            .await
    else {
        return;
    };
    // Version 2 runs its SQL and inserts its ledger row; the deferred foreign
    // key then fails the commit.
    let pool = scratch.pool().await;
    let error = super::postgres::run_ps_migrations_with(
        &pool,
        MigrationMode::Apply,
        &[TEST_WIDGETS, TEST_DEFERRED],
    )
    .await
    .expect_err("the commit of version 2 fails");
    assert_apply_failure(&error, 2, "ps_0002_test_deferred");
    assert_eq!(pg_ledger(&pool).await, registry_rows(&[TEST_WIDGETS]));
    assert!(pg_table_exists(&pool, "ps_test_widgets").await);
    assert!(
        !pg_table_exists(&pool, "ps_test_deferred").await,
        "the table and the ledger row go together"
    );
    pool.close().await;
    scratch.finish().await;
}

#[tokio::test]
async fn sqlite_intake_journal_upgrades_the_execution_review_track() {
    let pool = memory_pool().await;
    super::sqlite::run_ps_migrations_with(&pool, MigrationMode::Apply, &PS_MIGRATIONS[..23])
        .await
        .unwrap();
    assert!(sqlite_table_exists(&pool, "ps_intake_exec_reviews").await);
    assert!(!sqlite_table_exists(&pool, "ps_intake_exec_runs").await);
    super::sqlite::run_ps_migrations(&pool, MigrationMode::Apply)
        .await
        .unwrap();
    assert!(sqlite_table_exists(&pool, "ps_intake_exec_runs").await);
    assert_eq!(sqlite_ledger(&pool).await, registry_rows(PS_MIGRATIONS));
}

#[tokio::test]
async fn postgres_intake_journal_upgrades_the_execution_review_track() {
    let Some(scratch) = PgScratch::create("postgres_intake_journal_migration").await else {
        return;
    };
    let pool = scratch.pool().await;
    super::postgres::run_ps_migrations_with(&pool, MigrationMode::Apply, &PS_MIGRATIONS[..23])
        .await
        .unwrap();
    assert!(pg_table_exists(&pool, "ps_intake_exec_reviews").await);
    assert!(!pg_table_exists(&pool, "ps_intake_exec_runs").await);
    super::postgres::run_ps_migrations(&pool, MigrationMode::Apply)
        .await
        .unwrap();
    assert!(pg_table_exists(&pool, "ps_intake_exec_runs").await);
    assert_eq!(pg_ledger(&pool).await, registry_rows(PS_MIGRATIONS));
    pool.close().await;
    scratch.finish().await;
}

// The old reader used a single unfiltered window. A partial row must
// resume both media indexes at the same exclusive boundary.
const TELEGRAM_BEFORE_FILTERS: &str = "
    INSERT INTO ps_telegram_channels
        (account_id, id, kind, name, sort_name, level, content, score, reasons, generation, seen_at)
    VALUES (7, 1, 'CHANNEL', 'One', 'one', 'NONE', 'MIXED', 0, '[]', 'fixture', '2026-01-01'),
           (7, 2, 'CHANNEL', 'Two', 'two', 'NONE', 'MIXED', 0, '[]', 'fixture', '2026-01-01');
    INSERT INTO ps_telegram_history
        (account_id, channel_id, high_id, new_before, pending_high, old_before, exhausted, files_read)
    VALUES (7, 1, 500, 520, 530, 44, 0, 35), (7, 2, 100, 0, 0, 2, 1, 9);";

const TELEGRAM_AFTER_FILTERS: &str = "
    SELECT COUNT(*) FROM ps_telegram_history WHERE account_id = 7
      AND old_before = document_before AND exhausted = videos_done
      AND ((channel_id = 1 AND high_id = 500 AND new_before = 520 AND pending_high = 530
            AND old_before = 44 AND exhausted = 0 AND files_read = 35)
        OR (channel_id = 2 AND old_before = 2 AND exhausted = 1 AND files_read = 9))";

#[tokio::test]
async fn sqlite_telegram_media_cursors_upgrade() {
    let pool = memory_pool().await;
    super::sqlite::run_ps_migrations_with(&pool, MigrationMode::Apply, &PS_MIGRATIONS[..37])
        .await
        .unwrap();
    sqlx::raw_sql(TELEGRAM_BEFORE_FILTERS)
        .execute(&pool)
        .await
        .unwrap();
    super::sqlite::run_ps_migrations(&pool, MigrationMode::Apply)
        .await
        .unwrap();
    assert_eq!(
        sqlx::query_scalar::<_, i64>(TELEGRAM_AFTER_FILTERS)
            .fetch_one(&pool)
            .await
            .unwrap(),
        2
    );
}

#[tokio::test]
#[ignore = "requires SCRYER_TEST_POSTGRES_URL pointing to an isolated PostgreSQL test database"]
async fn postgres_telegram_media_cursors_upgrade() {
    let scratch = PgScratch::create("telegram_media_cursors")
        .await
        .expect("isolated database");
    let pool = scratch.pool().await;
    super::postgres::run_ps_migrations_with(&pool, MigrationMode::Apply, &PS_MIGRATIONS[..37])
        .await
        .unwrap();
    sqlx::raw_sql(TELEGRAM_BEFORE_FILTERS)
        .execute(&pool)
        .await
        .unwrap();
    super::postgres::run_ps_migrations(&pool, MigrationMode::Apply)
        .await
        .unwrap();
    assert_eq!(
        sqlx::query_scalar::<_, i64>(TELEGRAM_AFTER_FILTERS)
            .fetch_one(&pool)
            .await
            .unwrap(),
        2
    );
    pool.close().await;
    scratch.finish().await;
}

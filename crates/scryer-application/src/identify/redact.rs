use std::net::Ipv6Addr;
use std::sync::LazyLock;

use regex::{Regex, RegexSet};
use serde_json::Value;
use unicode_normalization::UnicodeNormalization;

// A replacement covers the complete value. In particular, URL query strings,
// escaped paths and config lines cannot leave secret suffixes behind.
static SENSITIVE: LazyLock<RegexSet> = LazyLock::new(|| {
    RegexSet::new([
        r"(?i)\b[a-z][a-z0-9+.-]*://",
        r"(?i)\b[^\s@/]+@[^\s@/]+\.[a-z]{2,}\b",
        r"(?:^|[^\d])(?:[0-9]{1,3}\.){3}[0-9]{1,3}(?:[^\d]|$)",
        r"(?i)(?:^|\s)(?:/|[a-z]:[/\\]|\\\\)\S",
        r#"(?i)(?:["'=(]|\s)/(?:[^/\s]+/)+[^\s]+"#,
        r"(?i)\b(?:[a-z0-9-]+\.)+(?:local|lan|internal|localhost|home\.arpa)\b|\blocalhost\b",
        r#"(?i)\b(?:pass(?:word|wd)?|pwd|user(?:name)?|secret|token|api[_ -]?key|access[_ -]?key|authorization|client[_ -]?secret|private[_ -]?key|credential[s]?)\b["']?\s*[:=]"#,
        r"(?i)\b(?:bearer|basic)\s+[A-Za-z0-9+/=_-]{8,}",
        r"\beyJ[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+\b",
        r"(?i)\b(?:sk[-_](?:or-v1-|proj-)?|gh[pousr]_|github_pat_|xox[baprs]-|akia|asia)[a-z0-9_-]{12,}",
        r#"(?i)(?:^|[\s/\\"'=(])\.env(?:\.[\w-]+)*(?:$|[^\w.-])"#,
        r"(?i)-----BEGIN [A-Z ]+-----|\b[^\s/]+\.(?:ini|conf|cfg|toml|ya?ml|properties)\b",
        r"(?m)^[ \t]*\[[\w.-]+\][ \t]*\n[ \t]*[A-Za-z_][A-Za-z_0-9.-]*[ \t]*=[ \t]*\S",
        r#"(?m)^[ \t]*\{\s*"[^"]+"\s*:|^---[ \t]*\n[ \t]*[\w.-]+:[ \t]+"#,
    ])
    .expect("static sensitive-value patterns")
});

pub(super) fn sensitive_content(text: &str) -> bool {
    SENSITIVE.is_match(text)
        || text
            .split(|c: char| !c.is_ascii_hexdigit() && !matches!(c, ':' | '.'))
            .any(|token| {
                let token = token.trim_matches('.');
                token.contains(':')
                    && (token != "::" || text.trim() == "::")
                    && token.parse::<Ipv6Addr>().is_ok()
            })
}

fn protocol_field(parent: &str, key: &str) -> bool {
    matches!(
        key,
        "schema_version"
            | "scope"
            | "facet_hint"
            | "parse_family"
            | "special_kind"
            | "relation"
            | "kind"
            | "origin"
            | "source_kind"
            | "dominant_bucket"
            | "frame_id"
            | "file_ref"
            | "candidate_key"
            | "key"
            | "heuristic_leader_key"
            | "reason_code"
            | "sha256"
            | "release_key"
            | "anidb_type"
    ) || (key == "source" && parent == "known_neighbors")
}

/// Redacts known hostnames supplied by the operator or the local environment,
/// when the surrounding syntax identifies them as hosts.
#[derive(Default)]
pub struct Redactor {
    hosts: Option<Regex>,
}

impl Redactor {
    pub fn with_hostnames<'a>(hosts: impl IntoIterator<Item = &'a str>) -> Self {
        let mut names = Vec::new();
        let mut exact_dns = Vec::new();
        for host in hosts
            .into_iter()
            .map(str::trim)
            .filter(|host| !host.is_empty())
        {
            let escaped = regex::escape(host);
            if host.contains('.') {
                exact_dns.push(escaped.clone());
            }
            names.push(escaped);
        }
        let hosts = if names.is_empty() {
            None
        } else {
            let names = names.join("|");
            let mut pattern = format!(
                r"(?i)(?:@|\\\\)(?:{names})(?:$|[^a-z0-9.-])|(?:^|[^a-z0-9.-])(?:{names}):[0-9]{{1,5}}(?:$|[^a-z0-9:])"
            );
            if !exact_dns.is_empty() {
                pattern.push_str(&format!(
                    r"|(?:^|[^a-z0-9.-])(?:{})(?:$|[^a-z0-9.-])",
                    exact_dns.join("|")
                ));
            }
            Some(Regex::new(&pattern).expect("escaped hostname patterns"))
        };
        Self { hosts }
    }

    fn sensitive(&self, text: &str) -> bool {
        sensitive_content(text)
            || self
                .hosts
                .as_ref()
                .is_some_and(|hosts| hosts.is_match(text))
    }

    pub(super) fn apply(&self, value: &mut Value, field: &str) {
        match value {
            Value::Object(fields) => {
                for (key, value) in fields {
                    if !protocol_field(field, key) {
                        self.apply(value, key);
                    }
                }
            }
            Value::Array(items) => {
                for value in items {
                    self.apply(value, field);
                }
            }
            Value::String(text) => {
                let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
                let stripped: String = normalized
                    .chars()
                    .filter(|&c| {
                        c > '\u{1f}'
                            || (c == '\n' && matches!(field, "text" | "notes" | "overview_short"))
                    })
                    .nfc()
                    .collect();
                if self.sensitive(&normalized) || self.sensitive(&stripped) {
                    *value = if field == "container_title" {
                        Value::Null
                    } else {
                        Value::String("[redacted]".into())
                    };
                } else {
                    *text = stripped;
                }
            }
            _ => {}
        }
    }
}

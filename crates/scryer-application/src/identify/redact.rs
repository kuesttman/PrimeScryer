use std::sync::LazyLock;

use regex::{Regex, RegexSet};
use serde_json::Value;
use unicode_normalization::UnicodeNormalization;

// A replacement covers the complete value. In particular, URL query strings,
// escaped paths and config lines cannot leave secret suffixes behind.
static SENSITIVE: LazyLock<RegexSet> = LazyLock::new(|| {
    RegexSet::new([
        r"(?i)\b(?:https?|ftp|smb|sftp|file)\s*:",
        r"(?i)\b[^\s@/]+@[^\s@/]+\.[a-z]{2,}\b",
        r"(?:^|[^\d])(?:[0-9]{1,3}\.){3}[0-9]{1,3}(?:[^\d]|$)",
        r"(?i)(?:^|[^a-z0-9:])(?:[a-f0-9]{0,4}:){2,}[a-f0-9:]+",
        r"(?i)(?:^|\s)(?:/|[a-z]:[/\\]|\\\\)\S",
        r#"(?i)(?:["'=(]|\s)/(?:[^/\s]+/)+[^\s]+"#,
        r"(?i)\b(?:[a-z0-9-]+\.)+(?:local|lan|internal|localhost|home\.arpa)\b|\blocalhost\b",
        r#"(?i)\b(?:pass(?:word|wd)?|pwd|user(?:name)?|secret|token|api[_ -]?key|access[_ -]?key|authorization|client[_ -]?secret|private[_ -]?key|credential[s]?)\b["']?\s*[:=]"#,
        r"(?i)\b(?:bearer|basic)\s+[A-Za-z0-9+/=_-]{8,}",
        r"\beyJ[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+\b",
        r"(?i)\b(?:sk[-_](?:or-v1-|proj-)?|gh[pousr]_|github_pat_|xox[baprs]-|akia|asia)[a-z0-9_-]{12,}",
        r"(?i)-----BEGIN [A-Z ]+-----|\b(?:\.env(?:\.[\w-]+)?|[^\s/]+\.(?:ini|conf|cfg|toml|ya?ml|properties))\b",
        r"(?m)^\s*(?:\[[\w.-]+\]|[A-Za-z_][A-Za-z_0-9.-]*\s*=\s*\S.*)\s*$",
        r#"(?m)^\s*(?:\{|[\w.-]+:\s*\S+\s*\n\s*[\w.-]+:)"#,
    ])
    .expect("static sensitive-value patterns")
});

/// Redacts known hostnames supplied by the operator or the local environment,
/// including single-label hosts that cannot be distinguished from media titles.
#[derive(Default)]
pub struct Redactor {
    hosts: Option<Regex>,
}

impl Redactor {
    pub fn with_hostnames<'a>(hosts: impl IntoIterator<Item = &'a str>) -> Self {
        let hosts = hosts
            .into_iter()
            .map(str::trim)
            .filter(|host| !host.is_empty())
            .map(regex::escape)
            .collect::<Vec<_>>();
        let hosts = if hosts.is_empty() {
            None
        } else {
            Some(
                Regex::new(&format!(
                    r"(?i)(?:^|[^a-z0-9-])(?:{})(?:$|[^a-z0-9-])",
                    hosts.join("|")
                ))
                .expect("escaped hostname patterns"),
            )
        };
        Self { hosts }
    }

    fn sensitive(&self, text: &str) -> bool {
        SENSITIVE.is_match(text)
            || self
                .hosts
                .as_ref()
                .is_some_and(|hosts| hosts.is_match(text))
    }

    pub(super) fn apply(&self, value: &mut Value, field: &str) {
        match value {
            Value::Object(fields) => {
                for (key, value) in fields {
                    self.apply(value, key);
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

//! Robots Exclusion Protocol (RFC 9309) for the agent `scryer`.
use url::Url;

const AGENT: &str = "scryer";

#[derive(Default)]
pub(super) struct Robots(Vec<(bool, String)>);

#[derive(Default)]
struct Group {
    agents: Vec<String>,
    rules: Vec<(bool, String)>,
}

impl Robots {
    pub(super) fn parse(text: &str) -> Self {
        let mut groups: Vec<Group> = Vec::new();
        let mut opening = false;
        for line in text.trim_start_matches('\u{feff}').lines() {
            let line = line.split('#').next().unwrap_or_default();
            let Some((key, value)) = line.split_once(':') else {
                continue;
            };
            let value = value.trim();
            let key = key.trim().to_ascii_lowercase();
            if key == "user-agent" {
                // Consecutive agent lines share one group.
                if !opening {
                    groups.push(Group::default());
                }
                opening = true;
                if let Some(group) = groups.last_mut() {
                    group.agents.push(value.to_ascii_lowercase());
                }
                continue;
            }
            // Sitemap and extensions do not end the list of agents.
            if !matches!(key.as_str(), "allow" | "disallow") {
                continue;
            }
            opening = false;
            // An empty Disallow excludes nothing.
            if let Some(group) = groups.last_mut().filter(|_| !value.is_empty()) {
                group.rules.push((key == "allow", normalized(value)));
            }
        }
        let ours = |group: &Group| {
            group
                .agents
                .iter()
                .any(|agent| agent.split('/').next() == Some(AGENT))
        };
        let named = groups.iter().any(ours);
        Self(
            groups
                .into_iter()
                .filter(|group| {
                    if named {
                        ours(group)
                    } else {
                        group.agents.iter().any(|agent| agent == "*")
                    }
                })
                .flat_map(|group| group.rules)
                .collect(),
        )
    }

    /// The longest rule wins, and permission wins a tie.
    pub(super) fn allows(&self, url: &Url) -> bool {
        let target = normalized(url.path());
        self.0
            .iter()
            .filter(|(_, pattern)| matches(pattern.as_bytes(), target.as_bytes()))
            .max_by_key(|(allow, pattern)| (pattern.len(), *allow))
            .is_none_or(|(allow, _)| *allow)
    }
}

/// Gives both sides one encoding: only printable ASCII stays literal.
fn normalized(text: &str) -> String {
    use std::fmt::Write;
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = bytes
            .get(i + 1..i + 3)
            .filter(|_| bytes[i] == b'%')
            .and_then(|pair| std::str::from_utf8(pair).ok())
            .and_then(|pair| u8::from_str_radix(pair, 16).ok());
        let (byte, literal) = match hex {
            // Reserved characters stay encoded, since %2F is not a slash.
            Some(value) => (
                value,
                value.is_ascii_alphanumeric() || b"-._~".contains(&value),
            ),
            None => (bytes[i], bytes[i].is_ascii_graphic()),
        };
        i += if hex.is_some() { 3 } else { 1 };
        if literal {
            out.push(char::from(byte));
        } else {
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

/// `*` stands for any run and a final `$` anchors the end, in linear passes.
fn matches(pattern: &[u8], target: &[u8]) -> bool {
    let (pattern, anchored) = match pattern.split_last() {
        Some((b'$', rest)) => (rest, true),
        _ => (pattern, false),
    };
    let mut parts = pattern.split(|byte| *byte == b'*');
    let first = parts.next().unwrap_or_default();
    if !target.starts_with(first) {
        return false;
    }
    let mut position = first.len();
    let mut last = None;
    for part in parts {
        last = Some(part);
        if part.is_empty() {
            continue;
        }
        match target[position..]
            .windows(part.len())
            .position(|window| window == part)
        {
            Some(found) => position += found + part.len(),
            None => return false,
        }
    }
    if !anchored {
        return true;
    }
    match last {
        None => position == target.len(),
        Some(part) => target.ends_with(part),
    }
}

#[test]
fn the_most_specific_rule_of_our_group_decides() {
    let allows = |text: &str, path: &str| {
        Robots::parse(text).allows(
            &Url::parse("https://index.example")
                .unwrap()
                .join(path)
                .unwrap(),
        )
    };
    assert!(allows("", "/0:/"));
    assert!(allows("<html>page: text</html>", "/0:/"));
    assert!(allows("User-agent: *\nDisallow:", "/0:/"));
    assert!(!allows("User-agent: *\nDisallow: /", "/0:/"));
    assert!(allows("User-agent: *\nDisallow: /\nAllow: /0:/", "/0:/"));
    assert!(!allows(
        "User-agent: *\nDisallow: /*/private/$",
        "/a/private/"
    ));
    assert!(allows(
        "User-agent: *\nDisallow: /*/private/$",
        "/a/private/b/"
    ));
    // A group naming this agent replaces the general one.
    let named = "User-agent: *\nDisallow: /\n\nUser-agent: other\nUser-agent: Scryer\nDisallow: /x";
    assert!(allows(named, "/0:/"));
    assert!(!allows(named, "/x/"));
    assert!(!allows("User-agent: *\nDisallow: /pasta%20a", "/pasta a/"));
}

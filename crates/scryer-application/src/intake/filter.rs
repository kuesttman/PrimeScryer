use regex::{Regex, RegexBuilder};
use unicode_normalization::UnicodeNormalization;

use super::refusal::{self, refused};
use crate::AppResult;

const MAX_RULES: usize = 32;
const MAX_PATTERN_BYTES: usize = 512;
const PROGRAM_BYTES: usize = 128 * 1024;
const NEST_LIMIT: u32 = 32;

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum FilterAction {
    Include,
    Exclude,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum FilterTarget {
    File,
    Directory,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum FilterSyntax {
    Glob,
    Regex,
}

#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct FilterRule {
    pub action: FilterAction,
    pub target: FilterTarget,
    pub syntax: FilterSyntax,
    pub pattern: String,
}

pub struct FilterResult {
    pub action: FilterAction,
    pub rule_index: Option<usize>,
}

pub(super) struct Filter(Vec<(FilterAction, FilterTarget, Regex)>);

impl Filter {
    pub(super) fn compile(rules: &[FilterRule]) -> AppResult<Self> {
        if rules.len() > MAX_RULES {
            return Err(refused(
                refusal::FILTER_LIMIT,
                None,
                Some(("rules", MAX_RULES)),
            ));
        }
        rules
            .iter()
            .enumerate()
            .map(|(index, rule)| Ok((rule.action, rule.target, compile_rule(index, rule)?)))
            .collect::<AppResult<Vec<_>>>()
            .map(Self)
    }

    /// The caller supplies a normalized relative path with a trailing slash for a directory.
    pub(super) fn evaluate(&self, target: FilterTarget, path: &str) -> FilterResult {
        let directory_path = if target == FilterTarget::Directory {
            path.strip_suffix('/')
        } else {
            None
        };
        let bare_path = directory_path.unwrap_or(path);
        for (index, &(action, rule_target, ref matcher)) in self.0.iter().enumerate() {
            if rule_target != target {
                continue;
            }
            let matches = matcher.find(bare_path).is_some_and(|m| !m.is_empty())
                // A match on the directory spelling must consume more than its final slash.
                || (directory_path.is_some()
                    && matcher.find(path).is_some_and(|m| m.start() < bare_path.len()));
            if matches {
                return FilterResult {
                    action,
                    rule_index: Some(index),
                };
            }
        }
        FilterResult {
            action: FilterAction::Include,
            rule_index: None,
        }
    }

    pub(super) fn len(&self) -> usize {
        self.0.len()
    }
}

fn compile_rule(index: usize, rule: &FilterRule) -> AppResult<Regex> {
    if rule.pattern.len() > MAX_PATTERN_BYTES {
        return Err(refused(
            refusal::FILTER_LIMIT,
            Some(index),
            Some(("patternBytes", MAX_PATTERN_BYTES)),
        ));
    }
    let normalized: String = rule.pattern.nfc().collect();
    let (anchor, pattern) = normalized
        .strip_prefix('/')
        .map_or((r"(?:\A|/)", normalized.as_str()), |body| (r"\A", body));
    let body = match rule.syntax {
        FilterSyntax::Glob => {
            glob(pattern).ok_or_else(|| refused(refusal::GLOB_INVALID, Some(index), None))?
        }
        FilterSyntax::Regex => {
            if pattern.is_empty() {
                return Err(refused(refusal::REGEX_INVALID, Some(index), None));
            }
            // Parse the user's expression on its own so a group cannot escape the wrapper.
            // An x-mode comment that runs to EOF needs a newline before the closing group.
            let parsed = regex_syntax::ast::parse::ParserBuilder::new()
                .nest_limit(NEST_LIMIT)
                .build()
                .parse_with_comments(pattern)
                .map_err(|error| {
                    let bound = match error.kind() {
                        regex_syntax::ast::ErrorKind::NestLimitExceeded(limit) => {
                            Some(("nesting", *limit as usize))
                        }
                        _ => None,
                    };
                    refused(refusal::REGEX_INVALID, Some(index), bound)
                })?;
            let ends_in_comment = parsed
                .comments
                .last()
                .is_some_and(|comment| comment.span.end.offset == pattern.len());
            if ends_in_comment {
                format!("{pattern}\n")
            } else {
                pattern.to_owned()
            }
        }
    };
    RegexBuilder::new(&format!(r"{anchor}(?:{body})\z"))
        .nest_limit(NEST_LIMIT)
        .size_limit(PROGRAM_BYTES)
        .dfa_size_limit(PROGRAM_BYTES)
        .build()
        .map_err(|error| match (rule.syntax, error) {
            (_, regex::Error::CompiledTooBig(limit)) => refused(
                refusal::REGEX_TOO_LARGE,
                Some(index),
                Some(("programBytes", limit)),
            ),
            (FilterSyntax::Glob, _) => refused(refusal::GLOB_INVALID, Some(index), None),
            _ => refused(refusal::REGEX_INVALID, Some(index), None),
        })
}

fn glob(pattern: &str) -> Option<String> {
    if pattern.is_empty() {
        return None;
    }
    let mut out = String::new();
    let mut chars = pattern.chars().peekable();
    let mut segment_start = true;
    while let Some(ch) = chars.next() {
        match ch {
            '*' if chars.next_if_eq(&'*').is_some() => {
                if chars.peek() == Some(&'*') {
                    return None;
                }
                if segment_start && chars.next_if_eq(&'/').is_some() {
                    out.push_str("(?:[^/]+/)*");
                    continue;
                }
                out.push_str("(?s:.*)");
            }
            '*' => out.push_str("[^/]*"),
            '?' => out.push_str("[^/]"),
            '[' => {
                out.push_str("[[");
                if chars.next_if(|&ch| matches!(ch, '!' | '^')).is_some() {
                    out.push('^');
                }
                let mut first = true;
                loop {
                    match chars.next()? {
                        ']' if first => return None,
                        ']' => break,
                        '[' | '/' | '\\' => return None,
                        '-' if chars.peek() == Some(&'-') => return None,
                        '-' => out.push('-'),
                        ':' => out.push_str(r"\x3A"),
                        member => out.push_str(&regex::escape(member.encode_utf8(&mut [0; 4]))),
                    }
                    first = false;
                }
                // Even a negated class cannot match a separator.
                out.push_str("]&&[^/]]");
            }
            ']' | '{' | '}' | '\\' => return None,
            literal => out.push_str(&regex::escape(literal.encode_utf8(&mut [0; 4]))),
        }
        segment_start = ch == '/';
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use FilterAction::*;
    use FilterSyntax::*;
    use FilterTarget::*;

    #[test]
    fn intake_filter_matches_in_order_with_nfc_and_segment_boundaries() {
        let rule = |action, target, syntax, pattern: &str| FilterRule {
            action,
            target,
            syntax,
            pattern: pattern.into(),
        };
        let filter = Filter::compile(&[
            rule(Include, File, Glob, "/Cafe\u{301}/**/ep[0-9].mkv"),
            rule(Exclude, File, Glob, "*.mkv"),
            rule(Exclude, Directory, Regex, "cache/"),
            rule(Exclude, File, Glob, "/a?b.srt"),
            rule(Exclude, File, Regex, "(?x) [0-9]+[.]txt # comment"),
        ])
        .unwrap();
        for (target, path, action, index) in [
            (File, "Café/ep2.mkv", Include, Some(0)),
            (File, "Café/s1/ep2.mkv", Include, Some(0)),
            (File, "x/Café/ep2.mkv", Exclude, Some(1)),
            (File, "café/ep2.mkv", Exclude, Some(1)),
            (File, "Café/epx.mkv", Exclude, Some(1)),
            (Directory, "a/cache/", Exclude, Some(2)),
            (Directory, "a/mycache/", Include, None),
            (File, "a/b.srt", Include, None),
            (File, "axb.srt", Exclude, Some(3)),
            (File, "nested/12.txt", Exclude, Some(4)),
        ] {
            let result = filter.evaluate(target, path);
            assert_eq!(
                (result.action, result.rule_index),
                (action, index),
                "{path}"
            );
        }
    }

    #[test]
    fn intake_filter_directory_patterns_accept_a_trailing_slash_and_require_a_name_match() {
        for (syntax, pattern, path, matched) in [
            (Glob, "cache", "parent/cache/", true),
            (Glob, "cache/", "parent/cache/", true),
            (Regex, "cache", "parent/cache/", true),
            (Regex, "cache/", "parent/cache/", true),
            (Regex, "(?:cache|temp)/$", "parent/temp/", true),
            (Glob, "[0-9]*", "parent/cache/", false),
            (Regex, "[0-9]*", "parent/cache/", false),
            (Regex, "(temp)?", "parent/cache/", false),
            (Regex, "(temp)?", "parent/temp/", true),
            (Regex, "[/]", "parent/cache/", false),
        ] {
            let filter = Filter::compile(&[FilterRule {
                action: Exclude,
                target: Directory,
                syntax,
                pattern: pattern.into(),
            }])
            .unwrap();
            assert_eq!(
                filter.evaluate(Directory, path).rule_index.is_some(),
                matched,
                "{syntax:?} {pattern:?} on {path:?}"
            );
        }
    }

    #[test]
    fn intake_filter_preserves_regex_anchors_and_glob_class_literals() {
        for (syntax, pattern, matches, misses) in [
            (Regex, "/a|b", ["a", "b"], ["sub/b", "ax"]),
            (Regex, "a|b", ["sub/a", "sub/b"], ["xa", "bx"]),
            (Regex, "/a(?i)b", ["ab", "aB"], ["Ab", "sub/ab"]),
            (Regex, "/(?m)a|b", ["a", "b"], ["x\nb", "a\nx"]),
            (Glob, "/a[!0-9]b", ["axb", "a-b"], ["a/b", "a0b"]),
            (Glob, "[:alpha:]", [":", "a"], ["z", "alpha"]),
        ] {
            let filter = Filter::compile(&[FilterRule {
                action: Exclude,
                target: File,
                syntax,
                pattern: pattern.into(),
            }])
            .unwrap();
            for (path, matched) in matches
                .into_iter()
                .map(|p| (p, true))
                .chain(misses.into_iter().map(|p| (p, false)))
            {
                assert_eq!(
                    filter.evaluate(File, path).rule_index.is_some(),
                    matched,
                    "{pattern:?} on {path:?}"
                );
            }
        }
    }

    #[test]
    fn intake_filter_refuses_unsupported_globs_and_unbalanced_regex() {
        for (syntax, pattern, reason) in [
            (Glob, "", refusal::GLOB_INVALID),
            (Glob, "{a,b}", refusal::GLOB_INVALID),
            (Glob, "[a/b]", refusal::GLOB_INVALID),
            (Glob, "[z-a]", refusal::GLOB_INVALID),
            (Regex, "", refusal::REGEX_INVALID),
            (Regex, "/", refusal::REGEX_INVALID),
            (Regex, "a)|(b", refusal::REGEX_INVALID),
        ] {
            let result = Filter::compile(&[FilterRule {
                action: Include,
                target: File,
                syntax,
                pattern: pattern.into(),
            }]);
            assert_eq!(result.err().unwrap().validation_reason(), Some(reason));
        }
    }
}

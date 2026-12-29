use regex::{Regex, RegexBuilder};
use unicode_normalization::UnicodeNormalization;

use super::refusal::{self, refused};
use crate::AppResult;

const MAX_RULES: usize = 32;
const MAX_PATTERN_BYTES: usize = 512;
const PROGRAM_BYTES: usize = 128 * 1024;
const NEST_LIMIT: u32 = 32;

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
pub enum FilterAction {
    Include,
    Exclude,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
pub enum FilterTarget {
    File,
    Directory,
}

#[derive(Clone, Copy, Debug, serde::Serialize)]
pub enum FilterSyntax {
    Glob,
    Regex,
}

#[derive(Clone, Debug, serde::Serialize)]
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
        for (index, &(action, rule_target, ref matcher)) in self.0.iter().enumerate() {
            if rule_target == target && matcher.is_match(path) {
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
        .map_or(("(?:^|/)", normalized.as_str()), |body| ("^", body));
    let body = match rule.syntax {
        FilterSyntax::Glob => {
            glob(pattern).ok_or_else(|| refused(refusal::GLOB_INVALID, Some(index), None))?
        }
        FilterSyntax::Regex => {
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
    RegexBuilder::new(&format!("{anchor}(?:{body})$"))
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
    fn intake_filter_refuses_unsupported_globs_and_unbalanced_regex() {
        for (syntax, pattern, reason) in [
            (Glob, "{a,b}", refusal::GLOB_INVALID),
            (Glob, "[a/b]", refusal::GLOB_INVALID),
            (Glob, "[z-a]", refusal::GLOB_INVALID),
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

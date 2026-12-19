//! Credential redaction for indexer and tracker URLs.
//!
//! Torznab/Newznab download links carry the operator's indexer key in the
//! query string (`...&apikey=...` or Jackett's `jackett_apikey`), and private
//! trackers do the same with `passkey`, `rss_key`, `token`, `auth`, `authkey`
//! or `torrent_pass`. Feed and download URLs may also embed HTTP userinfo
//! (`https://user:pass@host/...`). The live URL is needed to fetch the
//! release, but every copy that is persisted for display, sent in a
//! notification, or written to a log must lose the credential first.

use std::sync::OnceLock;

use regex::{Captures, Regex};

/// Replacement written in place of a credential value.
pub const REDACTED_SECRET: &str = "[redacted]";

/// Every query parameter that carries a credential, lowercased with `_` and
/// `-` removed. The single source for both the redactor and the stored
/// release-attempt hint.
const CREDENTIAL_PARAMETER_NAMES: &[&str] = &[
    "apikey",
    "apiaccess",
    "token",
    "auth",
    "password",
    "passkey",
    "jackettapikey",
    "rsskey",
    "authkey",
    "torrentpass",
];

/// Whether a query parameter name carries a credential. Case and `_`/`-`
/// separators are ignored; a name that merely contains a credential word
/// (`oauth`, `x_token`, `torrent_passes`) does not.
pub fn is_credential_parameter_name(name: &str) -> bool {
    let normalized = name.to_ascii_lowercase().replace(['_', '-'], "");
    CREDENTIAL_PARAMETER_NAMES.contains(&normalized.as_str())
}

fn query_param_regex() -> &'static Regex {
    static REGEX: OnceLock<Regex> = OnceLock::new();
    REGEX.get_or_init(|| {
        // Only consume the name so nested assignments can be scanned once,
        // without recursively rescanning their entire remaining value.
        Regex::new(r#"(?P<name>(?:[A-Za-z0-9_.+-]|%[0-9A-Fa-f]{2})+)="#)
            .expect("query parameter regex should compile")
    })
}

fn query_value_regex() -> &'static Regex {
    static REGEX: OnceLock<Regex> = OnceLock::new();
    REGEX.get_or_init(|| {
        // Match an already-redacted value first to preserve idempotence.
        Regex::new(r#"^(?:\[redacted\]|[^&#;\s"'<>),\]}]+)"#)
            .expect("query value regex should compile")
    })
}

fn encoded_query_param_regex() -> &'static Regex {
    static REGEX: OnceLock<Regex> = OnceLock::new();
    REGEX.get_or_init(|| {
        // A URL carried percent-encoded inside another one, such as a magnet
        // link's `tr=` announce URL: `%3F`/`%26` start a parameter, `%3D`
        // ends its name, and the value runs to the next `&` or `%26`.
        Regex::new(
            r#"(?i)(?P<prefix>(?:%3F|%26)(?P<name>(?:[A-Za-z0-9_.+-]|%[0-9a-f]{2})+?)%3D)(?P<value>%5Bredacted%5D|(?:[^&#;%\s"'<>),\]}]|%(?:[013-9a-f][0-9a-f]|2[0-57-9a-f]))+)"#,
        )
        .expect("encoded query parameter regex should compile")
    })
}

fn url_userinfo_regex() -> &'static Regex {
    static REGEX: OnceLock<Regex> = OnceLock::new();
    REGEX.get_or_init(|| {
        // The authority's userinfo runs from `scheme://` to the last `@` before
        // the path, query or fragment. An already-redacted userinfo matches
        // again and is rewritten to itself, so redaction stays idempotent.
        Regex::new(r#"(?i)(?P<scheme>\b[a-z][a-z0-9+.-]*://)(?P<userinfo>[^/?#\s"'<>]+)@"#)
            .expect("url userinfo regex should compile")
    })
}

/// Replace the value of every credential-bearing query parameter in `raw` with
/// [`REDACTED_SECRET`], and replace any URL userinfo (`user:pass@`) with
/// [`REDACTED_SECRET`], leaving the rest of the text (scheme, host, path, other
/// parameters, fragment) untouched. Text without such a parameter is returned
/// unchanged, so this is safe to run over free-form strings and values that
/// may already have been redacted.
pub fn redact_url_credentials(raw: &str) -> String {
    redact_url_credentials_with_parameter(raw, None)
}

/// Redact common credential names plus the effective name from an indexer's
/// host-resolved profile. Only secret values change; public URL metadata stays intact.
pub fn redact_url_credentials_with_parameter(raw: &str, parameter: Option<&str>) -> String {
    let without_userinfo = url_userinfo_regex().replace_all(raw, |captures: &Captures<'_>| {
        format!("{}{REDACTED_SECRET}@", &captures["scheme"])
    });
    let plain = redact_plain_query_params(&without_userinfo, parameter);
    encoded_query_param_regex()
        .replace_all(&plain, |captures: &Captures<'_>| {
            if matches_credential_parameter(&captures["name"], parameter) {
                format!("{}%5Bredacted%5D", &captures["prefix"])
            } else {
                captures[0].to_string()
            }
        })
        .into_owned()
}

fn matches_credential_parameter(name: &str, parameter: Option<&str>) -> bool {
    let decoded = url::form_urlencoded::parse(name.as_bytes())
        .next()
        .map(|(name, _)| name);
    let name = decoded.as_deref().unwrap_or(name);
    is_credential_parameter_name(name)
        || parameter
            .is_some_and(|parameter| !parameter.is_empty() && name.eq_ignore_ascii_case(parameter))
}

fn redact_plain_query_params(raw: &str, parameter: Option<&str>) -> String {
    let mut output = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(captures) = query_param_regex().captures(rest) {
        let prefix = captures.get(0).expect("matched parameter");
        output.push_str(&rest[..prefix.end()]);
        rest = &rest[prefix.end()..];
        if matches_credential_parameter(&captures["name"], parameter)
            && let Some(value) = query_value_regex().find(rest)
        {
            output.push_str(REDACTED_SECRET);
            rest = &rest[value.end()..];
        }
        // Kept values can contain nested URLs or assignments. Continue from
        // their start using the same loop, with constant stack usage.
    }
    output.push_str(rest);
    output
}

/// Remove credentials from a domain event before it is stored, so the event
/// log never holds a live indexer or tracker key.
pub(crate) fn redact_new_domain_event(event: &mut scryer_domain::NewDomainEvent) {
    use scryer_domain::DomainEventPayload as Payload;
    let source_hint = match &mut event.payload {
        Payload::ReleaseGrabbed(data) => &mut data.source_hint,
        Payload::DownloadFailed(data) => &mut data.source_hint,
        Payload::ReleaseBlocklisted(data) => &mut data.source_hint,
        _ => return,
    };
    *source_hint = redact_optional_url_credentials(source_hint.take());
}

/// [`redact_url_credentials`] over an optional value.
pub fn redact_optional_url_credentials(value: Option<String>) -> Option<String> {
    value.map(|value| redact_url_credentials(&value))
}

/// Written in place of every query value by [`redact_endpoint_url`], and in
/// place of the whole value when it does not parse as a URL.
pub const REDACTED_ENDPOINT_VALUE: &str = "REDACTED";

/// The form of a configured service endpoint that is safe to log or put in an
/// error: scheme, host, port and path stay, userinfo and the fragment go, and
/// every query parameter keeps its name but loses its value. A parameter with
/// an empty value (`?<token>`) loses its name too, since the name is then the
/// only place a key can be. Unlike [`redact_url_credentials`], this does not
/// depend on the parameter's name: an endpoint such as the metadata gateway's
/// may carry its key under any name. A value that does not parse as a URL is
/// replaced whole, so the original text never comes back out.
pub fn redact_endpoint_url(raw: &str) -> String {
    let Ok(mut url) = url::Url::parse(raw) else {
        return REDACTED_ENDPOINT_VALUE.to_string();
    };
    // Both setters only fail for URLs that cannot carry userinfo at all.
    let _ = url.set_username("");
    let _ = url.set_password(None);
    url.set_fragment(None);
    if url.query().is_some() {
        let names = url
            .query_pairs()
            .map(|(name, value)| {
                if value.is_empty() {
                    REDACTED_ENDPOINT_VALUE.to_string()
                } else {
                    name.into_owned()
                }
            })
            .collect::<Vec<_>>();
        let mut pairs = url.query_pairs_mut();
        pairs.clear();
        for name in &names {
            pairs.append_pair(name, REDACTED_ENDPOINT_VALUE);
        }
    }
    url.to_string()
}

/// Shortest secret [`EndpointSecrets`] replaces inside remote text. Replacing
/// a shorter one everywhere would also blank out status codes and ordinary
/// words, so an endpoint with a shorter secret has its remote text omitted
/// whole instead.
const MIN_ENDPOINT_SECRET_LEN: usize = 4;

/// What [`EndpointSecrets`] returns in place of remote text when the endpoint
/// has a secret too short to replace safely.
pub const REMOTE_TEXT_OMITTED: &str = "[remote text omitted]";

/// The secret parts of a configured endpoint, kept so that text coming back
/// from the remote side (an error body, a GraphQL error message) can be
/// cleaned before it is logged or returned: a gateway or proxy that echoes the
/// request URI would otherwise put the key back in the log.
///
/// The secrets are the userinfo and every query value (or the name, for a
/// parameter with an empty value, as in [`redact_endpoint_url`]), each both as
/// written in the URL and percent-decoded. Redaction only replaces text for
/// display; it never decides anything. When any secret is shorter than four
/// bytes the remote text is omitted whole, see [`REMOTE_TEXT_OMITTED`].
#[derive(Clone, Default, PartialEq, Eq)]
pub struct EndpointSecrets {
    /// Longest first, so a secret that contains another is replaced whole.
    values: Vec<String>,
    /// Secrets of one to three bytes; any of them omits remote text whole.
    short: Vec<String>,
}

impl EndpointSecrets {
    /// The secrets of `raw`. A value that does not parse as a URL yields none:
    /// such a value never reaches a request, so nothing can echo it.
    pub fn from_endpoint(raw: &str) -> Self {
        let Ok(url) = url::Url::parse(raw) else {
            return Self::default();
        };
        let mut values = Vec::new();
        let mut push = |raw: &str| {
            values.push(raw.to_string());
            values.push(percent_decode(raw));
        };
        push(url.username());
        if let Some(password) = url.password() {
            push(password);
        }
        for pair in url.query().unwrap_or_default().split('&') {
            match pair.split_once('=') {
                Some((_, value)) if !value.is_empty() => push(value),
                Some((name, _)) => push(name),
                None => push(pair),
            }
        }
        // A query value is form-encoded, so `+` also stands for a space.
        let form_decoded = url
            .query_pairs()
            .map(|(name, value)| if value.is_empty() { name } else { value })
            .map(|value| value.into_owned())
            .collect::<Vec<_>>();
        values.extend(form_decoded);
        // Debug-escaped forms, as they appear in escaped response previews.
        let escaped = values
            .iter()
            .map(|value| value.escape_debug().to_string())
            .collect::<Vec<_>>();
        values.extend(escaped);
        values.retain(|value| !value.is_empty());
        let (mut values, mut short): (Vec<_>, Vec<_>) = values
            .into_iter()
            .partition(|value| value.len() >= MIN_ENDPOINT_SECRET_LEN);
        for list in [&mut values, &mut short] {
            list.sort_by(|left, right| right.len().cmp(&left.len()).then(left.cmp(right)));
            list.dedup();
        }
        Self { values, short }
    }

    /// Whether there is anything to redact.
    pub fn is_empty(&self) -> bool {
        self.values.is_empty() && self.short.is_empty()
    }

    /// Every secret of four bytes or more, for registering with another
    /// redactor.
    pub fn values(&self) -> &[String] {
        &self.values
    }

    /// Every secret shorter than four bytes. Remote text is omitted whole
    /// while any exists; another redactor may still want to register them.
    pub fn short_values(&self) -> &[String] {
        &self.short
    }

    /// `text` with every occurrence of a secret replaced by
    /// [`REDACTED_ENDPOINT_VALUE`], or [`REMOTE_TEXT_OMITTED`] in its place
    /// when the endpoint has a secret too short to replace safely.
    pub fn redact(&self, text: &str) -> String {
        if !self.short.is_empty() {
            return REMOTE_TEXT_OMITTED.to_string();
        }
        let mut output = text.to_string();
        for secret in &self.values {
            if output.contains(secret.as_str()) {
                output = output.replace(secret.as_str(), REDACTED_ENDPOINT_VALUE);
            }
        }
        output
    }

    /// [`Self::redact`] for text cut off at a length limit: a secret split by
    /// the cut leaves a prefix at the very end, and that prefix goes too.
    pub fn redact_truncated(&self, text: &str) -> String {
        if !self.short.is_empty() {
            return REMOTE_TEXT_OMITTED.to_string();
        }
        let mut output = self.redact(text);
        let cut = self
            .values
            .iter()
            .filter_map(|secret| {
                (MIN_ENDPOINT_SECRET_LEN..secret.len())
                    .rev()
                    .filter(|len| secret.is_char_boundary(*len))
                    .find(|len| output.ends_with(&secret[..*len]))
            })
            .max();
        if let Some(len) = cut {
            output.truncate(output.len() - len);
            output.push_str(REDACTED_ENDPOINT_VALUE);
        }
        output
    }
}

impl std::fmt::Debug for EndpointSecrets {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EndpointSecrets")
            .field("count", &(self.values.len() + self.short.len()))
            .finish()
    }
}

/// Percent-decodes `raw` without the form rule that turns `+` into a space.
fn percent_decode(raw: &str) -> String {
    let encoded = format!("v={}", raw.replace('+', "%2B"));
    url::form_urlencoded::parse(encoded.as_bytes())
        .next()
        .map(|(_, value)| value.into_owned())
        .unwrap_or_default()
}

/// A `Debug`/`Display` view of a URL that prints it with credentials removed.
/// Use it in log fields for a value that must keep its live credential.
pub struct RedactedUrl<'a>(pub &'a str);

impl std::fmt::Display for RedactedUrl<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&redact_url_credentials(self.0))
    }
}

impl std::fmt::Debug for RedactedUrl<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Debug::fmt(&redact_url_credentials(self.0), f)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_configured_parameter_without_changing_public_metadata() {
        for (name, wire_name) in [
            ("key", "KeY"),
            ("key", "%6bey"),
            ("access.key", "access%2Ekey"),
        ] {
            let raw = format!(
                "https://user:secret@host.invalid/details?{wire_name}=custom-secret&id=42&user=reader&other_key=keep&apikey=common-secret"
            );
            let clean = redact_url_credentials_with_parameter(&raw, Some(name));
            assert!(!clean.contains("secret"), "{clean}");
            assert!(
                clean.contains("id=42&user=reader&other_key=keep"),
                "{clean}"
            );
            assert_eq!(
                redact_url_credentials_with_parameter(&clean, Some(name)),
                clean
            );

            let raw = format!(
                "https://host.invalid/?next=https%3A%2F%2Fother.invalid%2F%3F{wire_name}%3Dcustom-secret%26id%3D42"
            );
            let clean = redact_url_credentials_with_parameter(&raw, Some(name));
            assert!(!clean.contains("custom-secret"), "{clean}");
            assert!(clean.contains("%26id%3D42"), "{clean}");
            assert_eq!(
                redact_url_credentials_with_parameter(&clean, Some(name)),
                clean
            );
        }
        let ordinary = "https://host.invalid/?key=public&monkey=keep";
        assert_eq!(redact_url_credentials(ordinary), ordinary);
        assert_eq!(
            redact_url_credentials_with_parameter(ordinary, Some("other")),
            ordinary
        );
    }

    #[test]
    fn redacts_every_credential_parameter_name() {
        for name in [
            "apikey",
            "api_key",
            "api-key",
            "passkey",
            "pass_key",
            "token",
            "rss_key",
            "rsskey",
            "rss-key",
            "auth",
            "authkey",
            "jackett_apikey",
            "torrent_pass",
            "apiaccess",
            "api_access",
            "password",
            "Password",
        ] {
            let url = format!("https://indexer.invalid/api?t=get&{name}=s3cret&id=42");
            assert_eq!(
                redact_url_credentials(&url),
                format!("https://indexer.invalid/api?t=get&{name}=[redacted]&id=42"),
                "parameter {name}"
            );
        }
    }

    #[test]
    fn parameter_names_match_case_insensitively() {
        assert_eq!(
            redact_url_credentials(
                "https://indexer.invalid/api?ApiKey=abc&PASSKEY=def&Rss_Key=ghi"
            ),
            "https://indexer.invalid/api?ApiKey=[redacted]&PASSKEY=[redacted]&Rss_Key=[redacted]"
        );
    }

    #[test]
    fn redacts_tracker_and_jackett_keys_and_keeps_unrelated_parameters() {
        assert_eq!(
            redact_url_credentials(
                "https://tracker.invalid/dl?Jackett_ApiKey=aaa&AUTHKEY=bbb&Torrent_Pass=ccc&torrent_id=7&file=Paper+Lantern"
            ),
            "https://tracker.invalid/dl?Jackett_ApiKey=[redacted]&AUTHKEY=[redacted]&Torrent_Pass=[redacted]&torrent_id=7&file=Paper+Lantern"
        );
    }

    #[test]
    fn redacts_multiple_parameters_and_keeps_the_rest_of_the_url() {
        assert_eq!(
            redact_url_credentials(
                "https://tracker.invalid/dl/77.torrent?passkey=aaa&name=Paper+Lantern&token=bbb"
            ),
            "https://tracker.invalid/dl/77.torrent?passkey=[redacted]&name=Paper+Lantern&token=[redacted]"
        );
    }

    #[test]
    fn stops_the_value_at_a_fragment() {
        assert_eq!(
            redact_url_credentials("https://indexer.invalid/get?id=9&apikey=zzz#details"),
            "https://indexer.invalid/get?id=9&apikey=[redacted]#details"
        );
    }

    #[test]
    fn leaves_text_without_credentials_untouched() {
        for raw in [
            "Harbor.Lights.2031.1080p.WEB-DL-NOGRP",
            "https://indexer.invalid/get/harbor-lights.nzb",
            "magnet:?xt=urn:btih:abcdef&dn=Harbor+Lights",
            "https://indexer.invalid/api?oauth=keep&x_token=keep",
            "https://tracker.invalid/dl?torrent_passes=keep&x_authkey=keep",
            "weaver://job/job-1",
        ] {
            assert_eq!(redact_url_credentials(raw), raw);
        }
    }

    #[test]
    fn redacts_url_userinfo() {
        assert_eq!(
            redact_url_credentials("https://feeduser:s3cret@lists.invalid/feed.json?page=2"),
            "https://[redacted]@lists.invalid/feed.json?page=2"
        );
        assert_eq!(
            redact_url_credentials("see http://token-only@lists.invalid/rss and more"),
            "see http://[redacted]@lists.invalid/rss and more"
        );
        assert_eq!(
            redact_url_credentials("https://user:p@ss@lists.invalid/x?apikey=k"),
            "https://[redacted]@lists.invalid/x?apikey=[redacted]"
        );
    }

    #[test]
    fn leaves_at_signs_outside_the_authority_untouched() {
        for raw in [
            "https://lists.invalid/users/@someone/feed",
            "https://lists.invalid/feed?contact=a@b.invalid",
            "mailto:someone@lists.invalid",
            "someone@lists.invalid",
        ] {
            assert_eq!(redact_url_credentials(raw), raw);
        }
    }

    #[test]
    fn userinfo_redaction_is_idempotent() {
        let once = redact_url_credentials("https://u:p@lists.invalid/a");
        assert_eq!(redact_url_credentials(&once), once);
    }

    #[test]
    fn redacts_credentials_of_a_magnet_announce_url() {
        assert_eq!(
            redact_url_credentials(
                "magnet:?xt=urn:btih:abcdef&dn=Harbor+Lights&tr=https%3A%2F%2Ftracker.invalid%2Fannounce%3Fpasskey%3Ds3cret%26torrent_id%3D7"
            ),
            "magnet:?xt=urn:btih:abcdef&dn=Harbor+Lights&tr=https%3A%2F%2Ftracker.invalid%2Fannounce%3Fpasskey%3D%5Bredacted%5D%26torrent_id%3D7"
        );
        assert_eq!(
            redact_url_credentials(
                "magnet:?xt=urn:btih:abcdef&tr=https://tracker.invalid/announce?authkey=s3cret"
            ),
            "magnet:?xt=urn:btih:abcdef&tr=https://tracker.invalid/announce?authkey=[redacted]"
        );
        let once = redact_url_credentials(
            "magnet:?xt=urn:btih:abcdef&tr=http%3A%2F%2Ft.invalid%2Fa%3Fpasskey%3Dk",
        );
        assert_eq!(redact_url_credentials(&once), once);
    }

    #[test]
    fn credential_parameter_names_are_one_list() {
        for name in [
            "ApiKey",
            "api-access",
            "PASSWORD",
            "torrent_pass",
            "Rss_Key",
        ] {
            assert!(is_credential_parameter_name(name), "{name}");
        }
        for name in ["oauth", "x_token", "torrent_passes", "x_authkey", "id"] {
            assert!(!is_credential_parameter_name(name), "{name}");
        }
    }

    #[test]
    fn a_grab_event_loses_its_indexer_key_before_it_is_stored() {
        use scryer_domain::{
            DomainEventActorKind, DomainEventPayload, DomainEventStream, DomainExternalIds,
            MediaFacet, NewDomainEvent, ReleaseGrabbedEventData, TitleContextSnapshot,
        };
        let mut event = NewDomainEvent {
            event_id: "event-1".to_string(),
            occurred_at: chrono::Utc::now(),
            actor_kind: DomainEventActorKind::System,
            actor_user_id: None,
            actor_display_name: "system".to_string(),
            title_id: Some("title-1".to_string()),
            facet: Some(MediaFacet::Movie),
            correlation_id: None,
            causation_id: None,
            schema_version: 1,
            stream: DomainEventStream::Title {
                title_id: "title-1".to_string(),
            },
            payload: DomainEventPayload::ReleaseGrabbed(ReleaseGrabbedEventData {
                title: TitleContextSnapshot {
                    title_name: "Harbor Lights".to_string(),
                    facet: MediaFacet::Movie,
                    external_ids: DomainExternalIds::default(),
                    poster_url: None,
                    year: None,
                },
                source_title: Some("Harbor.Lights.2031.1080p.WEB-DL-NOGRP".to_string()),
                source_hint: Some(
                    "https://indexer.invalid/api?t=get&id=9&apiaccess=s3cret".to_string(),
                ),
                source_provider: None,
                download_id: None,
                episode_ids: Vec::new(),
                release_facts: None,
                profile_slot: scryer_domain::ProfileSlot::main(),
            }),
        };
        redact_new_domain_event(&mut event);
        let DomainEventPayload::ReleaseGrabbed(data) = event.payload else {
            panic!("payload kind should not change");
        };
        assert_eq!(
            data.source_hint.as_deref(),
            Some("https://indexer.invalid/api?t=get&id=9&apiaccess=[redacted]")
        );
    }

    #[test]
    fn failed_and_blocklisted_events_scrub_their_source_hint() {
        use scryer_domain::*;
        let hint = "https://indexer.invalid/api?t=get&id=9&apikey=s3cret";
        let data = serde_json::json!({ "source_hint": hint });
        for payload in [
            DomainEventPayload::DownloadFailed(serde_json::from_value(data.clone()).unwrap()),
            DomainEventPayload::ReleaseBlocklisted(serde_json::from_value(data.clone()).unwrap()),
        ] {
            let mut event = NewDomainEvent {
                event_id: "event-1".to_string(),
                occurred_at: chrono::Utc::now(),
                actor_kind: DomainEventActorKind::System,
                actor_user_id: None,
                actor_display_name: "system".to_string(),
                title_id: None,
                facet: None,
                correlation_id: None,
                causation_id: None,
                schema_version: 1,
                stream: DomainEventStream::Title {
                    title_id: "title-1".to_string(),
                },
                payload,
            };
            redact_new_domain_event(&mut event);
            let source_hint = match event.payload {
                DomainEventPayload::DownloadFailed(data) => data.source_hint,
                DomainEventPayload::ReleaseBlocklisted(data) => data.source_hint,
                _ => panic!("payload kind should not change"),
            };
            assert_eq!(
                source_hint.as_deref(),
                Some("https://indexer.invalid/api?t=get&id=9&apikey=[redacted]")
            );
        }
    }

    #[test]
    fn deeply_nested_assignments_redact_without_recursion() {
        let prefix = "x=".repeat(100_000);
        let raw = format!("{prefix}apikey=secret&token=other&id=42");
        let expected = format!("{prefix}apikey=[redacted]&token=[redacted]&id=42");
        assert_eq!(redact_url_credentials(&raw), expected);
        assert_eq!(redact_url_credentials(&expected), expected);
        let plain = format!("{prefix}value");
        assert_eq!(redact_url_credentials(&plain), plain);
    }

    #[test]
    fn redaction_is_idempotent() {
        let once = redact_url_credentials("https://indexer.invalid/api?apikey=abc&t=get");
        assert_eq!(redact_url_credentials(&once), once);
    }

    #[test]
    fn redacted_url_view_hides_the_key_in_display_and_debug() {
        let url = "https://indexer.invalid/api?t=get&apikey=live-key";
        assert!(!format!("{}", RedactedUrl(url)).contains("live-key"));
        assert!(!format!("{:?}", RedactedUrl(url)).contains("live-key"));
    }

    #[test]
    fn endpoint_redaction_hides_every_query_value_and_the_userinfo() {
        let raw = "https://user:fixture-pass@gateway.invalid:8443/graphql?key=fixture-key-123&region=eu#frag-secret";
        let redacted = redact_endpoint_url(raw);
        assert_eq!(
            redacted,
            "https://gateway.invalid:8443/graphql?key=REDACTED&region=REDACTED"
        );
        for secret in [
            "user",
            "fixture-pass",
            "fixture-key-123",
            "eu",
            "frag-secret",
        ] {
            assert!(!redacted.contains(secret), "{secret} leaked: {redacted}");
        }
    }

    #[test]
    fn endpoint_redaction_keeps_a_plain_endpoint_and_is_idempotent() {
        let plain = "https://smg.example.test/graphql";
        assert_eq!(redact_endpoint_url(plain), plain);
        let once = redact_endpoint_url("http://127.0.0.1:9000/graphql?key=fixture-key");
        assert_eq!(once, "http://127.0.0.1:9000/graphql?key=REDACTED");
        assert_eq!(redact_endpoint_url(&once), once);
    }

    #[test]
    fn endpoint_redaction_hides_a_bare_parameter_name() {
        let redacted = redact_endpoint_url("https://gateway.invalid/graphql?fixturebaretoken&v=2");
        assert_eq!(
            redacted,
            "https://gateway.invalid/graphql?REDACTED=REDACTED&v=REDACTED"
        );
        assert!(!redacted.contains("fixturebaretoken"), "{redacted}");
        assert_eq!(redact_endpoint_url(&redacted), redacted);
    }

    #[test]
    fn endpoint_secrets_redact_echoed_text_in_every_spelling() {
        let secrets = EndpointSecrets::from_endpoint(
            "https://fixture-user:fixture-pass@gateway.invalid/graphql?key=fixture%2Fkey+1&fixturebaretoken&mode=fixturemode",
        );
        let echoed = "GET /graphql?key=fixture%2Fkey+1&fixturebaretoken&v=2 by fixture-user:fixture-pass \
                      decoded fixture/key+1 or fixture/key 1, still HTTP 502";
        let redacted = secrets.redact(echoed);
        for secret in [
            "fixture%2Fkey+1",
            "fixture/key",
            "fixturebaretoken",
            "fixture-user",
            "fixture-pass",
        ] {
            assert!(!redacted.contains(secret), "{secret} leaked: {redacted}");
        }
        // Text that is not a secret survives, short numbers included.
        assert!(redacted.contains("v=2"), "{redacted}");
        assert!(redacted.contains("HTTP 502"), "{redacted}");
        assert!(secrets.short_values().is_empty());
        assert!(!format!("{secrets:?}").contains("fixture"));
    }

    #[test]
    fn a_short_endpoint_secret_omits_remote_text_whole() {
        // A two-byte key cannot be replaced without blanking out every "k7".
        let secrets = EndpointSecrets::from_endpoint(
            "https://gateway.invalid/graphql?key=k7&region=fixture-region",
        );
        assert_eq!(secrets.short_values(), ["k7"]);
        assert!(!secrets.is_empty());
        for text in ["rejected /graphql?key=k7", "nothing secret, HTTP 502"] {
            assert_eq!(secrets.redact(text), REMOTE_TEXT_OMITTED);
            assert_eq!(secrets.redact_truncated(text), REMOTE_TEXT_OMITTED);
        }
        let password = EndpointSecrets::from_endpoint("https://user:pw@gateway.invalid/graphql");
        assert_eq!(password.short_values(), ["pw"]);
        assert!(!format!("{secrets:?}").contains("k7"));
    }

    #[test]
    fn endpoint_secrets_redact_a_prefix_left_by_truncation() {
        let secrets =
            EndpointSecrets::from_endpoint("https://gateway.invalid/graphql?key=fixture-key-7f3a");
        assert_eq!(
            secrets.redact_truncated("echo: key=fixture-ke"),
            "echo: key=REDACTED"
        );
        assert_eq!(secrets.redact_truncated("echo: fix"), "echo: fix");
        assert!(EndpointSecrets::from_endpoint("https://smg.example.test/graphql").is_empty());
        assert!(EndpointSecrets::from_endpoint("not a url?key=fixture-key").is_empty());
    }

    #[test]
    fn endpoint_redaction_never_echoes_an_unparseable_value() {
        for raw in ["not a url?key=fixture-key", "", "/graphql?key=fixture-key"] {
            assert_eq!(redact_endpoint_url(raw), REDACTED_ENDPOINT_VALUE, "{raw}");
        }
    }
}

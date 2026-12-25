static PLUGIN_HTTP_RATE_LIMITS: LazyLock<RateLimitRegistry> = LazyLock::new(RateLimitRegistry::new);
static DEFAULT_PLUGIN_HTTP_CLIENT: LazyLock<Result<OutboundHttpClient, String>> =
    LazyLock::new(build_plugin_http_client);
#[cfg(test)]
static RULE_PACK_PLUGIN_HTTP_CLIENT: LazyLock<Result<OutboundHttpClient, String>> =
    LazyLock::new(build_plugin_http_client);
const PLUGIN_HTTP_MAX_VALIDATED_REDIRECTS: usize = 3;

#[derive(Clone, Copy, Eq, PartialEq)]
enum PluginRedirectPolicy {
    Reject,
    FollowValidated,
}

#[derive(Debug)]
struct FetchedPluginBytes {
    bytes: Vec<u8>,
    actual_url: String,
}

#[derive(Clone, Copy)]
enum PluginHttpClientProfile {
    DefaultFetch,
    #[cfg(test)]
    RulePackFetch,
}
fn build_plugin_http_client() -> Result<OutboundHttpClient, String> {
    Ok(OutboundHttpClient::new(
        no_redirect_reqwest_client(),
        PLUGIN_HTTP_RATE_LIMITS.clone(),
    ))
}
fn plugin_http_client(profile: PluginHttpClientProfile) -> AppResult<&'static OutboundHttpClient> {
    let cached = match profile {
        PluginHttpClientProfile::DefaultFetch => &*DEFAULT_PLUGIN_HTTP_CLIENT,
        #[cfg(test)]
        PluginHttpClientProfile::RulePackFetch => &*RULE_PACK_PLUGIN_HTTP_CLIENT,
    };

    cached
        .as_ref()
        .map_err(|error| AppError::Repository(error.clone()))
}
fn map_plugin_outbound_error(label: &str, error: OutboundHttpError) -> AppError {
    match error {
        OutboundHttpError::DispatchRejected => {
            AppError::canceled(format!("failed to download {label}: dispatch rejected"))
        }
        OutboundHttpError::RateLimited(rate_limited) => {
            let retry_after = rate_limited.retry_after.filter(|delay| !delay.is_zero());
            AppError::rate_limited_temporary_unavailable(
                match retry_after {
                    Some(delay) => format!(
                        "failed to download {label}: rate limited, retry after {}s",
                        delay.as_secs()
                    ),
                    None => format!("failed to download {label}: rate limited"),
                },
                retry_after,
                RateLimitCooldownAction::AlreadyRecorded,
            )
        }
        OutboundHttpError::Transport { source, .. } => {
            AppError::Repository(format!("failed to download {label}: {source}"))
        }
    }
}
/// Tests only: `host:port` origins a test serves plugin repositories from.
/// Plugin fetches refuse loopback addresses, so a test fixture server is
/// reachable only once its exact origin is listed here. Every other address,
/// including other ports on the same host, keeps the public-address check.
#[cfg(test)]
static TEST_PLUGIN_ORIGINS: LazyLock<std::sync::Mutex<std::collections::HashSet<String>>> =
    LazyLock::new(Default::default);

/// Tests only: let plugin fetches reach the fixture server at `base_url`.
#[cfg(all(test, feature = "runtime-plugin-trust"))]
pub(crate) fn allow_test_plugin_origin(base_url: &str) {
    let url = reqwest::Url::parse(base_url).expect("test plugin origin should parse");
    let origin = format!(
        "{}:{}",
        url.host_str()
            .expect("test plugin origin should have a host"),
        url.port_or_known_default()
            .expect("test plugin origin should have a port")
    );
    TEST_PLUGIN_ORIGINS
        .lock()
        .expect("test plugin origins lock")
        .insert(origin);
}

/// Tests only: fetch `url` directly when a test registered its origin.
#[cfg(test)]
async fn fetch_plugin_bytes_from_test_origin(
    url: &str,
    label: &str,
    max_bytes: u64,
) -> AppResult<Option<FetchedPluginBytes>> {
    let Ok(parsed) = reqwest::Url::parse(url) else {
        return Ok(None);
    };
    let (Some(host), Some(port)) = (parsed.host_str(), parsed.port_or_known_default()) else {
        return Ok(None);
    };
    let registered = TEST_PLUGIN_ORIGINS
        .lock()
        .expect("test plugin origins lock")
        .contains(&format!("{host}:{port}"));
    if !registered {
        return Ok(None);
    }
    let response = no_redirect_reqwest_client()
        .get(parsed.clone())
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(|error| AppError::Repository(format!("failed to download {label}: {error}")))?;
    let bytes = read_plugin_body_bounded(response, max_bytes, label).await?;
    Ok(Some(FetchedPluginBytes {
        bytes,
        actual_url: parsed.to_string(),
    }))
}
async fn fetch_plugin_bytes_with_redirect_policy(
    url: &str,
    label: &str,
    scope: impl Into<String>,
    redirect_policy: PluginRedirectPolicy,
    max_bytes: u64,
) -> AppResult<FetchedPluginBytes> {
    #[cfg(test)]
    if let Some(fetched) = fetch_plugin_bytes_from_test_origin(url, label, max_bytes).await? {
        return Ok(fetched);
    }
    let outbound_http = plugin_http_client(PluginHttpClientProfile::DefaultFetch)?;
    let scope = scope.into();
    let target = scryer_outbound_http::prepare_untrusted_public_http_target(url, "plugin artifact")
        .await
        .map_err(map_artifact_destination_error)?;
    fetch_plugin_bytes_loop(
        outbound_http,
        target.client().clone(),
        target.url().clone(),
        label,
        scope,
        redirect_policy,
        max_bytes,
    )
    .await
}

async fn fetch_plugin_bytes_loop(
    outbound_http: &OutboundHttpClient,
    mut client: reqwest::Client,
    mut current_url: reqwest::Url,
    label: &str,
    scope: String,
    redirect_policy: PluginRedirectPolicy,
    max_bytes: u64,
) -> AppResult<FetchedPluginBytes> {
    let mut redirects_followed = 0;
    loop {
        let request_scope = if redirects_followed == 0 {
            scope.clone()
        } else {
            format!("{scope}:redirect:{redirects_followed}")
        };
        let response = outbound_http
            .send(plugin_request_policy(request_scope, label), || {
                client.get(current_url.clone())
            })
            .await
            .map_err(|error| map_plugin_outbound_error(label, error))?;
        if response.status().is_redirection() {
            if redirect_policy == PluginRedirectPolicy::Reject {
                return Err(AppError::validation_refused(
                    crate::error_reasons::plugins::ARTIFACT_REDIRECTS_NOT_ALLOWED,
                    format!("plugin artifact redirects are not allowed for {label}"),
                ));
            }
            if redirects_followed >= PLUGIN_HTTP_MAX_VALIDATED_REDIRECTS {
                return Err(AppError::validation_refused(
                    crate::error_reasons::plugins::ARTIFACT_REDIRECT_LIMIT_EXCEEDED,
                    format!("plugin artifact redirect limit exceeded for {label}"),
                ));
            }
            let location = response
                .headers()
                .get(reqwest::header::LOCATION)
                .ok_or_else(|| {
                    AppError::validation_refused(crate::error_reasons::plugins::ARTIFACT_REDIRECT_DID_NOT_INCLUDE_LOCATION_HEADER, format!(
                        "plugin artifact redirect for {label} did not include a Location header"
                    ))
                })?;
            let redirect_url = plugin_redirect_location_url(&current_url, location, label)?;
            let target = scryer_outbound_http::prepare_untrusted_public_http_target_from_url(
                redirect_url,
                "plugin artifact",
            )
            .await
            .map_err(map_artifact_destination_error)?;
            client = target.client().clone();
            current_url = target.url().clone();
            redirects_followed += 1;
            continue;
        }
        let response = response.error_for_status().map_err(|error| {
            AppError::Repository(format!("failed to download {label}: {error}"))
        })?;
        let bytes = read_plugin_body_bounded(response, max_bytes, label).await?;
        return Ok(FetchedPluginBytes {
            bytes,
            actual_url: current_url.to_string(),
        });
    }
}

/// The most bytes a fetch may transfer for a payload whose decoded size is
/// held to `output_limit`.
///
/// The payload's encoding is known only once the fetch has settled on a URL,
/// so the bound has to admit a compressed form of any payload the decoded
/// limit admits. Zstandard and Brotli grow incompressible input by well under
/// one part in a hundred plus a few framing bytes, so this leaves room for
/// every encoder's output; an uncompressed payload is still held to
/// `output_limit` exactly once it is read.
fn plugin_transfer_limit(output_limit: u64) -> u64 {
    output_limit
        .saturating_add(output_limit / 64)
        .saturating_add(64 * 1024)
}

/// Reads a plugin download within `max_bytes`, refusing it while it is read
/// rather than after it is held whole.
async fn read_plugin_body_bounded(
    response: reqwest::Response,
    max_bytes: u64,
    label: &str,
) -> AppResult<Vec<u8>> {
    let limit = usize::try_from(max_bytes).unwrap_or(usize::MAX);
    scryer_outbound_http::read_body_bounded(response, limit)
        .await
        .map_err(|error| match error {
            scryer_outbound_http::BoundedBodyError::TooLarge { .. } => {
                AppError::validation_refused(
                    crate::error_reasons::plugins::PAYLOAD_EXCEEDS_MAXIMUM_SIZE_BYTES,
                    format!("{label} payload exceeds maximum size of {max_bytes} bytes"),
                )
            }
            scryer_outbound_http::BoundedBodyError::Read(error) => {
                AppError::Repository(format!("failed to read {label}: {error}"))
            }
        })
}

fn plugin_redirect_location_url(
    current_url: &reqwest::Url,
    location: &reqwest::header::HeaderValue,
    label: &str,
) -> AppResult<reqwest::Url> {
    let location = location.to_str().map_err(|error| {
        AppError::validation_refused(
            crate::error_reasons::plugins::ARTIFACT_REDIRECT_INCLUDED_INVALID_LOCATION_HEADER,
            format!(
                "plugin artifact redirect for {label} included an invalid Location header: {error}"
            ),
        )
    })?;
    current_url.join(location).map_err(|error| {
        AppError::validation_refused(
            crate::error_reasons::plugins::ARTIFACT_REDIRECT_INCLUDED_INVALID_LOCATION_URL,
            format!(
                "plugin artifact redirect for {label} included an invalid Location URL: {error}"
            ),
        )
    })
}

fn map_artifact_destination_error(
    error: scryer_outbound_http::OutboundDestinationError,
) -> AppError {
    use crate::error_reasons::plugins as reason;
    use scryer_outbound_http::OutboundDestinationError as Error;
    let code = match &error {
        Error::InvalidUrl { .. }
        | Error::UnsupportedScheme { .. }
        | Error::MissingHost { .. }
        | Error::EmbeddedCredentials { .. } => reason::URL_INVALID,
        Error::ForbiddenAddress { .. } | Error::BlockedLinkLocalOrMetadata { .. } => {
            reason::ARTIFACT_DESTINATION_FORBIDDEN
        }
        Error::ResolveFailed { .. } | Error::NoResolvedAddresses { .. } => {
            reason::ARTIFACT_HOST_UNAVAILABLE
        }
        Error::TrustBundle { .. } => reason::ARTIFACT_UNTRUSTED,
        // A reqwest builder failure is an internal transport invariant. Keep its
        // diagnostic without inventing a client-actionable cause.
        Error::ClientBuild { .. } => return AppError::Validation(error.to_string()),
    };
    AppError::validation_refused(code, error.to_string())
}

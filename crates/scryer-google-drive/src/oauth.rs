//! User authorization for a requested Drive scope.

use aws_lc_rs::{digest, rand};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use reqwest::{RequestBuilder, Url};
use serde::{Deserialize, Serialize};

use crate::client::{Attempt, DriveScope, Environment, REQUEST_TIMEOUT, TokenAnswer, renew_at};
use crate::error::{DriveError, Failure, Source, classify};

const ISSUER: &str = "https://accounts.google.com";
const AUTHORIZE_URL: &str = "https://accounts.google.com/o/oauth2/v2/auth";
const LOOPBACK: &str = "http://localhost";
const MAX_CLIENT_BYTES: usize = 64 * 1024;
const MAX_RESPONSE_BYTES: usize = 16 * 1024;

#[derive(Clone, Deserialize, Serialize)]
struct Client {
    client_id: String,
    client_secret: String,
    redirect_uri: String,
}

#[derive(Deserialize)]
struct ClientInput {
    client_id: String,
    client_secret: String,
    #[serde(default)]
    redirect_uris: Vec<String>,
}

#[derive(Deserialize)]
struct ClientFile {
    installed: Option<ClientInput>,
    web: Option<ClientInput>,
    client_id: Option<String>,
    client_secret: Option<String>,
}

impl Client {
    fn from_input(input: &str) -> Result<Self, DriveError> {
        let invalid = DriveError::OAuthClientInvalid;
        if input.len() > MAX_CLIENT_BYTES {
            return Err(invalid);
        }
        let file: ClientFile = serde_json::from_str(input).map_err(|_| invalid)?;
        let (client_id, client_secret, redirect_uri) =
            match (file.installed, file.web, file.client_id, file.client_secret) {
                (Some(client), None, None, None) => {
                    (client.client_id, client.client_secret, LOOPBACK.to_owned())
                }
                (None, Some(client), None, None) => {
                    // Match the registered URI exactly on the wire. Only browser
                    // loopback is supported by the paste-back flow.
                    let redirect = client
                        .redirect_uris
                        .into_iter()
                        .find(|uri| loopback(uri).is_some())
                        .ok_or(invalid)?;
                    (client.client_id, client.client_secret, redirect)
                }
                (None, None, Some(id), Some(secret)) => (id, secret, LOOPBACK.to_owned()),
                _ => return Err(invalid),
            };
        if !valid_field(&client_id, 512) || !valid_field(&client_secret, 512) {
            return Err(invalid);
        }
        Ok(Self {
            client_id,
            client_secret,
            redirect_uri,
        })
    }
}

fn valid_field(value: &str, limit: usize) -> bool {
    !value.trim().is_empty() && value.len() <= limit && !value.chars().any(char::is_control)
}

fn loopback(value: &str) -> Option<Url> {
    let url = Url::parse(value).ok()?;
    (url.scheme() == "http"
        && url.host_str() == Some("localhost")
        && url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none()
        && value.len() <= 2048
        && !value.chars().any(char::is_whitespace))
    .then_some(url)
}

/// The Drive grant explicitly requested by the application.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum OAuthScope {
    #[default]
    Readonly,
    Write,
}

impl OAuthScope {
    fn url(self) -> &'static str {
        match self {
            Self::Readonly => DriveScope::Readonly.url(),
            Self::Write => DriveScope::Full.url(),
        }
    }
}

/// Pending authorization, kept in the application's encrypted envelope.
#[derive(Deserialize, Serialize)]
pub struct Authorization {
    client: Client,
    verifier: String,
    scope: OAuthScope,
}

impl Authorization {
    pub fn begin(
        input: &str,
        state: &str,
        login_hint: Option<&str>,
    ) -> Result<(String, Self), DriveError> {
        Self::for_client(
            Client::from_input(input)?,
            state,
            login_hint,
            OAuthScope::Readonly,
        )
    }

    pub fn resume(
        stored: &str,
        state: &str,
        login_hint: Option<&str>,
    ) -> Result<(String, Self), DriveError> {
        Self::resume_with_scope(stored, state, login_hint, OAuthScope::Readonly)
    }

    pub fn resume_with_scope(
        stored: &str,
        state: &str,
        login_hint: Option<&str>,
        scope: OAuthScope,
    ) -> Result<(String, Self), DriveError> {
        Self::for_client(
            OAuthClient::from_stored(stored)?.client,
            state,
            login_hint,
            scope,
        )
    }

    // RFC 7636 fixes SHA-256 for the PKCE S256 challenge.
    #[allow(clippy::disallowed_methods)]
    fn for_client(
        client: Client,
        state: &str,
        login_hint: Option<&str>,
        scope: OAuthScope,
    ) -> Result<(String, Self), DriveError> {
        let mut random = [0; 32];
        rand::fill(&mut random).map_err(|_| DriveError::Unavailable { attempts: 0 })?;
        let verifier = URL_SAFE_NO_PAD.encode(random);
        let challenge =
            URL_SAFE_NO_PAD.encode(digest::digest(&digest::SHA256, verifier.as_bytes()));
        let mut url = Url::parse_with_params(
            AUTHORIZE_URL,
            [
                ("client_id", client.client_id.as_str()),
                ("redirect_uri", client.redirect_uri.as_str()),
                ("response_type", "code"),
                ("scope", scope.url()),
                ("state", state),
                ("code_challenge", &challenge),
                ("code_challenge_method", "S256"),
                ("access_type", "offline"),
                ("prompt", "consent"),
            ],
        )
        .map_err(|_| DriveError::OAuthClientInvalid)?;
        if let Some(email) = login_hint {
            url.query_pairs_mut().append_pair("login_hint", email);
        }
        Ok((
            url.to_string(),
            Self {
                client,
                verifier,
                scope,
            },
        ))
    }

    pub fn from_sealed_text(text: &str) -> Result<Self, DriveError> {
        serde_json::from_str(text).map_err(|_| DriveError::OAuthStateInvalid)
    }

    pub fn for_sealing(&self) -> Result<String, DriveError> {
        serde_json::to_string(self).map_err(|_| DriveError::OAuthClientInvalid)
    }

    pub(crate) fn code(&self, state: &str, response: &str) -> Result<String, DriveError> {
        let invalid = DriveError::OAuthStateInvalid;
        if response.len() > MAX_RESPONSE_BYTES {
            return Err(invalid);
        }
        let response = response.trim();
        let code = if response.contains("://") {
            let url = Url::parse(response).map_err(|_| invalid)?;
            let parameters = url.query_pairs().collect::<Vec<_>>();
            let get_one = |name: &str| {
                let mut found = parameters
                    .iter()
                    .filter(|(key, _)| key == name)
                    .map(|(_, value)| value.as_ref());
                let first = found.next();
                if found.next().is_some() {
                    Err(invalid)
                } else {
                    Ok(first)
                }
            };
            let mut base = url.clone();
            base.set_query(None);
            if Some(base) != loopback(&self.client.redirect_uri)
                || get_one("state")? != Some(state)
                || get_one("iss")?.is_some_and(|issuer| issuer != ISSUER)
            {
                return Err(invalid);
            }
            if get_one("error")?.is_some() {
                return Err(DriveError::OAuthExchangeFailed);
            }
            if let Some(scope) = get_one("scope")? {
                check_scope(Some(scope), self.scope, true)?;
            }
            get_one("code")?.ok_or(invalid)?.to_owned()
        } else {
            // The caller has already proved ownership of the single-use flow.
            // Google's verifier binds a bare code to the same authorization.
            response.to_owned()
        };
        if code.is_empty()
            || !code
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"-_.~/".contains(&byte))
        {
            return Err(invalid);
        }
        Ok(code)
    }

    pub async fn connect(
        self,
        response: &str,
        state: &str,
    ) -> Result<ConnectedAccount, DriveError> {
        self.connect_with(response, state, &Environment::official())
            .await
    }

    #[cfg(feature = "test-endpoints")]
    pub async fn connect_with_endpoints(
        self,
        response: &str,
        state: &str,
        token_url: String,
        api_base_url: String,
    ) -> Result<ConnectedAccount, DriveError> {
        self.connect_with(
            response,
            state,
            &Environment {
                token_url,
                api_base_url,
                ..Environment::official()
            },
        )
        .await
    }

    pub(crate) async fn connect_with(
        self,
        response: &str,
        state: &str,
        environment: &Environment,
    ) -> Result<ConnectedAccount, DriveError> {
        let answer = self.exchange(environment, state, response).await?;
        let refresh_token = answer
            .refresh_token
            .filter(|token| valid_field(token, MAX_RESPONSE_BYTES))
            .ok_or(DriveError::OAuthExchangeFailed)?;
        let request = environment
            .http
            .get(format!(
                "{}/about?fields=user(emailAddress,permissionId)",
                environment.api_base_url
            ))
            .bearer_auth(answer.token.access_token);
        let About { user } = environment
            .exchange::<About>(request, REQUEST_TIMEOUT, Source::Api)
            .await
            .map_err(|failed| oauth_failure(failed, Source::Api))?;
        if !valid_field(&user.email_address, 320) || !valid_field(&user.permission_id, 128) {
            return Err(DriveError::ResponseInvalid);
        }
        let credential = OAuthClient {
            client: self.client,
            refresh_token,
            scope: self.scope,
        };
        let stored = serde_json::to_string(&credential).map_err(|_| DriveError::ResponseInvalid)?;
        Ok(ConnectedAccount {
            email: user.email_address,
            identity: user.permission_id,
            stored,
        })
    }

    pub(crate) async fn exchange(
        &self,
        environment: &Environment,
        state: &str,
        response: &str,
    ) -> Result<OAuthAnswer, DriveError> {
        let code = self.code(state, response)?;
        let request = self.client.token_request(
            environment,
            [
                ("grant_type", "authorization_code"),
                ("code", code.as_str()),
                ("code_verifier", self.verifier.as_str()),
                ("redirect_uri", self.client.redirect_uri.as_str()),
            ],
        );
        let answer = environment
            .exchange::<OAuthAnswer>(request, REQUEST_TIMEOUT, Source::OAuthToken)
            .await
            .map_err(|failed| match oauth_failure(failed, Source::OAuthToken) {
                DriveError::AuthFailed | DriveError::OAuthRevoked => {
                    DriveError::OAuthExchangeFailed
                }
                other => other,
            })?;
        answer.validate(self.scope, true)?;
        Ok(answer)
    }
}

impl Client {
    fn token_request<'a>(
        &'a self,
        environment: &Environment,
        parameters: impl IntoIterator<Item = (&'a str, &'a str)>,
    ) -> RequestBuilder {
        // Use URL's form encoder, with the encoded fields only in the body.
        let mut form = Url::parse(AUTHORIZE_URL).expect("fixed Google URL");
        form.query_pairs_mut()
            .append_pair("client_id", &self.client_id)
            .append_pair("client_secret", &self.client_secret)
            .extend_pairs(parameters);
        environment
            .http
            .post(&environment.token_url)
            .header(
                reqwest::header::CONTENT_TYPE,
                "application/x-www-form-urlencoded",
            )
            .body(form.query().unwrap_or_default().to_owned())
    }
}

/// Only identity and the credential for sealing leave the provider adapter.
pub struct ConnectedAccount {
    email: String,
    identity: String,
    stored: String,
}

impl ConnectedAccount {
    pub fn into_parts(self) -> (String, String, String) {
        (self.email, self.identity, self.stored)
    }
}

#[derive(Deserialize)]
struct About {
    user: GoogleUser,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GoogleUser {
    email_address: String,
    permission_id: String,
}

/// The stored credential has no access token and implements neither Debug nor Display.
#[derive(Clone, Deserialize, Serialize)]
pub struct OAuthClient {
    client: Client,
    refresh_token: String,
    #[serde(default)]
    scope: OAuthScope,
}

impl OAuthClient {
    pub fn from_stored(text: &str) -> Result<Self, DriveError> {
        serde_json::from_str(text).map_err(|_| DriveError::OAuthClientInvalid)
    }

    pub(crate) fn scope(&self) -> OAuthScope {
        self.scope
    }

    pub(crate) fn refresh_request(&self, environment: &Environment) -> RequestBuilder {
        self.client.token_request(
            environment,
            [
                ("grant_type", "refresh_token"),
                ("refresh_token", self.refresh_token.as_str()),
            ],
        )
    }
}

#[derive(Deserialize)]
pub(crate) struct OAuthAnswer {
    #[serde(flatten)]
    pub(crate) token: TokenAnswer,
    scope: Option<String>,
    refresh_token: Option<String>,
    token_type: String,
}

impl OAuthAnswer {
    pub(crate) fn validate(
        &self,
        scope: OAuthScope,
        require_scope: bool,
    ) -> Result<(), DriveError> {
        check_scope(self.scope.as_deref(), scope, require_scope)?;
        if !self.token_type.eq_ignore_ascii_case("Bearer")
            || !valid_field(&self.token.access_token, MAX_RESPONSE_BYTES)
            || renew_at(std::time::Instant::now(), self.token.expires_in).is_none()
        {
            return Err(DriveError::ResponseInvalid);
        }
        Ok(())
    }
}

fn check_scope(
    scope: Option<&str>,
    expected: OAuthScope,
    required: bool,
) -> Result<(), DriveError> {
    match scope {
        Some(scope) if scope.split_ascii_whitespace().eq([expected.url()]) => Ok(()),
        None if !required => Ok(()),
        _ => Err(DriveError::OAuthScopeMismatch),
    }
}

fn oauth_failure(failed: Attempt, source: Source) -> DriveError {
    match failed {
        Attempt::Network => DriveError::Unavailable { attempts: 1 },
        Attempt::Answered { status, reason, .. } => {
            match classify(source, status, reason.as_deref()) {
                Failure::Quota => DriveError::RateLimited { attempts: 1 },
                Failure::Transient => DriveError::Unavailable { attempts: 1 },
                Failure::TokenRefused => DriveError::AuthFailed,
                Failure::Final(error) => error,
            }
        }
        Attempt::BadBody | Attempt::Retired | Attempt::RetiredInFlight => {
            DriveError::ResponseInvalid
        }
    }
}

//! OAuth 2.0 public-client flows: code + S256 PKCE, device authorization and
//! refresh. Sensitive values deliberately have no Debug implementation.
//! Only a caller-selected credential store may persist [Tokens].

use crate::{
    Error, Options, sensitive_url,
    transport::{build_client, read_capped},
    web_url,
};
use oauth2::{
    AuthType, AuthUrl, AuthorizationCode, ClientId, CsrfToken, DeviceAuthorizationUrl,
    EndpointNotSet, EndpointSet, HttpRequest, HttpResponse, PkceCodeChallenge, PkceCodeVerifier,
    RedirectUrl, RefreshToken, Scope, StandardDeviceAuthorizationResponse, TokenResponse, TokenUrl,
    basic::{BasicClient, BasicTokenResponse, BasicTokenType},
};
use serde::{Deserialize, Serialize};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use url::Url;

type Provider =
    BasicClient<EndpointNotSet, EndpointNotSet, EndpointNotSet, EndpointNotSet, EndpointSet>;
type ExchangeFuture = std::pin::Pin<Box<dyn Future<Output = Result<HttpResponse, Error>> + Send>>;

/// Credentials for an explicitly configured token endpoint.
#[derive(Clone, Serialize, Deserialize)]
pub struct Tokens {
    /// Bearer token.
    pub access_token: String,
    /// Optional rotation credential.
    pub refresh_token: Option<String>,
    /// Absolute UTC expiration time in seconds, if known.
    pub expires_at: Option<u64>,
}

/// Temporary, single-use PKCE state.
pub struct CodeFlow {
    /// URL to open in the user's browser, not a logging value.
    pub url: String,
    redirect: Url,
    verifier: PkceCodeVerifier,
    csrf: CsrfToken,
    owner: (String, String),
}

/// Temporary session; show only the verification URI and user code.
pub struct DeviceFlow {
    /// Device verification page.
    pub verification_uri: String,
    /// Short code to enter in a trusted browser.
    pub user_code: String,
    payload: StandardDeviceAuthorizationResponse,
    owner: (String, String),
    issued: tokio::time::Instant,
}

/// Configured public client (no client secret embedded in application data).
pub struct Client {
    provider: Provider,
    owner: (String, String),
    transport: Options,
}

fn secure_url(value: &str) -> Result<Url, Error> {
    let parsed = web_url(value)?;
    if parsed.fragment().is_some()
        || (parsed.scheme() != "https"
            && !matches!(parsed.host_str(), Some("localhost" | "127.0.0.1" | "[::1]")))
    {
        return Err(Error::InvalidUrl);
    }
    Ok(parsed)
}

fn endpoint(value: &str) -> Result<Url, Error> {
    if sensitive_url(value) {
        return Err(Error::InvalidUrl);
    }
    secure_url(value)
}

fn unpack(response: BasicTokenResponse) -> Result<Tokens, Error> {
    if response.token_type() != &BasicTokenType::Bearer
        || response.access_token().secret().is_empty()
    {
        return Err(Error::OAuth);
    }
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    Ok(Tokens {
        access_token: response.access_token().secret().clone(),
        refresh_token: response.refresh_token().map(|value| value.secret().clone()),
        expires_at: response
            .expires_in()
            .map(|delta| now.saturating_add(delta.as_secs())),
    })
}

impl Client {
    /// Use HTTPS except for explicitly configured loopback test endpoints.
    ///
    /// # Errors
    /// Returns an error for an empty client ID or invalid endpoint.
    pub fn new(client_id: &str, token_url: &str) -> Result<Self, Error> {
        Self::with_transport(client_id, token_url, &Options::default())
    }

    /// Use the nominated proxy, CA roots, deadline, and user agent for token
    /// and device requests. Feed authorization headers, validators and redirect
    /// settings are never copied. Plain HTTP loopback is always direct.
    ///
    /// # Errors
    /// Rejects unsafe endpoints, missing client IDs and zero deadlines.
    pub fn with_transport(
        client_id: &str,
        token_url: &str,
        options: &Options,
    ) -> Result<Self, Error> {
        if options.connect_timeout.is_zero() || options.timeout.is_zero() {
            return Err(Error::InvalidOptions);
        }
        if client_id.trim().is_empty() {
            return Err(Error::OAuth);
        }
        let token = TokenUrl::new(endpoint(token_url)?.into()).map_err(|_| Error::InvalidUrl)?;
        let provider = BasicClient::new(ClientId::new(client_id.to_owned()))
            .set_token_uri(token)
            .set_auth_type(AuthType::RequestBody);
        Ok(Self {
            provider,
            owner: (client_id.to_owned(), token_url.to_owned()),
            transport: Options {
                proxy: options.proxy.clone(),
                ca_file: options.ca_file.clone(),
                connect_timeout: options.connect_timeout.min(Duration::from_secs(10)),
                timeout: options.timeout.min(Duration::from_secs(30)),
                user_agent: options.user_agent.clone(),
                ..Options::default()
            },
        })
    }

    fn exchange(&self) -> impl Fn(HttpRequest) -> ExchangeFuture + use<> {
        let transport = self.transport.clone();
        move |request| Box::pin(Self::post(transport.clone(), request))
    }

    async fn post(transport: Options, req: HttpRequest) -> Result<HttpResponse, Error> {
        // An authorization server redirect must never receive a copied grant.
        let direct = req.uri().scheme_str() == Some("http");
        let name = req.uri().host();
        let mut builder = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .referer(false)
            .timeout(transport.timeout)
            .connect_timeout(transport.connect_timeout);
        if direct && name == Some("localhost") {
            // Explicit test endpoint only; never send a grant over a network
            // even if the host's localhost resolver is misconfigured.
            let port = req.uri().port_u16().unwrap_or(80);
            builder = builder.resolve("localhost", ([127, 0, 0, 1], port).into());
        }
        if let Some(value) = &transport.user_agent {
            builder = builder.user_agent(value);
        }
        let client = build_client(builder, &transport, direct).await?;
        let response = client
            .execute(req.try_into().map_err(|_| Error::OAuth)?)
            .await
            .map_err(|_| Error::OAuth)?;
        let mut builder = oauth2::http::Response::builder().status(response.status());
        for (key, value) in response.headers() {
            builder = builder.header(key, value);
        }
        let body = read_capped(response, 256 * 1024).await?;
        builder.body(body).map_err(|_| Error::OAuth)
    }

    /// Generate a fresh state and S256 PKCE challenge.
    ///
    /// # Errors
    /// Rejects unsafe authorization or redirect endpoints.
    pub fn begin_code(
        &self,
        authorization_url: &str,
        redirect_uri: &str,
        scopes: &[String],
    ) -> Result<CodeFlow, Error> {
        let auth =
            AuthUrl::new(endpoint(authorization_url)?.into()).map_err(|_| Error::InvalidUrl)?;
        let redirect = secure_url(redirect_uri)?;
        if redirect.query().is_some() {
            return Err(Error::InvalidUrl);
        }
        let location = RedirectUrl::new(redirect.to_string()).map_err(|_| Error::InvalidUrl)?;
        let provider = self
            .provider
            .clone()
            .set_auth_uri(auth)
            .set_redirect_uri(location);
        let (challenge, verifier) = PkceCodeChallenge::new_random_sha256();
        let (url, csrf) = provider
            .authorize_url(CsrfToken::new_random)
            .add_scopes(scopes.iter().cloned().map(Scope::new))
            .set_pkce_challenge(challenge)
            .url();
        Ok(CodeFlow {
            url: url.into(),
            redirect,
            verifier,
            csrf,
            owner: self.owner.clone(),
        })
    }

    /// Validate the complete callback before exchanging the one-time code.
    ///
    /// # Errors
    /// Rejects endpoint/state mismatches, duplicate parameters and failed exchanges.
    pub async fn finish_code(&self, flow: CodeFlow, callback_url: &str) -> Result<Tokens, Error> {
        let mut callback = secure_url(callback_url)?;
        let mut code = None;
        let mut state = None;
        for (key, value) in callback.query_pairs() {
            match key.as_ref() {
                "code" if code.is_none() && !value.is_empty() => code = Some(value.into_owned()),
                "state" if state.is_none() => state = Some(value.into_owned()),
                "error" | "code" | "state" => return Err(Error::OAuth),
                _ => {}
            }
        }
        callback.set_query(None);
        if self.owner != flow.owner
            || callback != flow.redirect
            || state.as_ref() != Some(flow.csrf.secret())
        {
            return Err(Error::OAuth);
        }
        let provider = self
            .provider
            .clone()
            .set_redirect_uri(RedirectUrl::new(callback.into()).map_err(|_| Error::InvalidUrl)?);
        let token = provider
            .exchange_code(AuthorizationCode::new(code.ok_or(Error::OAuth)?))
            .set_pkce_verifier(flow.verifier)
            .request_async(&self.exchange())
            .await
            .map_err(|_| Error::OAuth)?;
        unpack(token)
    }

    /// Request a device grant without starting the poll loop.
    ///
    /// # Errors
    /// Rejects unsafe endpoints, invalid responses or transport failures.
    pub async fn begin_device(
        &self,
        device_url: &str,
        scopes: &[String],
    ) -> Result<DeviceFlow, Error> {
        let url = DeviceAuthorizationUrl::new(endpoint(device_url)?.into())
            .map_err(|_| Error::InvalidUrl)?;
        let provider = self.provider.clone().set_device_authorization_url(url);
        let payload: StandardDeviceAuthorizationResponse = provider
            .exchange_device_code()
            .add_scopes(scopes.iter().cloned().map(Scope::new))
            .request_async(&self.exchange())
            .await
            .map_err(|_| Error::OAuth)?;
        let verification_uri = secure_url(payload.verification_uri().url().as_str())?.into();
        let user_code = payload.user_code().secret().clone();
        if user_code.is_empty()
            || user_code.chars().any(char::is_control)
            || payload.interval().is_zero()
        {
            return Err(Error::OAuth);
        }
        Ok(DeviceFlow {
            verification_uri,
            user_code,
            payload,
            owner: self.owner.clone(),
            issued: tokio::time::Instant::now(),
        })
    }

    /// Wait for the configured device grant. Dropping the future cancels polling.
    ///
    /// # Errors
    /// Returns an error when denied, expired or otherwise unsuccessful.
    pub async fn finish_device(&self, flow: DeviceFlow) -> Result<Tokens, Error> {
        self.finish_device_with_policy(flow, || true).await
    }

    /// Exchange a device grant while checking caller policy before every
    /// token request, including retries after authorization_pending.
    ///
    /// # Errors
    /// Returns the normal device-flow errors or a generic OAuth error if the
    /// caller disallows another network request.
    pub async fn finish_device_with_policy(
        &self,
        flow: DeviceFlow,
        allowed: impl Fn() -> bool,
    ) -> Result<Tokens, Error> {
        if self.owner != flow.owner {
            return Err(Error::OAuth);
        }
        let remaining = flow
            .payload
            .expires_in()
            .saturating_sub(flow.issued.elapsed())
            .min(Duration::from_secs(3600));
        let send = self.exchange();
        let exchange = |request| -> ExchangeFuture {
            if allowed() {
                send(request)
            } else {
                Box::pin(async { Err(Error::OAuth) })
            }
        };
        let poll = tokio::time::timeout(remaining, async {
            tokio::time::sleep(flow.payload.interval().min(remaining)).await;
            self.provider
                .exchange_device_access_token(&flow.payload)
                .request_async(&exchange, tokio::time::sleep, Some(remaining))
                .await
        });
        let stopped = async {
            while allowed() {
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
        };
        // Some OAuth client implementations also retry transport errors.
        // Cancel the entire waiter once forbidden instead of waiting out the
        // provider's remaining grant lifetime; the per-request check already
        // prevents a new request during the short observation interval.
        let token = tokio::select! {
            biased;
            () = stopped => return Err(Error::OAuth),
            reply = poll => reply,
        };
        let token = token.map_err(|_| Error::OAuth)?.map_err(|_| Error::OAuth)?;
        unpack(token)
    }

    /// Refresh an access token, preserving the old refresh token only if the
    /// server did not supply a replacement.
    ///
    /// # Errors
    /// Returns an error on missing credentials or failed token refresh.
    pub async fn refresh(&self, tokens: &Tokens) -> Result<Tokens, Error> {
        let old = RefreshToken::new(tokens.refresh_token.clone().ok_or(Error::OAuth)?);
        let response = self
            .provider
            .exchange_refresh_token(&old)
            .request_async(&self.exchange())
            .await
            .map_err(|_| Error::OAuth)?;
        let mut result = unpack(response)?;
        if result.refresh_token.is_none() {
            result.refresh_token.clone_from(&tokens.refresh_token);
        }
        Ok(result)
    }
}

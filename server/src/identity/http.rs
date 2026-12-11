//! Outbound HTTP to identity providers (findings S-15, S-16).
//!
//! One client per instance, built on first use, so an instance without
//! providers never builds it and never connects anywhere. Rules:
//!
//! - **Fails closed.** If the client cannot be built (for example a bad
//!   `OIDC_EXTRA_CA_FILE`), the request fails; there is no fallback client.
//!   A failed build is not cached: the next request tries again.
//! - **Every URL is checked before each request**, including the ones taken
//!   from a provider's discovery document (token, keys, userinfo): scheme
//!   (`https`, or `http` only with `OIDC_ALLOW_INSECURE_HTTP`), no embedded
//!   credentials, and no refused IP literal. Host names are checked again
//!   after resolution, at connect time, by the same resolver filter webhooks
//!   use, under the identity policy (`OIDC_ALLOW_PRIVATE_ISSUERS`).
//!   Link-local and cloud-metadata addresses are always refused.
//! - **No redirects** are followed, and the ambient `HTTP(S)_PROXY` variables
//!   are ignored. Only `OIDC_HTTPS_PROXY` routes identity traffic through a
//!   proxy (which then resolves names itself and must enforce its own rules).
//! - **Bounded:** 3 s to connect, 5 s per request, response bodies capped per
//!   call (a larger body is an error, not a truncation), at most
//!   [`MAX_CONCURRENT`] requests in flight per instance (a caller waits at
//!   most [`PERMIT_WAIT`] for a slot), two idle connections per host.

use std::sync::Arc;
use std::time::Duration;

use tokio::sync::{OnceCell, Semaphore};

use super::config::IdentityConfig;
use super::secrets::SecretString;
use crate::webhook_fire::{self, EgressPolicy};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
/// Identity requests in flight per instance (token exchanges, discovery,
/// keys, userinfo together).
pub(crate) const MAX_CONCURRENT: usize = 32;
/// How long a request waits for a slot before failing as busy.
pub(crate) const PERMIT_WAIT: Duration = Duration::from_secs(5);

/// Why an identity request failed. [`HttpError::code`] is a stable reason
/// safe for audit events, logs and the connection test; no response body or
/// URL is ever part of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub(crate) enum HttpError {
    /// The client could not be built (TLS roots, CA file, proxy).
    ClientUnavailable,
    /// The URL is not `https` (and insecure HTTP is not allowed), carries
    /// credentials, or has no host.
    InvalidUrl,
    /// The destination is refused by policy (literal, or after resolution).
    Refused,
    Dns,
    Tls,
    Connect,
    Timeout,
    /// The response was larger than the cap.
    TooLarge,
    /// A redirect (never followed).
    Redirect,
    /// Every request slot stayed busy for [`PERMIT_WAIT`].
    Busy,
}

impl HttpError {
    pub(crate) fn code(self) -> &'static str {
        match self {
            HttpError::ClientUnavailable => "client_unavailable",
            HttpError::InvalidUrl => "invalid_url",
            HttpError::Refused => "destination_refused",
            HttpError::Dns => "dns_failure",
            HttpError::Tls => "tls_failure",
            HttpError::Connect => "connect_failure",
            HttpError::Timeout => "timeout",
            HttpError::TooLarge => "response_too_large",
            HttpError::Redirect => "redirect_refused",
            HttpError::Busy => "busy",
        }
    }
}

/// Which destinations a request may reach (M1b L-7).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Reach {
    /// The operator's policy (`OIDC_ALLOW_PRIVATE_ISSUERS`): private
    /// networks allowed by default. For a private issuer's own endpoints.
    Configured,
    /// Public addresses only. For SaaS presets, and for the endpoints a
    /// public issuer's discovery document names: a public provider cannot
    /// point Checkgate at the private network unless the operator lists the
    /// issuer in `OIDC_PRIVATE_ENDPOINT_ISSUERS`.
    PublicOnly,
}

/// A response: status, a capped body, and `Cache-Control: max-age` if any.
pub(crate) struct Fetched {
    pub status: u16,
    pub body: Vec<u8>,
    pub max_age: Option<u64>,
}

struct Resolver {
    policy: EgressPolicy,
}

impl reqwest::dns::Resolve for Resolver {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        Box::pin(webhook_fire::resolve_allowed_under(
            name.as_str().to_owned(),
            self.policy,
        ))
    }
}

pub(crate) struct IdpHttp {
    cfg: Arc<IdentityConfig>,
    client: OnceCell<reqwest::Client>,
    /// Built only once a request needs [`Reach::PublicOnly`] while the
    /// configured policy allows private networks.
    public_client: OnceCell<reqwest::Client>,
    permits: Semaphore,
}

/// How long the issuer's address class may take to resolve.
const CLASSIFY_TIMEOUT: Duration = Duration::from_secs(3);

impl IdpHttp {
    pub(crate) fn new(cfg: Arc<IdentityConfig>) -> Self {
        Self {
            cfg,
            client: OnceCell::new(),
            public_client: OnceCell::new(),
            permits: Semaphore::new(MAX_CONCURRENT),
        }
    }

    fn policy(&self, reach: Reach) -> EgressPolicy {
        EgressPolicy {
            allow_private: self.cfg.allow_private && reach == Reach::Configured,
        }
    }

    /// Whether the client has been built (no provider used yet: false).
    #[cfg(test)]
    pub(crate) fn is_built(&self) -> bool {
        self.client.initialized() || self.public_client.initialized()
    }

    /// Where the endpoints in `issuer`'s discovery document may be.
    ///
    /// [`Reach::Configured`] when the operator lists the issuer in
    /// `OIDC_PRIVATE_ENDPOINT_ISSUERS`, or (not for SaaS presets) when the
    /// issuer is private: every address it resolves to is loopback or
    /// private. A public issuer, a name that does not resolve here (for
    /// example behind `OIDC_HTTPS_PROXY`), a mixed answer and every SaaS
    /// preset otherwise get [`Reach::PublicOnly`] (fail closed).
    pub(crate) async fn endpoint_reach(&self, issuer: &str, public_only_preset: bool) -> Reach {
        if !self.cfg.allow_private {
            return Reach::PublicOnly;
        }
        // The operator's explicit exception wins, for SaaS presets too (a
        // reviewed internal mirror, or a test provider).
        if self.issuer_excepted(issuer) {
            return Reach::Configured;
        }
        if public_only_preset {
            return Reach::PublicOnly;
        }
        let Ok(url) = reqwest::Url::parse(issuer) else {
            return Reach::PublicOnly;
        };
        let Some(host) = url.host_str() else {
            return Reach::PublicOnly;
        };
        let host = host
            .trim_start_matches('[')
            .trim_end_matches(']')
            .to_string();
        if let Ok(ip) = host.parse::<std::net::IpAddr>() {
            return if webhook_fire::private_ip(ip) {
                Reach::Configured
            } else {
                Reach::PublicOnly
            };
        }
        let port = url.port_or_known_default().unwrap_or(443);
        match tokio::time::timeout(
            CLASSIFY_TIMEOUT,
            tokio::net::lookup_host((host.as_str(), port)),
        )
        .await
        {
            Ok(Ok(addrs)) => {
                let ips: Vec<std::net::IpAddr> = addrs.map(|a| a.ip()).take(32).collect();
                if !ips.is_empty() && ips.iter().all(|ip| webhook_fire::private_ip(*ip)) {
                    Reach::Configured
                } else {
                    Reach::PublicOnly
                }
            }
            _ => Reach::PublicOnly,
        }
    }

    /// Whether the operator listed `issuer` in `OIDC_PRIVATE_ENDPOINT_ISSUERS`.
    pub(crate) fn issuer_excepted(&self, issuer: &str) -> bool {
        self.cfg
            .private_endpoint_issuers
            .iter()
            .any(|i| i == issuer)
    }

    fn build(&self, reach: Reach) -> Result<reqwest::Client, reqwest::Error> {
        let mut builder = reqwest::Client::builder()
            .connect_timeout(CONNECT_TIMEOUT)
            .timeout(REQUEST_TIMEOUT)
            .redirect(reqwest::redirect::Policy::none())
            .user_agent(concat!("Checkgate-OIDC/", env!("CARGO_PKG_VERSION")))
            .dns_resolver(Arc::new(Resolver {
                policy: self.policy(reach),
            }))
            .pool_max_idle_per_host(2)
            .pool_idle_timeout(Duration::from_secs(90))
            .https_only(!self.cfg.allow_insecure_http);
        if let Some(pem) = &self.cfg.extra_ca_pem {
            for cert in reqwest::Certificate::from_pem_bundle(pem)? {
                builder = builder.add_root_certificate(cert);
            }
        }
        builder = match &self.cfg.https_proxy {
            Some(proxy) => builder.proxy(reqwest::Proxy::all(proxy.as_str())?),
            None => builder.no_proxy(),
        };
        builder.build()
    }

    async fn client(&self, reach: Reach) -> Result<&reqwest::Client, HttpError> {
        // With private networks refused anyway, one client serves both.
        // Behind OIDC_HTTPS_PROXY the proxy resolves the target names, so the
        // resolver only ever sees the proxy's own host, which the operator
        // chose: it is resolved under the operator's policy (review F11).
        // IP literals are still checked under `reach` by `check_url`.
        let cell = if reach == Reach::PublicOnly
            && self.cfg.allow_private
            && self.cfg.https_proxy.is_none()
        {
            &self.public_client
        } else {
            &self.client
        };
        let reach = if self.cfg.https_proxy.is_some() {
            Reach::Configured
        } else {
            reach
        };
        cell.get_or_try_init(|| async { self.build(reach) })
            .await
            .map_err(|e| {
                tracing::error!(error = %e, "Cannot build the identity provider HTTP client");
                HttpError::ClientUnavailable
            })
    }

    /// The checks every outbound URL passes before a request.
    pub(crate) fn check_url(&self, url: &reqwest::Url, reach: Reach) -> Result<(), HttpError> {
        let scheme_ok = match url.scheme() {
            "https" => true,
            "http" => self.cfg.allow_insecure_http,
            _ => false,
        };
        if !scheme_ok
            || url.host_str().is_none()
            || !url.username().is_empty()
            || url.password().is_some()
        {
            return Err(HttpError::InvalidUrl);
        }
        if webhook_fire::refused_destination_under(url.as_str(), self.policy(reach)) {
            return Err(HttpError::Refused);
        }
        Ok(())
    }

    /// `GET url`, accepting JSON.
    pub(crate) async fn get(
        &self,
        url: &reqwest::Url,
        bearer: Option<&str>,
        max_body: usize,
        reach: Reach,
    ) -> Result<Fetched, HttpError> {
        self.check_url(url, reach)?;
        let client = self.client(reach).await?;
        let mut req = client
            .get(url.clone())
            .header(reqwest::header::ACCEPT, "application/json");
        if let Some(token) = bearer {
            req = req.bearer_auth(token);
        }
        self.send(req, max_body).await
    }

    /// `POST url` with a form body; client authentication by HTTP Basic
    /// (RFC 6749 §2.3.1: both parts form-encoded first) when `basic` is set.
    pub(crate) async fn post_form(
        &self,
        url: &reqwest::Url,
        form: &[(&str, &str)],
        basic: Option<(&str, &SecretString)>,
        max_body: usize,
        reach: Reach,
    ) -> Result<Fetched, HttpError> {
        self.check_url(url, reach)?;
        let client = self.client(reach).await?;
        let mut req = client
            .post(url.clone())
            .header(reqwest::header::ACCEPT, "application/json")
            .form(form);
        if let Some((id, secret)) = basic {
            let user: String = form_urlencoded::byte_serialize(id.as_bytes()).collect();
            let pass = SecretString::new(
                form_urlencoded::byte_serialize(secret.expose().as_bytes()).collect(),
            );
            req = req.basic_auth(user, Some(pass.expose()));
        }
        self.send(req, max_body).await
    }

    async fn send(
        &self,
        req: reqwest::RequestBuilder,
        max_body: usize,
    ) -> Result<Fetched, HttpError> {
        let _permit = tokio::time::timeout(PERMIT_WAIT, self.permits.acquire())
            .await
            .map_err(|_| HttpError::Busy)?
            .map_err(|_| HttpError::Busy)?;
        let resp = req.send().await.map_err(classify)?;
        let status = resp.status().as_u16();
        if resp.status().is_redirection() {
            return Err(HttpError::Redirect);
        }
        let max_age = resp
            .headers()
            .get(reqwest::header::CACHE_CONTROL)
            .and_then(|v| v.to_str().ok())
            .and_then(parse_max_age);
        let body = read_capped(resp, max_body).await?;
        Ok(Fetched {
            status,
            body,
            max_age,
        })
    }
}

/// Reads the whole body if it is at most `max` bytes; a longer body (by
/// `Content-Length`, or as it streams) fails without reading the rest.
async fn read_capped(mut resp: reqwest::Response, max: usize) -> Result<Vec<u8>, HttpError> {
    if resp
        .content_length()
        .is_some_and(|len| usize::try_from(len).map_or(true, |len| len > max))
    {
        return Err(HttpError::TooLarge);
    }
    let mut body = Vec::new();
    loop {
        match resp.chunk().await {
            Ok(Some(chunk)) => {
                if body.len().saturating_add(chunk.len()) > max {
                    return Err(HttpError::TooLarge);
                }
                body.extend_from_slice(&chunk);
            }
            Ok(None) => return Ok(body),
            Err(e) => return Err(classify(e)),
        }
    }
}

/// Best-effort category of a transport error, from its source chain.
fn classify(e: reqwest::Error) -> HttpError {
    if e.is_timeout() {
        return HttpError::Timeout;
    }
    if e.is_redirect() {
        return HttpError::Redirect;
    }
    let mut text = String::new();
    let mut source: Option<&dyn std::error::Error> = Some(&e);
    while let Some(err) = source {
        text.push_str(&err.to_string().to_ascii_lowercase());
        text.push('|');
        source = err.source();
    }
    if text.contains(webhook_fire::DESTINATION_REFUSED)
        || text.contains(webhook_fire::DESTINATION_REFUSED_PRIVATE)
    {
        HttpError::Refused
    } else if text.contains("dns error") || text.contains("failed to lookup") {
        HttpError::Dns
    } else if text.contains("certificate") || text.contains("tls") || text.contains("handshake") {
        HttpError::Tls
    } else if text.contains("url scheme is not allowed") {
        HttpError::InvalidUrl
    } else {
        HttpError::Connect
    }
}

/// `max-age` of a `Cache-Control` header, if present and numeric.
pub(crate) fn parse_max_age(value: &str) -> Option<u64> {
    value.split(',').find_map(|part| {
        let (k, v) = part.trim().split_once('=')?;
        k.trim()
            .eq_ignore_ascii_case("max-age")
            .then(|| v.trim().trim_matches('"').parse().ok())
            .flatten()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn http(allow_private: bool, allow_http: bool) -> IdpHttp {
        IdpHttp::new(Arc::new(IdentityConfig::for_tests(
            allow_private,
            allow_http,
        )))
    }

    fn url(s: &str) -> reqwest::Url {
        reqwest::Url::parse(s).unwrap()
    }

    #[test]
    fn urls_are_checked_before_any_request() {
        let h = http(true, false);
        assert!(
            h.check_url(&url("https://idm.example.com/x"), Reach::Configured)
                .is_ok()
        );
        assert!(
            h.check_url(&url("https://10.0.0.5/x"), Reach::Configured)
                .is_ok()
        );
        for (bad, why) in [
            ("http://idm.example.com/", HttpError::InvalidUrl),
            ("ftp://idm.example.com/", HttpError::InvalidUrl),
            ("https://u:p@idm.example.com/", HttpError::InvalidUrl),
            ("https://169.254.169.254/latest", HttpError::Refused),
            ("https://[::ffff:169.254.169.254]/", HttpError::Refused),
            ("https://[64:ff9b::a9fe:a9fe]/", HttpError::Refused),
            ("https://0.0.0.0/", HttpError::Refused),
        ] {
            assert_eq!(
                h.check_url(&url(bad), Reach::Configured).unwrap_err(),
                why,
                "{bad}"
            );
        }
        let strict = http(false, false);
        for bad in [
            "https://10.0.0.5/",
            "https://localhost/",
            "https://127.0.0.1/",
        ] {
            assert_eq!(
                strict.check_url(&url(bad), Reach::Configured).unwrap_err(),
                HttpError::Refused
            );
        }
        assert!(
            http(true, true)
                .check_url(&url("http://127.0.0.1:8080/"), Reach::Configured)
                .is_ok()
        );
    }

    #[tokio::test]
    async fn public_issuers_keep_their_endpoints_public() {
        let h = http(true, false);
        // Under Reach::PublicOnly a private literal is refused even though the
        // operator allows private issuers.
        assert_eq!(
            h.check_url(&url("https://10.0.0.5/keys"), Reach::PublicOnly)
                .unwrap_err(),
            HttpError::Refused
        );
        assert!(
            h.check_url(&url("https://10.0.0.5/keys"), Reach::Configured)
                .is_ok()
        );
        assert!(
            h.check_url(&url("https://idm.example.com/keys"), Reach::PublicOnly)
                .is_ok()
        );
        // Classification of the issuer.
        assert_eq!(
            h.endpoint_reach("https://10.1.2.3/realms/a", false).await,
            Reach::Configured
        );
        assert_eq!(
            h.endpoint_reach("https://127.0.0.1:8443/x", false).await,
            Reach::Configured
        );
        assert_eq!(
            h.endpoint_reach("https://localhost:8443/x", false).await,
            Reach::Configured
        );
        assert_eq!(
            h.endpoint_reach("https://8.8.8.8/x", false).await,
            Reach::PublicOnly
        );
        assert_eq!(
            h.endpoint_reach("https://10.1.2.3/realms/a", true).await,
            Reach::PublicOnly
        );
        assert_eq!(
            h.endpoint_reach("https://does-not-resolve.invalid/x", false)
                .await,
            Reach::PublicOnly
        );
        // The operator's exception.
        let mut cfg = IdentityConfig::for_tests(true, false);
        cfg.private_endpoint_issuers = vec!["https://8.8.8.8/x".into()];
        let ex = IdpHttp::new(Arc::new(cfg));
        assert_eq!(
            ex.endpoint_reach("https://8.8.8.8/x", false).await,
            Reach::Configured
        );
        assert_eq!(
            ex.endpoint_reach("https://8.8.8.8/x", true).await,
            Reach::Configured
        );
        assert_eq!(
            ex.endpoint_reach("https://8.8.4.4/x", true).await,
            Reach::PublicOnly
        );
        // With private networks refused globally, everything is public-only.
        assert_eq!(
            http(false, false)
                .endpoint_reach("https://10.1.2.3/", false)
                .await,
            Reach::PublicOnly
        );
    }

    #[test]
    fn max_age_parsing() {
        assert_eq!(parse_max_age("public, max-age=3600"), Some(3600));
        assert_eq!(parse_max_age("max-age=\"60\", must-revalidate"), Some(60));
        assert_eq!(parse_max_age("no-cache"), None);
        assert_eq!(parse_max_age("max-age=-1"), None);
    }

    #[tokio::test]
    async fn no_client_is_built_until_a_request() {
        let h = http(true, true);
        assert!(!h.is_built());
        let _ = h
            .get(&url("http://127.0.0.1:9/"), None, 10, Reach::Configured)
            .await;
        assert!(h.is_built());
    }

    /// Serves one canned HTTP response per connection.
    async fn serve(response: Vec<u8>) -> String {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let mut buf = [0u8; 4096];
                let _ = socket.read(&mut buf).await;
                let _ = socket.write_all(&response).await;
                let _ = socket.shutdown().await;
            }
        });
        format!("http://{addr}/")
    }

    #[tokio::test]
    async fn bodies_over_the_cap_fail_and_redirects_are_refused() {
        let h = http(true, true);
        let big = serve(
            format!(
                "HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\n{}",
                "x".repeat(100)
            )
            .into_bytes(),
        )
        .await;
        assert_eq!(
            h.get(&url(&big), None, 99, Reach::Configured).await.err(),
            Some(HttpError::TooLarge)
        );
        assert_eq!(
            h.get(&url(&big), None, 100, Reach::Configured)
                .await
                .unwrap()
                .body
                .len(),
            100
        );
        // Without Content-Length the cap applies while streaming.
        let chunked = serve(
            format!(
                "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n64\r\n{}\r\n0\r\n\r\n",
                "y".repeat(100)
            )
            .into_bytes(),
        )
        .await;
        assert_eq!(
            h.get(&url(&chunked), None, 50, Reach::Configured)
                .await
                .err(),
            Some(HttpError::TooLarge)
        );
        let redirect = serve(
            b"HTTP/1.1 302 Found\r\nLocation: http://169.254.169.254/\r\nContent-Length: 0\r\n\r\n"
                .to_vec(),
        )
        .await;
        assert_eq!(
            h.get(&url(&redirect), None, 100, Reach::Configured)
                .await
                .err(),
            Some(HttpError::Redirect)
        );
    }

    #[tokio::test]
    async fn names_resolving_to_refused_addresses_never_connect() {
        // With private networks refused, `localhost` resolves to nothing usable.
        let h = http(false, true);
        assert_eq!(
            h.get(&url("http://localhost.:9/"), None, 10, Reach::Configured)
                .await
                .err(),
            Some(HttpError::Refused)
        );
    }
}

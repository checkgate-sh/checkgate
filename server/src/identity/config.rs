//! Identity settings read from the environment at startup.
//!
//! Every variable is optional. With none set and no provider configured, the
//! identity module does no network I/O and allocates nothing beyond an empty
//! cache.

use std::time::Duration;

use super::secrets::SecretKey;

/// Largest accepted `OIDC_CLOCK_SKEW_SECS`.
const MAX_CLOCK_SKEW_SECS: u64 = 120;
/// Largest extra CA bundle read from `OIDC_EXTRA_CA_FILE`.
const MAX_CA_FILE_BYTES: u64 = 1024 * 1024;

#[derive(Clone)]
pub(crate) struct IdentityConfig {
    /// `CHECKGATE_PUBLIC_URL`: the origin browsers use to reach Checkgate.
    /// Callback URLs are built from it, never from the request's `Host`.
    /// Required to enable a provider.
    pub public_url: Option<reqwest::Url>,
    /// `CHECKGATE_SECRET_KEY` / `CHECKGATE_SECRET_KEY_FILE`: encrypts client
    /// secrets stored in the database. Separate from `SESSION_SECRET`.
    pub secret_key: Option<SecretKey>,
    /// `OIDC_ALLOW_PRIVATE_ISSUERS` (default true): whether issuer, token,
    /// key and userinfo URLs may be on loopback or private networks
    /// (self-hosted Kanidm and Keycloak usually are). Link-local and
    /// cloud-metadata addresses are refused either way.
    pub allow_private: bool,
    /// `OIDC_ALLOW_INSECURE_HTTP` (default false): allow `http://` provider
    /// URLs. For local development and tests only.
    pub allow_insecure_http: bool,
    /// `OIDC_EXTRA_CA_FILE`: PEM certificates trusted in addition to the
    /// public roots, for providers behind a private CA.
    pub extra_ca_pem: Option<Vec<u8>>,
    /// `OIDC_HTTPS_PROXY`: the only proxy identity requests may use. The
    /// usual `HTTP(S)_PROXY` variables are ignored for identity traffic.
    pub https_proxy: Option<reqwest::Url>,
    /// `OIDC_CLOCK_SKEW_SECS` (default 0, at most 120): tolerance applied to
    /// `exp`, `iat` and `nbf`.
    pub clock_skew: Duration,
    /// `OIDC_PRIVATE_ENDPOINT_ISSUERS`: issuers (exact, comma-separated) whose
    /// discovery document may point Checkgate at private-network endpoints
    /// even though the issuer itself is public (M1b L-7). Without an entry, a
    /// public issuer's token, key and userinfo endpoints must be public too.
    pub private_endpoint_issuers: Vec<String>,
    /// `CHECKGATE_SSO_RECOVERY=admin-password`: the operator's recovery
    /// override. While set, workspace administrators may sign in with their
    /// password although single sign-on is required. Every such sign-in is
    /// audited, and the server logs a warning at startup.
    pub sso_recovery: bool,
    /// `CHECKGATE_ADMIN_BOOTSTRAP=allow` (M5-3): while exactly one workspace
    /// administrator is enabled, that administrator may make another one
    /// (or grant emergency access, or reactivate one) without a second
    /// administrator's approval. Audited; warned about at startup.
    pub admin_bootstrap: bool,
}

impl std::fmt::Debug for IdentityConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IdentityConfig")
            .field(
                "public_url",
                &self.public_url.as_ref().map(reqwest::Url::as_str),
            )
            .field(
                "secret_key",
                &self.secret_key.as_ref().map(|_| "<redacted>"),
            )
            .field("allow_private", &self.allow_private)
            .field("allow_insecure_http", &self.allow_insecure_http)
            .field("extra_ca", &self.extra_ca_pem.is_some())
            .field("https_proxy", &self.https_proxy.is_some())
            .field("clock_skew", &self.clock_skew)
            .field("private_endpoint_issuers", &self.private_endpoint_issuers)
            .field("sso_recovery", &self.sso_recovery)
            .field("admin_bootstrap", &self.admin_bootstrap)
            .finish()
    }
}

fn parse_bool(name: &str, value: Option<String>, default: bool) -> Result<bool, String> {
    match value.as_deref().map(str::trim) {
        None | Some("") => Ok(default),
        Some(v) if v.eq_ignore_ascii_case("true") || v == "1" => Ok(true),
        Some(v) if v.eq_ignore_ascii_case("false") || v == "0" => Ok(false),
        Some(v) => Err(format!("{name} must be true or false, got {v:?}")),
    }
}

impl IdentityConfig {
    pub(crate) fn from_env() -> Result<Self, String> {
        Self::from_lookup(
            |n| std::env::var(n).ok().filter(|v| !v.is_empty()),
            |path| read_limited(path, MAX_CA_FILE_BYTES),
        )
    }

    pub(crate) fn from_lookup(
        lookup: impl Fn(&str) -> Option<String>,
        read_file: impl Fn(&str) -> Result<Vec<u8>, String>,
    ) -> Result<Self, String> {
        let allow_insecure_http = parse_bool(
            "OIDC_ALLOW_INSECURE_HTTP",
            lookup("OIDC_ALLOW_INSECURE_HTTP"),
            false,
        )?;
        let allow_private = parse_bool(
            "OIDC_ALLOW_PRIVATE_ISSUERS",
            lookup("OIDC_ALLOW_PRIVATE_ISSUERS"),
            true,
        )?;

        let public_url = match lookup("CHECKGATE_PUBLIC_URL") {
            None => None,
            Some(raw) => Some(parse_public_url(&raw, allow_insecure_http)?),
        };

        let secret_key = match (
            lookup("CHECKGATE_SECRET_KEY"),
            lookup("CHECKGATE_SECRET_KEY_FILE"),
        ) {
            (Some(_), Some(_)) => {
                return Err(
                    "Set CHECKGATE_SECRET_KEY or CHECKGATE_SECRET_KEY_FILE, not both".to_string(),
                );
            }
            (Some(v), None) => Some(SecretKey::from_base64(&v)?),
            (None, Some(path)) => {
                let raw =
                    read_file(&path).map_err(|e| format!("CHECKGATE_SECRET_KEY_FILE: {e}"))?;
                let text = String::from_utf8(raw).map_err(|_| {
                    "CHECKGATE_SECRET_KEY_FILE must contain base64 text".to_string()
                })?;
                Some(SecretKey::from_base64(text.trim())?)
            }
            (None, None) => None,
        };
        if let (Some(key), Some(session)) = (&secret_key, lookup("SESSION_SECRET"))
            && key.matches_text(&session)
        {
            return Err(
                "CHECKGATE_SECRET_KEY must differ from SESSION_SECRET: they protect different \
                 things and are rotated separately"
                    .to_string(),
            );
        }

        let extra_ca_pem = match lookup("OIDC_EXTRA_CA_FILE") {
            None => None,
            Some(path) => {
                let pem = read_file(&path).map_err(|e| format!("OIDC_EXTRA_CA_FILE: {e}"))?;
                let certs = reqwest::Certificate::from_pem_bundle(&pem).map_err(|e| {
                    format!("OIDC_EXTRA_CA_FILE is not a PEM certificate bundle: {e}")
                })?;
                if certs.is_empty() {
                    return Err("OIDC_EXTRA_CA_FILE contains no certificate".to_string());
                }
                Some(pem)
            }
        };

        let https_proxy = match lookup("OIDC_HTTPS_PROXY") {
            None => None,
            Some(raw) => {
                let url = reqwest::Url::parse(raw.trim())
                    .map_err(|e| format!("OIDC_HTTPS_PROXY is not a URL: {e}"))?;
                if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
                    return Err("OIDC_HTTPS_PROXY must be an http:// or https:// URL".to_string());
                }
                Some(url)
            }
        };

        let clock_skew = match lookup("OIDC_CLOCK_SKEW_SECS") {
            None => 0,
            Some(v) => match v.trim().parse::<u64>() {
                Ok(n) if n <= MAX_CLOCK_SKEW_SECS => n,
                _ => {
                    return Err(format!(
                        "OIDC_CLOCK_SKEW_SECS must be an integer from 0 to {MAX_CLOCK_SKEW_SECS}, got {v:?}"
                    ));
                }
            },
        };

        let mut private_endpoint_issuers = Vec::new();
        if let Some(list) = lookup("OIDC_PRIVATE_ENDPOINT_ISSUERS") {
            for raw in list.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                let url = reqwest::Url::parse(raw).map_err(|_| {
                    format!("OIDC_PRIVATE_ENDPOINT_ISSUERS: {raw:?} is not an issuer URL")
                })?;
                if url.host_str().is_none() || !matches!(url.scheme(), "https" | "http") {
                    return Err(format!(
                        "OIDC_PRIVATE_ENDPOINT_ISSUERS: {raw:?} is not an issuer URL"
                    ));
                }
                if private_endpoint_issuers.len() >= 20 {
                    return Err("OIDC_PRIVATE_ENDPOINT_ISSUERS lists more than 20 issuers".into());
                }
                private_endpoint_issuers.push(raw.to_string());
            }
        }

        let sso_recovery = match lookup("CHECKGATE_SSO_RECOVERY").as_deref().map(str::trim) {
            None | Some("") => false,
            Some("admin-password") => true,
            Some(other) => {
                return Err(format!(
                    "CHECKGATE_SSO_RECOVERY must be admin-password (or unset), got {other:?}"
                ));
            }
        };

        let admin_bootstrap = match lookup("CHECKGATE_ADMIN_BOOTSTRAP")
            .as_deref()
            .map(str::trim)
        {
            None | Some("") => false,
            Some("allow") => true,
            Some(other) => {
                return Err(format!(
                    "CHECKGATE_ADMIN_BOOTSTRAP must be allow (or unset), got {other:?}"
                ));
            }
        };

        Ok(Self {
            public_url,
            secret_key,
            allow_private,
            allow_insecure_http,
            extra_ca_pem,
            https_proxy,
            clock_skew: Duration::from_secs(clock_skew),
            private_endpoint_issuers,
            sso_recovery,
            admin_bootstrap,
        })
    }
}

#[cfg(test)]
impl IdentityConfig {
    /// A configuration for unit tests.
    pub(crate) fn for_tests(allow_private: bool, allow_insecure_http: bool) -> Self {
        Self {
            public_url: None,
            secret_key: None,
            allow_private,
            allow_insecure_http,
            extra_ca_pem: None,
            https_proxy: None,
            clock_skew: Duration::ZERO,
            private_endpoint_issuers: Vec::new(),
            sso_recovery: false,
            admin_bootstrap: false,
        }
    }
}

/// An origin (scheme, host, optional port) with nothing else.
fn parse_public_url(raw: &str, allow_http: bool) -> Result<reqwest::Url, String> {
    let url = reqwest::Url::parse(raw.trim())
        .map_err(|e| format!("CHECKGATE_PUBLIC_URL is not a URL: {e}"))?;
    let scheme_ok = url.scheme() == "https" || (allow_http && url.scheme() == "http");
    if !scheme_ok {
        return Err(
            "CHECKGATE_PUBLIC_URL must start with https:// (http:// only with OIDC_ALLOW_INSECURE_HTTP=true)"
                .to_string(),
        );
    }
    if url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || !matches!(url.path(), "" | "/")
    {
        return Err(
            "CHECKGATE_PUBLIC_URL must be an origin such as https://flags.example.com, without a \
             path, query or credentials"
                .to_string(),
        );
    }
    Ok(url)
}

/// Reads at most `max` bytes of a file; larger files are refused.
pub(crate) fn read_limited(path: &str, max: u64) -> Result<Vec<u8>, String> {
    use std::io::Read as _;
    let file = std::fs::File::open(path).map_err(|e| format!("cannot open {path}: {e}"))?;
    let mut buf = Vec::new();
    file.take(max.saturating_add(1))
        .read_to_end(&mut buf)
        .map_err(|e| format!("cannot read {path}: {e}"))?;
    if u64::try_from(buf.len()).unwrap_or(u64::MAX) > max {
        return Err(format!("{path} is larger than {max} bytes"));
    }
    Ok(buf)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn cfg(vars: &[(&str, &str)]) -> Result<IdentityConfig, String> {
        let map: HashMap<String, String> = vars
            .iter()
            .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
            .collect();
        IdentityConfig::from_lookup(|n| map.get(n).cloned(), |_| Err("no files".to_string()))
    }

    const KEY: &str = "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8=";

    #[test]
    fn defaults_do_nothing() {
        let c = cfg(&[]).unwrap();
        assert!(c.public_url.is_none());
        assert!(c.secret_key.is_none());
        assert!(c.allow_private);
        assert!(!c.allow_insecure_http);
        assert_eq!(c.clock_skew, Duration::ZERO);
    }

    #[test]
    fn public_url_must_be_an_https_origin() {
        assert!(cfg(&[("CHECKGATE_PUBLIC_URL", "https://flags.example.com")]).is_ok());
        assert!(cfg(&[("CHECKGATE_PUBLIC_URL", "https://flags.example.com/")]).is_ok());
        for bad in [
            "http://flags.example.com",
            "https://flags.example.com/app",
            "https://flags.example.com/?x=1",
            "https://user:pw@flags.example.com",
            "flags.example.com",
        ] {
            assert!(cfg(&[("CHECKGATE_PUBLIC_URL", bad)]).is_err(), "{bad}");
        }
        assert!(
            cfg(&[
                ("CHECKGATE_PUBLIC_URL", "http://localhost:3000"),
                ("OIDC_ALLOW_INSECURE_HTTP", "true")
            ])
            .is_ok()
        );
    }

    #[test]
    fn secret_key_is_validated_and_separate_from_the_session_secret() {
        assert!(
            cfg(&[("CHECKGATE_SECRET_KEY", KEY)])
                .unwrap()
                .secret_key
                .is_some()
        );
        assert!(cfg(&[("CHECKGATE_SECRET_KEY", "c2hvcnQ=")]).is_err());
        assert!(cfg(&[("CHECKGATE_SECRET_KEY", "not base64!")]).is_err());
        assert!(
            cfg(&[
                ("CHECKGATE_SECRET_KEY", KEY),
                ("CHECKGATE_SECRET_KEY_FILE", "/x")
            ])
            .is_err()
        );
        assert!(cfg(&[("CHECKGATE_SECRET_KEY", KEY), ("SESSION_SECRET", KEY)]).is_err());
        assert!(cfg(&[("CHECKGATE_SECRET_KEY_FILE", "/nonexistent")]).is_err());
    }

    #[test]
    fn skew_and_flags_parse_strictly() {
        assert_eq!(
            cfg(&[("OIDC_CLOCK_SKEW_SECS", "120")]).unwrap().clock_skew,
            Duration::from_secs(120)
        );
        assert!(cfg(&[("OIDC_CLOCK_SKEW_SECS", "121")]).is_err());
        assert!(cfg(&[("OIDC_CLOCK_SKEW_SECS", "-1")]).is_err());
        assert!(
            !cfg(&[("OIDC_ALLOW_PRIVATE_ISSUERS", "false")])
                .unwrap()
                .allow_private
        );
        assert!(cfg(&[("OIDC_ALLOW_PRIVATE_ISSUERS", "no")]).is_err());
        assert!(cfg(&[("OIDC_HTTPS_PROXY", "socks5://p:1080")]).is_err());
        assert!(cfg(&[("OIDC_EXTRA_CA_FILE", "/nonexistent")]).is_err());
    }

    #[test]
    fn recovery_and_private_endpoint_exceptions_parse_strictly() {
        assert!(!cfg(&[]).unwrap().sso_recovery);
        assert!(
            cfg(&[("CHECKGATE_SSO_RECOVERY", "admin-password")])
                .unwrap()
                .sso_recovery
        );
        for bad in ["true", "1", "yes", "password"] {
            assert!(cfg(&[("CHECKGATE_SSO_RECOVERY", bad)]).is_err(), "{bad}");
        }
        assert!(!cfg(&[]).unwrap().admin_bootstrap);
        assert!(
            cfg(&[("CHECKGATE_ADMIN_BOOTSTRAP", "allow")])
                .unwrap()
                .admin_bootstrap
        );
        for bad in ["true", "1", "yes", "Allow"] {
            assert!(cfg(&[("CHECKGATE_ADMIN_BOOTSTRAP", bad)]).is_err(), "{bad}");
        }
        let c = cfg(&[(
            "OIDC_PRIVATE_ENDPOINT_ISSUERS",
            "https://idp.example.com/realms/a, https://idm.example.com/oauth2/openid/cg",
        )])
        .unwrap();
        assert_eq!(c.private_endpoint_issuers.len(), 2);
        assert!(cfg(&[("OIDC_PRIVATE_ENDPOINT_ISSUERS", "not a url")]).is_err());
    }
}

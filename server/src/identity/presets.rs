//! Provider presets (v0.3.0 M2): configuration on top of the one generic
//! OpenID Connect engine, never a separate engine.
//!
//! A preset decides, for one kind of provider:
//! - the **issuer shape** an administrator may enter (Kanidm's per-client
//!   issuer, Keycloak's realm, Entra ID's tenant-specific issuer, Okta's org or
//!   custom authorization server, Google's single issuer);
//! - the **signing algorithms** that may be allowed, and the defaults;
//! - the default **scopes**, client authentication and `/userinfo` use;
//! - the **identity key** (`sub`, or `<tid>:<oid>` for Entra ID, D-04) and the
//!   **tenant or domain restriction** checked on every ID token (Entra ID
//!   `tid`, Google `hd`);
//! - where **group and role claims** are read from. They are extracted and
//!   validated for the claim preview and for M4; nothing authorizes on them
//!   yet.
//!
//! Email is never an identity or authorization key, for any preset.

use super::providers::TokenAuth;

/// Groups or roles kept from one claim; more means "incomplete" (overage).
pub(crate) const MAX_CLAIM_VALUES: usize = 200;
/// Longest group or role value kept (bytes).
pub(crate) const MAX_CLAIM_VALUE_LEN: usize = 256;
/// Longest claim path (`realm_access.roles`).
pub(crate) const MAX_CLAIM_PATH_LEN: usize = 128;
/// Hosted domains a Google provider may allow.
pub(crate) const MAX_ALLOWED_DOMAINS: usize = 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Preset {
    Generic,
    Kanidm,
    Keycloak,
    Entra,
    Okta,
    Google,
}

/// How the identity key is derived from a validated ID token.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SubjectStrategy {
    /// The `sub` claim (scoped by the issuer).
    Sub,
    /// Entra ID: `<tid>:<oid>`, lower case (D-04). `oid` is the same for every
    /// app registration in the tenant; `sub` is pairwise per app.
    TidOid,
}

impl SubjectStrategy {
    pub(crate) fn parse(s: &str) -> Option<Self> {
        match s {
            "sub" => Some(Self::Sub),
            "tid_oid" => Some(Self::TidOid),
            _ => None,
        }
    }

    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Sub => "sub",
            Self::TidOid => "tid_oid",
        }
    }
}

/// How well Checkgate has verified a preset (shown in the dashboard and the
/// documentation; never "supported" without a real provider).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Verification {
    /// Tested in CI against the real provider in a container.
    Verified,
    /// Tested only against a simulated provider (no real tenant available).
    Unverified,
    /// Standards-based; works with providers that follow OpenID Connect.
    Standard,
}

impl Verification {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Verified => "verified",
            Self::Unverified => "unverified",
            Self::Standard => "standard",
        }
    }
}

/// Every ID token algorithm Checkgate can verify.
const ALL_ALGS: &[&str] = &[
    "RS256", "RS384", "RS512", "PS256", "PS384", "PS512", "ES256", "ES384", "EdDSA",
];

/// What a preset fills in when the administrator does not say otherwise.
pub(crate) struct Defaults {
    pub scopes: &'static [&'static str],
    pub algs: &'static [&'static str],
    pub token_auth: TokenAuth,
    pub subject: SubjectStrategy,
    pub userinfo: bool,
    pub groups_claim: Option<&'static str>,
    pub roles_claim: Option<&'static str>,
}

impl Preset {
    pub(crate) const ALL: [Preset; 6] = [
        Preset::Kanidm,
        Preset::Keycloak,
        Preset::Entra,
        Preset::Okta,
        Preset::Google,
        Preset::Generic,
    ];

    pub(crate) fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "generic" => Self::Generic,
            "kanidm" => Self::Kanidm,
            "keycloak" => Self::Keycloak,
            "entra" => Self::Entra,
            "okta" => Self::Okta,
            "google" => Self::Google,
            _ => return None,
        })
    }

    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Generic => "generic",
            Self::Kanidm => "kanidm",
            Self::Keycloak => "keycloak",
            Self::Entra => "entra",
            Self::Okta => "okta",
            Self::Google => "google",
        }
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Generic => "OpenID Connect",
            Self::Kanidm => "Kanidm",
            Self::Keycloak => "Keycloak",
            Self::Entra => "Microsoft Entra ID",
            Self::Okta => "Okta",
            Self::Google => "Google Workspace",
        }
    }

    pub(crate) fn verification(self) -> Verification {
        match self {
            Self::Kanidm | Self::Keycloak => Verification::Verified,
            Self::Entra | Self::Okta | Self::Google => Verification::Unverified,
            Self::Generic => Verification::Standard,
        }
    }

    /// Software-as-a-service providers: always on the public internet, so
    /// their endpoints must never resolve to a private network.
    pub(crate) fn public_only(self) -> bool {
        matches!(self, Self::Entra | Self::Okta | Self::Google)
    }

    pub(crate) fn defaults(self) -> Defaults {
        let base = Defaults {
            scopes: &["openid", "profile", "email"],
            algs: &["RS256", "ES256", "EdDSA"],
            token_auth: TokenAuth::Basic,
            subject: SubjectStrategy::Sub,
            userinfo: false,
            groups_claim: None,
            roles_claim: None,
        };
        match self {
            Self::Generic => base,
            // Kanidm signs with ES256 unless legacy crypto is enabled for
            // the client; the groups scope adds `groups` (SPNs and UUIDs).
            Self::Kanidm => Defaults {
                scopes: &["openid", "profile", "email", "groups"],
                algs: &["ES256"],
                groups_claim: Some("groups"),
                ..base
            },
            // Groups need a "Group Membership" mapper named `groups`; realm
            // roles are in `realm_access.roles` by default.
            Self::Keycloak => Defaults {
                algs: &["RS256", "ES256", "PS256"],
                groups_claim: Some("groups"),
                roles_claim: Some("realm_access.roles"),
                ..base
            },
            Self::Entra => Defaults {
                algs: &["RS256"],
                subject: SubjectStrategy::TidOid,
                groups_claim: Some("groups"),
                roles_claim: Some("roles"),
                ..base
            },
            // ID tokens can be "thin": /userinfo fills the display claims.
            Self::Okta => Defaults {
                algs: &["RS256"],
                userinfo: true,
                groups_claim: Some("groups"),
                ..base
            },
            // Google has no group claim (groups need the Directory API).
            Self::Google => Defaults {
                algs: &["RS256"],
                ..base
            },
        }
    }

    /// The algorithms an administrator may allow for this preset.
    pub(crate) fn allowed_algs(self) -> &'static [&'static str] {
        match self {
            Self::Generic | Self::Keycloak => ALL_ALGS,
            Self::Kanidm => &["ES256", "RS256"],
            Self::Entra | Self::Okta | Self::Google => &["RS256"],
        }
    }

    /// Subject strategies this preset may use.
    pub(crate) fn allows_strategy(self, s: SubjectStrategy) -> bool {
        match self {
            Self::Entra => true,
            _ => s == SubjectStrategy::Sub,
        }
    }

    /// Checks the issuer's shape. `strict_host` is false only when insecure
    /// HTTP is allowed (local development and tests), so a simulated
    /// provider on another host can stand in for a SaaS one; the path rules
    /// still apply. Returns the Entra tenant id taken from the issuer.
    pub(crate) fn check_issuer(
        self,
        issuer: &reqwest::Url,
        client_id: &str,
        strict_host: bool,
    ) -> Result<Option<String>, String> {
        let host = issuer.host_str().unwrap_or_default().to_ascii_lowercase();
        let path = issuer.path();
        let segments: Vec<&str> = path.split('/').skip(1).collect();
        let err = |msg: &str| Err(msg.to_string());
        match self {
            Self::Generic => Ok(None),
            Self::Kanidm => {
                // https://idm.example.com/oauth2/openid/<client id>
                if segments.as_slice() == ["oauth2", "openid", client_id] {
                    Ok(None)
                } else {
                    err(
                        "A Kanidm issuer is specific to the client: https://<kanidm host>/oauth2/openid/<client ID>, with the same client ID as below.",
                    )
                }
            }
            Self::Keycloak => match segments.as_slice() {
                ["realms", realm] | ["auth", "realms", realm] if valid_name(realm) => Ok(None),
                _ => err(
                    "A Keycloak issuer names the realm: https://<keycloak host>/realms/<realm> (or /auth/realms/<realm> on older versions), without a trailing slash.",
                ),
            },
            Self::Entra => {
                let host_ok = !strict_host
                    || matches!(
                        host.as_str(),
                        "login.microsoftonline.com" | "login.microsoftonline.us"
                    );
                match segments.as_slice() {
                    [tenant, "v2.0"] if host_ok && is_guid(tenant) => {
                        Ok(Some(tenant.to_ascii_lowercase()))
                    }
                    [tenant, "v2.0"]
                        if matches!(*tenant, "common" | "organizations" | "consumers") =>
                    {
                        err(
                            "Use your tenant's own issuer, https://login.microsoftonline.com/<tenant ID>/v2.0. Multi-tenant issuers (common, organizations, consumers) would let other organizations sign in.",
                        )
                    }
                    _ => err(
                        "An Entra ID issuer is https://login.microsoftonline.com/<tenant ID>/v2.0, where the tenant ID is a GUID (Overview page of your tenant).",
                    ),
                }
            }
            Self::Okta => match segments.as_slice() {
                // Org authorization server, or a custom one (`default` too).
                [""] => Ok(None),
                ["oauth2", id] if valid_name(id) => Ok(None),
                _ => err(
                    "An Okta issuer is https://<your Okta domain> (org authorization server) or https://<your Okta domain>/oauth2/<authorization server ID>, without a trailing slash.",
                ),
            },
            Self::Google => {
                let host_ok =
                    !strict_host || (host == "accounts.google.com" && issuer.scheme() == "https");
                if host_ok && segments.as_slice() == [""] {
                    Ok(None)
                } else {
                    err("The Google issuer is exactly https://accounts.google.com.")
                }
            }
        }
    }

    /// The `iss` values an ID token may carry for `issuer`. Google documents
    /// that its ID tokens say `https://accounts.google.com` or
    /// `accounts.google.com`; every other preset needs an exact match.
    pub(crate) fn issuer_aliases(self, issuer: &str) -> Vec<String> {
        let mut out = vec![issuer.to_string()];
        // In production the Google issuer is exactly https://accounts.google.com
        // (checked when it is entered); http:// only exists in tests.
        if self == Self::Google
            && let Some(bare) = issuer
                .strip_prefix("https://")
                .or_else(|| issuer.strip_prefix("http://"))
        {
            out.push(bare.to_string());
        }
        out
    }

    /// How a flow that must prove the person is present now (linking,
    /// re-authentication, test sign-in, invites) asks for it.
    pub(crate) fn fresh_auth(self) -> FreshAuth {
        match self {
            // Google documents no `prompt=login` and no `max_age`: it only
            // offers the account chooser, and `auth_time` through the
            // `claims` parameter. A new sign-in cannot be required.
            Self::Google => FreshAuth::AccountChooser,
            _ => FreshAuth::Required,
        }
    }

    /// A short hint for the claim preview of a provider of this kind.
    pub(crate) fn tenant_label(self) -> Option<&'static str> {
        match self {
            Self::Entra => Some("Tenant ID"),
            Self::Google => Some("Allowed Workspace domains"),
            _ => None,
        }
    }
}

/// How a provider is asked to authenticate the person again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FreshAuth {
    /// `prompt=login`, `max_age=0`, and `auth_time` must be after the start
    /// of the flow.
    Required,
    /// Google: `prompt=select_account`, `max_age=0` and `auth_time`
    /// requested through `claims`; the provider may reuse its own session,
    /// so `auth_time` is not required to be recent (documented limitation).
    AccountChooser,
}

/// A realm or authorization-server name: printable, no slash.
fn valid_name(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 255
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

/// `xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx` (hex).
pub(crate) fn is_guid(s: &str) -> bool {
    let parts: Vec<&str> = s.split('-').collect();
    let lens = [8usize, 4, 4, 4, 12];
    parts.len() == lens.len()
        && parts
            .iter()
            .zip(lens)
            .all(|(p, n)| p.len() == n && p.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// A Google Workspace domain as entered: lower case, plausible host name.
pub(crate) fn normalize_domain(s: &str) -> Option<String> {
    let d = s.trim().trim_end_matches('.').to_ascii_lowercase();
    let ok = !d.is_empty()
        && d.len() <= 253
        && d.contains('.')
        && d.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        });
    ok.then_some(d)
}

/// A dotted claim path such as `groups` or `realm_access.roles`.
pub(crate) fn valid_claim_path(path: &str) -> bool {
    let segments: Vec<&str> = path.split('.').collect();
    !path.is_empty()
        && path.len() <= MAX_CLAIM_PATH_LEN
        && segments.len() <= 4
        && segments.iter().all(|s| {
            !s.is_empty()
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b':' | b'/'))
        })
}

// ── Claims ──────────────────────────────────────────────────────────────────

/// What a provider's settings say about claims.
#[derive(Debug, Clone)]
pub(crate) struct ClaimRules {
    pub preset: Preset,
    pub subject: SubjectStrategy,
    /// Entra ID: the tenant every token must come from (lower case).
    pub tenant_id: Option<String>,
    /// Google: the `hd` values accepted (lower case). Empty = refuse all.
    pub allowed_domains: Vec<String>,
    pub groups_claim: Option<String>,
    pub roles_claim: Option<String>,
}

/// The state of a group or role claim.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ClaimState {
    /// No claim is configured for this provider.
    NotConfigured,
    /// Configured, but not in the token.
    Absent,
    Present,
    /// The provider left values out (Entra ID overage, or more than
    /// [`MAX_CLAIM_VALUES`]): the list is incomplete and must not be used to
    /// authorize.
    Incomplete,
    /// Not a string or a list of strings.
    Invalid,
}

impl ClaimState {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::NotConfigured => "not_configured",
            Self::Absent => "absent",
            Self::Present => "present",
            Self::Incomplete => "incomplete",
            Self::Invalid => "invalid",
        }
    }
}

/// Validated values of one list claim.
#[derive(Debug, Clone)]
pub(crate) struct ClaimList {
    pub state: ClaimState,
    pub values: Vec<String>,
}

impl ClaimList {
    fn none(state: ClaimState) -> Self {
        Self {
            state,
            values: Vec::new(),
        }
    }
}

/// Why a validated ID token still does not identify an allowed person.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ClaimError {
    /// Entra ID: `tid` missing, not a GUID, or another tenant.
    Tenant,
    /// Entra ID: `oid` missing or not a GUID.
    ObjectId,
    /// Google: `hd` missing (not a Workspace account) or not allowed.
    HostedDomain,
}

impl ClaimError {
    pub(crate) fn code(self) -> &'static str {
        match self {
            Self::Tenant => "claim_tenant",
            Self::ObjectId => "claim_oid",
            Self::HostedDomain => "claim_hosted_domain",
        }
    }

    /// The dashboard's message key.
    pub(crate) fn user_code(self) -> &'static str {
        match self {
            Self::Tenant | Self::HostedDomain => "organization_not_allowed",
            Self::ObjectId => "invalid_response",
        }
    }
}

/// What Checkgate takes from a validated ID token, after the preset rules.
#[derive(Debug, Clone)]
pub(crate) struct Derived {
    /// The identity key stored in `user_identities.subject`.
    pub subject_key: String,
    pub tenant: Option<String>,
    pub hosted_domain: Option<String>,
    pub groups: ClaimList,
    pub roles: ClaimList,
}

fn claim_str<'a>(
    claims: &'a serde_json::Map<String, serde_json::Value>,
    name: &str,
) -> Option<&'a str> {
    claims.get(name).and_then(serde_json::Value::as_str)
}

/// Applies the preset's identity, tenant and domain rules and extracts group
/// and role claims. `subject` is the validated `sub`; `claims` are the other
/// claims of the ID token (already size-bounded by the token limit).
pub(crate) fn derive(
    rules: &ClaimRules,
    subject: &str,
    claims: &serde_json::Map<String, serde_json::Value>,
) -> Result<Derived, ClaimError> {
    let mut tenant = None;
    if rules.preset == Preset::Entra || rules.subject == SubjectStrategy::TidOid {
        let tid = claim_str(claims, "tid")
            .filter(|t| is_guid(t))
            .map(str::to_ascii_lowercase)
            .ok_or(ClaimError::Tenant)?;
        if rules.tenant_id.as_deref() != Some(tid.as_str()) {
            return Err(ClaimError::Tenant);
        }
        tenant = Some(tid);
    }
    let subject_key = match rules.subject {
        SubjectStrategy::Sub => subject.to_string(),
        SubjectStrategy::TidOid => {
            let oid = claim_str(claims, "oid")
                .filter(|o| is_guid(o))
                .map(str::to_ascii_lowercase)
                .ok_or(ClaimError::ObjectId)?;
            format!("{}:{oid}", tenant.as_deref().unwrap_or_default())
        }
    };
    let mut hosted_domain = None;
    if rules.preset == Preset::Google {
        // `hd` is the only reliable Workspace marker; the email domain is not.
        let hd = claim_str(claims, "hd")
            .map(|d| d.trim().to_ascii_lowercase())
            .filter(|d| rules.allowed_domains.iter().any(|a| a == d))
            .ok_or(ClaimError::HostedDomain)?;
        hosted_domain = Some(hd);
    }
    let groups = match rules.groups_claim.as_deref() {
        None => ClaimList::none(ClaimState::NotConfigured),
        Some(path) => {
            if rules.preset == Preset::Entra && entra_overage(claims, path) {
                ClaimList::none(ClaimState::Incomplete)
            } else {
                extract_list(claims, path)
            }
        }
    };
    let roles = match rules.roles_claim.as_deref() {
        None => ClaimList::none(ClaimState::NotConfigured),
        Some(path) => extract_list(claims, path),
    };
    Ok(Derived {
        subject_key,
        tenant,
        hosted_domain,
        groups,
        roles,
    })
}

/// Entra ID leaves `groups` out above 200 groups and says so with
/// `_claim_names.groups` (or `hasgroups` in the implicit flow).
fn entra_overage(claims: &serde_json::Map<String, serde_json::Value>, path: &str) -> bool {
    let named = claims
        .get("_claim_names")
        .and_then(serde_json::Value::as_object)
        .is_some_and(|n| n.contains_key(path));
    let has = claims.get("hasgroups").and_then(serde_json::Value::as_bool) == Some(true);
    named || has
}

/// The strings at `path`: one string or an array of strings, each printable
/// and at most [`MAX_CLAIM_VALUE_LEN`] bytes; at most [`MAX_CLAIM_VALUES`].
pub(crate) fn extract_list(
    claims: &serde_json::Map<String, serde_json::Value>,
    path: &str,
) -> ClaimList {
    let mut segments = path.split('.');
    let Some(first) = segments.next() else {
        return ClaimList::none(ClaimState::Invalid);
    };
    let mut value = claims.get(first);
    for seg in segments {
        value = value.and_then(|v| v.get(seg));
    }
    let Some(value) = value else {
        return ClaimList::none(ClaimState::Absent);
    };
    let items: Vec<&serde_json::Value> = match value {
        serde_json::Value::String(_) => vec![value],
        serde_json::Value::Array(list) => list.iter().collect(),
        _ => return ClaimList::none(ClaimState::Invalid),
    };
    if items.len() > MAX_CLAIM_VALUES {
        return ClaimList::none(ClaimState::Incomplete);
    }
    let mut values = Vec::with_capacity(items.len());
    for item in items {
        let Some(s) = item.as_str() else {
            return ClaimList::none(ClaimState::Invalid);
        };
        if s.is_empty() || s.len() > MAX_CLAIM_VALUE_LEN || s.chars().any(char::is_control) {
            return ClaimList::none(ClaimState::Invalid);
        }
        if !values.iter().any(|v: &String| v == s) {
            values.push(s.to_string());
        }
    }
    ClaimList {
        state: ClaimState::Present,
        values,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn url(s: &str) -> reqwest::Url {
        reqwest::Url::parse(s).unwrap()
    }

    const TID: &str = "72f988bf-86f1-41af-91ab-2d7cd011db47";

    #[test]
    fn issuer_shapes_per_preset() {
        let ok = |p: Preset, i: &str, c: &str| p.check_issuer(&url(i), c, true).is_ok();
        assert!(ok(
            Preset::Kanidm,
            "https://idm.example.com/oauth2/openid/checkgate",
            "checkgate"
        ));
        assert!(!ok(
            Preset::Kanidm,
            "https://idm.example.com/oauth2/openid/other",
            "checkgate"
        ));
        assert!(!ok(
            Preset::Kanidm,
            "https://idm.example.com/oauth2/openid/checkgate/",
            "checkgate"
        ));
        assert!(!ok(Preset::Kanidm, "https://idm.example.com", "checkgate"));

        assert!(ok(
            Preset::Keycloak,
            "https://kc.example.com/realms/acme",
            "x"
        ));
        assert!(ok(
            Preset::Keycloak,
            "https://kc.example.com/auth/realms/acme",
            "x"
        ));
        assert!(!ok(
            Preset::Keycloak,
            "https://kc.example.com/realms/acme/",
            "x"
        ));
        assert!(!ok(Preset::Keycloak, "https://kc.example.com/", "x"));

        let entra = format!("https://login.microsoftonline.com/{TID}/v2.0");
        assert_eq!(
            Preset::Entra.check_issuer(&url(&entra), "x", true).unwrap(),
            Some(TID.to_string())
        );
        for bad in [
            "https://login.microsoftonline.com/common/v2.0",
            "https://login.microsoftonline.com/organizations/v2.0",
            "https://login.microsoftonline.com/consumers/v2.0",
            "https://login.microsoftonline.com/contoso.onmicrosoft.com/v2.0",
            "https://sts.windows.net/72f988bf-86f1-41af-91ab-2d7cd011db47/",
            "https://evil.example/72f988bf-86f1-41af-91ab-2d7cd011db47/v2.0",
        ] {
            assert!(!ok(Preset::Entra, bad, "x"), "{bad}");
        }
        // Tests may stand in another host, never another path.
        assert!(
            Preset::Entra
                .check_issuer(&url(&format!("http://127.0.0.1:9/{TID}/v2.0")), "x", false)
                .is_ok()
        );
        assert!(
            Preset::Entra
                .check_issuer(&url("http://127.0.0.1:9/common/v2.0"), "x", false)
                .is_err()
        );

        assert!(ok(Preset::Okta, "https://acme.okta.com", "x"));
        assert!(ok(
            Preset::Okta,
            "https://acme.okta.com/oauth2/default",
            "x"
        ));
        assert!(ok(
            Preset::Okta,
            "https://login.acme.com/oauth2/aus1a2b3c",
            "x"
        ));
        assert!(!ok(
            Preset::Okta,
            "https://acme.okta.com/oauth2/default/",
            "x"
        ));
        assert!(!ok(Preset::Okta, "https://acme.okta.com/other", "x"));

        assert!(ok(Preset::Google, "https://accounts.google.com", "x"));
        assert!(!ok(Preset::Google, "https://accounts.google.com/x", "x"));
        assert!(!ok(Preset::Google, "https://accounts.google.evil", "x"));

        assert!(ok(
            Preset::Generic,
            "https://anything.example/whatever/",
            "x"
        ));
    }

    #[test]
    fn only_google_accepts_the_scheme_less_issuer() {
        assert_eq!(
            Preset::Google.issuer_aliases("https://accounts.google.com"),
            ["https://accounts.google.com", "accounts.google.com"]
        );
        assert_eq!(
            Preset::Okta.issuer_aliases("https://acme.okta.com"),
            ["https://acme.okta.com"]
        );
    }

    #[test]
    fn presets_restrict_algorithms_and_strategies() {
        for p in Preset::ALL {
            let d = p.defaults();
            assert!(d.algs.iter().all(|a| p.allowed_algs().contains(a)), "{p:?}");
            assert!(d.scopes.contains(&"openid"));
            assert!(p.allows_strategy(d.subject));
            assert_eq!(Preset::parse(p.as_str()), Some(p));
        }
        assert!(!Preset::Entra.allowed_algs().contains(&"ES256"));
        assert!(!Preset::Google.allows_strategy(SubjectStrategy::TidOid));
        assert_eq!(Preset::Entra.defaults().subject, SubjectStrategy::TidOid);
        assert!(Preset::Okta.defaults().userinfo);
        assert_eq!(Preset::parse("saml"), None);
    }

    fn rules(preset: Preset) -> ClaimRules {
        let d = preset.defaults();
        ClaimRules {
            preset,
            subject: d.subject,
            tenant_id: Some(TID.to_string()),
            allowed_domains: vec!["acme.com".into()],
            groups_claim: d.groups_claim.map(str::to_string),
            roles_claim: d.roles_claim.map(str::to_string),
        }
    }

    fn map(v: serde_json::Value) -> serde_json::Map<String, serde_json::Value> {
        v.as_object().unwrap().clone()
    }

    #[test]
    fn entra_identity_is_tenant_and_object_id() {
        let oid = "00000000-0000-0000-66f3-3332eca7ea81";
        let c = map(
            json!({ "tid": TID.to_uppercase(), "oid": oid, "groups": ["g1", "g2"], "roles": ["Admin"] }),
        );
        let d = derive(&rules(Preset::Entra), "pairwise-sub", &c).unwrap();
        assert_eq!(d.subject_key, format!("{TID}:{oid}"));
        assert_eq!(d.groups.values, ["g1", "g2"]);
        assert_eq!(d.roles.values, ["Admin"]);
        // Another tenant, a missing tid or oid: refused.
        let other = map(json!({ "tid": "11111111-1111-1111-1111-111111111111", "oid": oid }));
        assert_eq!(
            derive(&rules(Preset::Entra), "s", &other).unwrap_err(),
            ClaimError::Tenant
        );
        assert_eq!(
            derive(&rules(Preset::Entra), "s", &map(json!({ "oid": oid }))).unwrap_err(),
            ClaimError::Tenant
        );
        assert_eq!(
            derive(
                &rules(Preset::Entra),
                "s",
                &map(json!({ "tid": TID, "oid": "not-a-guid" }))
            )
            .unwrap_err(),
            ClaimError::ObjectId
        );
        // Group overage: the list is marked incomplete, never partial.
        let over = map(json!({ "tid": TID, "oid": oid,
            "_claim_names": { "groups": "src1" },
            "_claim_sources": { "src1": { "endpoint": "https://graph.microsoft.com/x" } } }));
        let d = derive(&rules(Preset::Entra), "s", &over).unwrap();
        assert_eq!(d.groups.state, ClaimState::Incomplete);
        assert!(d.groups.values.is_empty());
        let has = map(json!({ "tid": TID, "oid": oid, "hasgroups": true }));
        assert_eq!(
            derive(&rules(Preset::Entra), "s", &has)
                .unwrap()
                .groups
                .state,
            ClaimState::Incomplete
        );
    }

    #[test]
    fn google_requires_an_allowed_hosted_domain() {
        let r = rules(Preset::Google);
        let d = derive(
            &r,
            "1234",
            &map(json!({ "hd": "ACME.com", "email": "a@acme.com" })),
        )
        .unwrap();
        assert_eq!(d.subject_key, "1234");
        assert_eq!(d.hosted_domain.as_deref(), Some("acme.com"));
        // A consumer account (no hd) or another domain, whatever the email says.
        for c in [
            json!({ "email": "a@acme.com" }),
            json!({ "hd": "evil.com" }),
        ] {
            assert_eq!(
                derive(&r, "1", &map(c)).unwrap_err(),
                ClaimError::HostedDomain
            );
        }
        let mut none = r.clone();
        none.allowed_domains.clear();
        assert!(derive(&none, "1", &map(json!({ "hd": "acme.com" }))).is_err());
    }

    #[test]
    fn group_and_role_claims_are_validated() {
        let r = rules(Preset::Keycloak);
        let d = derive(
            &r,
            "s",
            &map(json!({
                "groups": ["/eng", "/eng", "/ops"],
                "realm_access": { "roles": ["release-manager"] }
            })),
        )
        .unwrap();
        assert_eq!(d.groups.values, ["/eng", "/ops"]);
        assert_eq!(d.roles.values, ["release-manager"]);
        assert_eq!(
            derive(&r, "s", &map(json!({}))).unwrap().groups.state,
            ClaimState::Absent
        );
        for bad in [
            json!({ "groups": [1] }),
            json!({ "groups": { "a": 1 } }),
            json!({ "groups": ["a\nb"] }),
            json!({ "groups": [""] }),
        ] {
            assert_eq!(
                derive(&r, "s", &map(bad.clone())).unwrap().groups.state,
                ClaimState::Invalid,
                "{bad}"
            );
        }
        let many: Vec<String> = (0..=MAX_CLAIM_VALUES).map(|i| format!("g{i}")).collect();
        assert_eq!(
            derive(&r, "s", &map(json!({ "groups": many })))
                .unwrap()
                .groups
                .state,
            ClaimState::Incomplete
        );
        assert_eq!(
            derive(&r, "s", &map(json!({ "groups": "single" })))
                .unwrap()
                .groups
                .values,
            ["single"]
        );
        let g = rules(Preset::Google);
        assert_eq!(
            derive(&g, "s", &map(json!({ "hd": "acme.com" })))
                .unwrap()
                .groups
                .state,
            ClaimState::NotConfigured
        );
    }

    #[test]
    fn small_validators() {
        assert!(is_guid(TID));
        assert!(!is_guid("72f988bf86f141af91ab2d7cd011db47"));
        assert_eq!(normalize_domain(" ACME.com. ").as_deref(), Some("acme.com"));
        for bad in ["", "acme", "-a.com", "a..com", "a b.com", "a/b.com"] {
            assert!(normalize_domain(bad).is_none(), "{bad}");
        }
        assert!(valid_claim_path("groups"));
        assert!(valid_claim_path("realm_access.roles"));
        assert!(valid_claim_path("resource_access.checkgate.roles"));
        for bad in ["", ".x", "a..b", "a.b.c.d.e", "a b", &"x".repeat(129)] {
            assert!(!valid_claim_path(bad), "{bad}");
        }
    }
}

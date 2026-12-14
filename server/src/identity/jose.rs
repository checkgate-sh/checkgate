//! ID token verification (decision D-03, reassessed in M1b).
//!
//! `jsonwebtoken` 12 parses the compact JWS, enforces the algorithm
//! allow-list and the key family, and checks `exp`, `nbf`, `iss` and `aud`.
//! It is built without a crypto backend: [`PROVIDER`] verifies signatures
//! with `ring`, which rustls already links for TLS. No signing is possible
//! through it, and HMAC (`HS*`) and `none` are refused before any key is
//! looked at. Checkgate then applies the OpenID Connect rules the library does
//! not know (OIDC Core §3.1.3.7): a single audience equal to the client id,
//! `azp`, `iat` against the transaction start, `nonce`, and a bounded
//! subject. Nothing here implements a cryptographic primitive.

use std::sync::OnceLock;

use base64::Engine as _;
use jsonwebtoken::crypto::{CryptoProvider, JwtSigner, JwtVerifier, KeyUtils};
use jsonwebtoken::errors::ErrorKind;
use jsonwebtoken::{Algorithm, AlgorithmFamily, DecodingKey, DecodingKeyKind, Validation};
use ring::signature::{self as rsig, RsaPublicKeyComponents, UnparsedPublicKey};
use serde::Deserialize;

/// Asymmetric algorithms Checkgate can verify. A provider's allow-list is a
/// subset; the default is RS256, ES256 and EdDSA (Ed25519).
pub(crate) const SUPPORTED_ALGS: [&str; 9] = [
    "RS256", "RS384", "RS512", "PS256", "PS384", "PS512", "ES256", "ES384", "EdDSA",
];
/// Largest ID token accepted (bytes).
pub(crate) const MAX_TOKEN_LEN: usize = 16 * 1024;
/// JWK set entries read at most; a larger set is refused.
pub(crate) const MAX_JWKS_ENTRIES: usize = 64;
/// Usable signature keys kept per provider.
pub(crate) const MAX_KEYS: usize = 32;
/// Longest `sub` accepted (bytes).
pub(crate) const MAX_SUBJECT_LEN: usize = 255;

/// An asymmetric algorithm name, or `None` for anything else (`HS*`, `none`,
/// unknown).
pub(crate) fn parse_alg(name: &str) -> Option<Algorithm> {
    Some(match name {
        "RS256" => Algorithm::RS256,
        "RS384" => Algorithm::RS384,
        "RS512" => Algorithm::RS512,
        "PS256" => Algorithm::PS256,
        "PS384" => Algorithm::PS384,
        "PS512" => Algorithm::PS512,
        "ES256" => Algorithm::ES256,
        "ES384" => Algorithm::ES384,
        "EdDSA" => Algorithm::EdDSA,
        _ => return None,
    })
}

pub(crate) fn alg_name(alg: Algorithm) -> &'static str {
    match alg {
        Algorithm::RS256 => "RS256",
        Algorithm::RS384 => "RS384",
        Algorithm::RS512 => "RS512",
        Algorithm::PS256 => "PS256",
        Algorithm::PS384 => "PS384",
        Algorithm::PS512 => "PS512",
        Algorithm::ES256 => "ES256",
        Algorithm::ES384 => "ES384",
        Algorithm::EdDSA => "EdDSA",
        // Symmetric, or added to the library later: never allowed.
        _ => "unsupported",
    }
}

// ── ring-backed crypto provider for jsonwebtoken ────────────────────────────

fn no_signer(
    _: &Algorithm,
    _: &jsonwebtoken::EncodingKey,
) -> jsonwebtoken::errors::Result<Box<dyn JwtSigner>> {
    Err(ErrorKind::UnsupportedAlgorithm.into())
}

fn ring_verifier(
    alg: &Algorithm,
    key: &DecodingKey,
) -> jsonwebtoken::errors::Result<Box<dyn JwtVerifier>> {
    if alg.family() != key.family() {
        return Err(ErrorKind::InvalidAlgorithm.into());
    }
    let material = match (alg, key.kind()) {
        (Algorithm::HS256 | Algorithm::HS384 | Algorithm::HS512, _) => {
            return Err(ErrorKind::UnsupportedAlgorithm.into());
        }
        (_, DecodingKeyKind::RsaModulusExponent { n, e }) => {
            let params: &'static rsig::RsaParameters = match alg {
                Algorithm::RS256 => &rsig::RSA_PKCS1_2048_8192_SHA256,
                Algorithm::RS384 => &rsig::RSA_PKCS1_2048_8192_SHA384,
                Algorithm::RS512 => &rsig::RSA_PKCS1_2048_8192_SHA512,
                Algorithm::PS256 => &rsig::RSA_PSS_2048_8192_SHA256,
                Algorithm::PS384 => &rsig::RSA_PSS_2048_8192_SHA384,
                Algorithm::PS512 => &rsig::RSA_PSS_2048_8192_SHA512,
                _ => return Err(ErrorKind::InvalidAlgorithm.into()),
            };
            Material::Rsa {
                n: n.clone(),
                e: e.clone(),
                params,
            }
        }
        (_, DecodingKeyKind::SecretOrDer(bytes)) => {
            let verification: &'static dyn rsig::VerificationAlgorithm = match alg {
                Algorithm::ES256 => &rsig::ECDSA_P256_SHA256_FIXED,
                Algorithm::ES384 => &rsig::ECDSA_P384_SHA384_FIXED,
                Algorithm::EdDSA => &rsig::ED25519,
                _ => return Err(ErrorKind::InvalidAlgorithm.into()),
            };
            Material::Raw {
                bytes: bytes.clone(),
                verification,
            }
        }
    };
    Ok(Box::new(RingVerifier {
        alg: *alg,
        material,
    }))
}

fn no_key_utils_1(_: &[u8]) -> jsonwebtoken::errors::Result<(Vec<u8>, Vec<u8>)> {
    Err(ErrorKind::InvalidKeyFormat.into())
}

fn no_key_utils_2(
    _: &[u8],
    _: Algorithm,
) -> jsonwebtoken::errors::Result<(jsonwebtoken::jwk::EllipticCurve, Vec<u8>, Vec<u8>)> {
    Err(ErrorKind::InvalidKeyFormat.into())
}

fn no_key_utils_3(
    _: &[u8],
    _: &jsonwebtoken::jwk::EllipticCurve,
) -> jsonwebtoken::errors::Result<Vec<u8>> {
    Err(ErrorKind::InvalidKeyFormat.into())
}

fn no_key_utils_4(
    _: &[u8],
    _: jsonwebtoken::jwk::ThumbprintHash,
) -> jsonwebtoken::errors::Result<Vec<u8>> {
    Err(ErrorKind::InvalidKeyFormat.into())
}

/// Verification only. The JWK helpers (thumbprints, key extraction from
/// private keys) are never used by Checkgate and answer errors, not the
/// library's panicking placeholders.
static PROVIDER: CryptoProvider = CryptoProvider {
    signer_factory: no_signer,
    verifier_factory: ring_verifier,
    key_utils: KeyUtils {
        rsa_pub_components_from_private_key: no_key_utils_1,
        rsa_pub_components_from_public_key: no_key_utils_1,
        ec_pub_components_from_private_key: no_key_utils_2,
        ed_pub_components_from_private_key: no_key_utils_3,
        compute_digest: no_key_utils_4,
    },
};

/// Installs [`PROVIDER`] as jsonwebtoken's process-wide provider. Returns
/// false if another provider is installed (then nothing is verified).
pub(crate) fn ensure_provider() -> bool {
    static OURS: OnceLock<bool> = OnceLock::new();
    *OURS.get_or_init(|| {
        let _ = PROVIDER.install_default();
        CryptoProvider::try_get_default().is_some_and(|p| std::ptr::eq(p, &PROVIDER))
    })
}

enum Material {
    Rsa {
        n: Vec<u8>,
        e: Vec<u8>,
        params: &'static rsig::RsaParameters,
    },
    Raw {
        bytes: Vec<u8>,
        verification: &'static dyn rsig::VerificationAlgorithm,
    },
}

struct RingVerifier {
    alg: Algorithm,
    material: Material,
}

impl jsonwebtoken::signature::Verifier<Vec<u8>> for RingVerifier {
    fn verify(
        &self,
        msg: &[u8],
        signature: &Vec<u8>,
    ) -> Result<(), jsonwebtoken::signature::Error> {
        let ok = match &self.material {
            Material::Rsa { n, e, params } => RsaPublicKeyComponents { n, e }
                .verify(params, msg, signature)
                .is_ok(),
            Material::Raw {
                bytes,
                verification,
            } => UnparsedPublicKey::new(*verification, bytes)
                .verify(msg, signature)
                .is_ok(),
        };
        if ok {
            Ok(())
        } else {
            Err(jsonwebtoken::signature::Error::new())
        }
    }
}

impl JwtVerifier for RingVerifier {
    fn algorithm(&self) -> Algorithm {
        self.alg
    }
}

// ── JWK sets ────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum KeyKind {
    Rsa,
    P256,
    P384,
    Ed25519,
}

impl KeyKind {
    fn supports(self, alg: Algorithm) -> bool {
        match self {
            KeyKind::Rsa => alg.family() == AlgorithmFamily::Rsa,
            KeyKind::P256 => alg == Algorithm::ES256,
            KeyKind::P384 => alg == Algorithm::ES384,
            KeyKind::Ed25519 => alg == Algorithm::EdDSA,
        }
    }
}

/// One usable signature-verification key.
#[derive(Clone)]
pub(crate) struct Jwk {
    pub kid: Option<String>,
    /// The key's own `alg`, if it names one: then only that algorithm.
    pub alg: Option<Algorithm>,
    pub kind: KeyKind,
    key: DecodingKey,
}

impl Jwk {
    pub(crate) fn usable_for(&self, alg: Algorithm) -> bool {
        self.kind.supports(alg) && self.alg.is_none_or(|a| a == alg)
    }
}

#[derive(Deserialize)]
struct RawSet {
    keys: Vec<serde_json::Value>,
}

#[derive(Deserialize)]
struct RawKey {
    kty: String,
    #[serde(rename = "use")]
    use_: Option<String>,
    key_ops: Option<Vec<String>>,
    alg: Option<String>,
    kid: Option<String>,
    n: Option<String>,
    e: Option<String>,
    crv: Option<String>,
    x: Option<String>,
    y: Option<String>,
}

fn b64url(s: &str) -> Option<Vec<u8>> {
    base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(s.trim_end_matches('='))
        .ok()
}

fn b64url_text(bytes: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

fn parse_key(raw: RawKey) -> Option<Jwk> {
    if raw.use_.as_deref().is_some_and(|u| u != "sig") {
        return None;
    }
    if raw
        .key_ops
        .as_ref()
        .is_some_and(|ops| !ops.iter().any(|o| o == "verify"))
    {
        return None;
    }
    // A key that names a symmetric or unknown algorithm is not usable.
    let alg = match raw.alg.as_deref() {
        None => None,
        Some(name) => Some(parse_alg(name)?),
    };
    let kid = raw.kid.filter(|k| !k.is_empty() && k.len() <= 256);
    let (kind, key) = match raw.kty.as_str() {
        "RSA" => {
            let n = b64url(raw.n.as_deref()?)?;
            let e = b64url(raw.e.as_deref()?)?;
            let first = n.iter().position(|b| *b != 0)?;
            let n = n.get(first..)?.to_vec();
            // 2048 to 8192 bits, as ring enforces at verification.
            if !(256..=1024).contains(&n.len()) || e.is_empty() || e.len() > 8 {
                return None;
            }
            (KeyKind::Rsa, DecodingKey::from_rsa_raw_components(&n, &e))
        }
        "EC" => {
            let (kind, len) = match raw.crv.as_deref()? {
                "P-256" => (KeyKind::P256, 32),
                "P-384" => (KeyKind::P384, 48),
                _ => return None,
            };
            let x = b64url(raw.x.as_deref()?)?;
            let y = b64url(raw.y.as_deref()?)?;
            if x.len() != len || y.len() != len {
                return None;
            }
            let key = DecodingKey::from_ec_components(&b64url_text(&x), &b64url_text(&y)).ok()?;
            (kind, key)
        }
        "OKP" => {
            if raw.crv.as_deref()? != "Ed25519" {
                return None;
            }
            let x = b64url(raw.x.as_deref()?)?;
            if x.len() != 32 {
                return None;
            }
            (
                KeyKind::Ed25519,
                DecodingKey::from_ed_components(&b64url_text(&x)).ok()?,
            )
        }
        _ => return None,
    };
    if alg.is_some_and(|a| !kind.supports(a)) {
        return None;
    }
    Some(Jwk {
        kid,
        alg,
        kind,
        key,
    })
}

/// The usable signature keys of a JWK set. Unknown key types, encryption
/// keys and symmetric keys are skipped (a provider may publish them); a set
/// with more than [`MAX_JWKS_ENTRIES`] entries is refused, and at most
/// [`MAX_KEYS`] keys are kept.
pub(crate) fn parse_jwks(body: &[u8]) -> Result<Vec<Jwk>, &'static str> {
    let set: RawSet = serde_json::from_slice(body).map_err(|_| "invalid_jwks")?;
    if set.keys.len() > MAX_JWKS_ENTRIES {
        return Err("too_many_keys");
    }
    let keys: Vec<Jwk> = set
        .keys
        .into_iter()
        .filter_map(|v| serde_json::from_value::<RawKey>(v).ok())
        .filter_map(parse_key)
        .take(MAX_KEYS)
        .collect();
    if keys.is_empty() {
        return Err("no_usable_keys");
    }
    Ok(keys)
}

// ── ID tokens ───────────────────────────────────────────────────────────────

/// Why an ID token was refused. [`TokenError::code`] is a stable reason for
/// audit events and logs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub(crate) enum TokenError {
    Malformed,
    /// `alg` is symmetric, `none`, unknown or not allowed for this provider.
    Algorithm,
    /// A `crit` header names an extension Checkgate does not implement.
    CriticalHeader,
    /// No key matches `kid` (after a refresh, the caller decides).
    UnknownKey,
    /// No `kid` and more than one candidate key.
    AmbiguousKey,
    Signature,
    Issuer,
    Audience,
    AuthorizedParty,
    Expired,
    IssuedInFuture,
    IssuedBeforeTransaction,
    NotYetValid,
    Nonce,
    Subject,
    /// Linking: `auth_time` older than the transaction (or in the future).
    AuthenticationNotFresh,
    /// Linking: the provider sent no `auth_time` (Entra ID: the optional
    /// claim is not configured for the app).
    AuthTimeMissing,
    /// The crypto provider is not installed (never expected).
    Provider,
}

impl TokenError {
    pub(crate) fn code(self) -> &'static str {
        match self {
            TokenError::Malformed => "token_malformed",
            TokenError::Algorithm => "token_algorithm",
            TokenError::CriticalHeader => "token_crit_header",
            TokenError::UnknownKey => "token_unknown_key",
            TokenError::AmbiguousKey => "token_ambiguous_key",
            TokenError::Signature => "token_signature",
            TokenError::Issuer => "token_issuer",
            TokenError::Audience => "token_audience",
            TokenError::AuthorizedParty => "token_azp",
            TokenError::Expired => "token_expired",
            TokenError::IssuedInFuture => "token_iat_future",
            TokenError::IssuedBeforeTransaction => "token_iat_stale",
            TokenError::NotYetValid => "token_nbf",
            TokenError::Nonce => "token_nonce",
            TokenError::Subject => "token_subject",
            TokenError::AuthenticationNotFresh => "token_auth_time",
            TokenError::AuthTimeMissing => "token_auth_time_missing",
            TokenError::Provider => "token_provider",
        }
    }
}

#[derive(Deserialize)]
struct RawHeader {
    alg: String,
    kid: Option<String>,
    crit: Option<serde_json::Value>,
}

/// The `alg` and `kid` of a token, after the allow-list and `crit` checks.
pub(crate) fn header_of(
    token: &str,
    allowed: &[Algorithm],
) -> Result<(Algorithm, Option<String>), TokenError> {
    if token.len() > MAX_TOKEN_LEN {
        return Err(TokenError::Malformed);
    }
    let mut parts = token.split('.');
    let (Some(header), Some(_), Some(_), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(TokenError::Malformed);
    };
    let raw = b64url(header).ok_or(TokenError::Malformed)?;
    let header: RawHeader = serde_json::from_slice(&raw).map_err(|_| TokenError::Malformed)?;
    if header.crit.is_some() {
        return Err(TokenError::CriticalHeader);
    }
    let alg = parse_alg(&header.alg).ok_or(TokenError::Algorithm)?;
    if !allowed.contains(&alg) {
        return Err(TokenError::Algorithm);
    }
    Ok((alg, header.kid))
}

/// The key for a token: by `kid`, or the only candidate when there is no
/// `kid` (OIDC Core §10.1: with several keys, `kid` is required).
pub(crate) fn select_key<'a>(
    keys: &'a [Jwk],
    alg: Algorithm,
    kid: Option<&str>,
) -> Result<&'a Jwk, TokenError> {
    let mut candidates = keys
        .iter()
        .filter(|k| k.usable_for(alg))
        .filter(|k| kid.is_none_or(|kid| k.kid.as_deref() == Some(kid)));
    let first = candidates.next().ok_or(TokenError::UnknownKey)?;
    if kid.is_none() && candidates.next().is_some() {
        return Err(TokenError::AmbiguousKey);
    }
    Ok(first)
}

/// What a valid ID token must say.
pub(crate) struct Expected<'a> {
    /// The provider's issuer, then any alias its preset documents (Google's
    /// scheme-less form). `iss` must equal one of them exactly.
    pub issuers: &'a [String],
    pub client_id: &'a str,
    pub nonce: &'a str,
    /// Unix seconds when the sign-in transaction started.
    pub transaction_started: i64,
    pub now: i64,
    pub skew: i64,
    /// Linking: the provider must have authenticated the person at or after
    /// this time (`auth_time`, requested with `max_age=0`).
    pub authenticated_after: Option<i64>,
}

#[derive(Deserialize)]
struct RawClaims {
    iss: String,
    sub: String,
    aud: serde_json::Value,
    azp: Option<String>,
    exp: serde_json::Number,
    iat: Option<serde_json::Number>,
    nbf: Option<serde_json::Number>,
    nonce: Option<String>,
    auth_time: Option<serde_json::Number>,
    email: Option<String>,
    /// Some providers send it as a string; only a JSON `true` counts.
    #[serde(default, deserialize_with = "bool_or_none")]
    email_verified: Option<bool>,
    name: Option<String>,
    preferred_username: Option<String>,
    /// Every other claim (bounded by [`MAX_TOKEN_LEN`]), for the preset rules
    /// (`tid`, `oid`, `hd`) and group or role claims.
    #[serde(flatten)]
    extra: serde_json::Map<String, serde_json::Value>,
}

/// `Some(b)` for a JSON boolean, `None` for anything else (never an error:
/// a malformed `email_verified` only means "not verified").
fn bool_or_none<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<bool>, D::Error> {
    let v = <serde_json::Value as serde::Deserialize>::deserialize(d)?;
    Ok(v.as_bool())
}

/// The claims Checkgate keeps from a valid ID token.
#[derive(Debug, Clone)]
pub(crate) struct IdClaims {
    pub subject: String,
    /// Display only. Never used to find, match or link an account.
    pub email: Option<String>,
    pub name: Option<String>,
    /// The token's other claims, read by [`super::presets::derive`] only.
    pub extra: serde_json::Map<String, serde_json::Value>,
    /// `auth_time`, when the provider sent it (Unix seconds).
    pub auth_time: Option<i64>,
    /// `email_verified` is `true` in the ID token itself (not `/userinfo`).
    /// Just-in-time accounts need it (M4); nothing else reads it.
    pub email_verified: bool,
}

fn seconds(n: &serde_json::Number) -> Option<i64> {
    n.as_i64().or_else(|| {
        n.as_f64()
            .filter(|f| f.is_finite() && f.abs() < 1e15)
            // In range and finite: the conversion cannot truncate meaningfully.
            .map(|f| {
                #[allow(clippy::cast_possible_truncation, reason = "bounded above")]
                let s = f.floor() as i64;
                s
            })
    })
}

/// Printable text for display, cut to `max` bytes.
pub(crate) fn display_text(s: &str, max: usize) -> Option<String> {
    let clean: String = s.chars().filter(|c| !c.is_control()).collect();
    let clean = clean.trim();
    (!clean.is_empty()).then(|| crate::sessions::truncate(clean, max))
}

/// Verifies `token` with `key` and applies every OpenID Connect rule.
pub(crate) fn verify(
    token: &str,
    alg: Algorithm,
    key: &Jwk,
    expected: &Expected<'_>,
) -> Result<IdClaims, TokenError> {
    if !ensure_provider() {
        return Err(TokenError::Provider);
    }
    let skew = u64::try_from(expected.skew.max(0)).unwrap_or(0);
    let mut validation = Validation::new(alg);
    validation.leeway = skew;
    validation.validate_exp = true;
    validation.validate_nbf = true;
    validation.validate_aud = true;
    validation.set_audience(&[expected.client_id]);
    validation.set_issuer(expected.issuers);
    validation.set_required_spec_claims(&["exp", "iss", "aud", "sub"]);
    let data =
        jsonwebtoken::decode::<RawClaims>(token, &key.key, &validation).map_err(|e| {
            match e.kind() {
                ErrorKind::InvalidSignature => TokenError::Signature,
                ErrorKind::InvalidAlgorithm
                | ErrorKind::InvalidAlgorithmName
                | ErrorKind::UnsupportedAlgorithm
                | ErrorKind::MissingAlgorithm => TokenError::Algorithm,
                ErrorKind::ExpiredSignature => TokenError::Expired,
                ErrorKind::ImmatureSignature => TokenError::NotYetValid,
                ErrorKind::InvalidIssuer => TokenError::Issuer,
                ErrorKind::InvalidAudience => TokenError::Audience,
                ErrorKind::Provider(_) => TokenError::Provider,
                _ => TokenError::Malformed,
            }
        })?;
    let c = data.claims;

    // Checked again here, strictly, whatever the library accepted.
    if !expected.issuers.contains(&c.iss) {
        return Err(TokenError::Issuer);
    }
    let single_audience = match &c.aud {
        serde_json::Value::String(a) => a == expected.client_id,
        serde_json::Value::Array(list) => {
            list.len() == 1 && list.first().and_then(|v| v.as_str()) == Some(expected.client_id)
        }
        _ => false,
    };
    if !single_audience {
        return Err(TokenError::Audience);
    }
    if c.azp
        .as_deref()
        .is_some_and(|azp| azp != expected.client_id)
    {
        return Err(TokenError::AuthorizedParty);
    }
    let now = expected.now;
    let skew = expected.skew.max(0);
    let exp = seconds(&c.exp).ok_or(TokenError::Malformed)?;
    if exp <= now.saturating_sub(skew) {
        return Err(TokenError::Expired);
    }
    let iat = c
        .iat
        .as_ref()
        .and_then(seconds)
        .ok_or(TokenError::Malformed)?;
    if iat > now.saturating_add(skew) {
        return Err(TokenError::IssuedInFuture);
    }
    if iat < expected.transaction_started.saturating_sub(skew) {
        return Err(TokenError::IssuedBeforeTransaction);
    }
    if let Some(nbf) = &c.nbf {
        let nbf = seconds(nbf).ok_or(TokenError::Malformed)?;
        if nbf > now.saturating_add(skew) {
            return Err(TokenError::NotYetValid);
        }
    }
    if let Some(after) = expected.authenticated_after {
        let at = c
            .auth_time
            .as_ref()
            .and_then(seconds)
            .ok_or(TokenError::AuthTimeMissing)?;
        if at < after.saturating_sub(skew) || at > now.saturating_add(skew) {
            return Err(TokenError::AuthenticationNotFresh);
        }
    }
    let nonce_ok = c.nonce.as_deref().is_some_and(|n| {
        constant_time_eq::constant_time_eq(n.as_bytes(), expected.nonce.as_bytes())
    });
    if !nonce_ok {
        return Err(TokenError::Nonce);
    }
    if c.sub.is_empty() || c.sub.len() > MAX_SUBJECT_LEN || c.sub.chars().any(char::is_control) {
        return Err(TokenError::Subject);
    }
    Ok(IdClaims {
        subject: c.sub,
        email: c.email.as_deref().and_then(|e| display_text(e, 320)),
        name: c
            .name
            .as_deref()
            .or(c.preferred_username.as_deref())
            .and_then(|n| display_text(n, 200)),
        extra: c.extra,
        auth_time: c.auth_time.as_ref().and_then(seconds),
        email_verified: c.email_verified == Some(true) && c.email.is_some(),
    })
}

/// Test support: sign tokens with ring keys (never used by the server).
#[cfg(test)]
pub(crate) mod testing {
    use super::*;
    use ring::rand::SystemRandom;
    use ring::signature::{EcdsaKeyPair, Ed25519KeyPair, KeyPair as _};

    pub(crate) fn b64(bytes: &[u8]) -> String {
        b64url_text(bytes)
    }

    pub(crate) enum TestKey {
        Ec(EcdsaKeyPair, Algorithm),
        Ed(Ed25519KeyPair),
    }

    impl TestKey {
        pub(crate) fn es256() -> Self {
            let rng = SystemRandom::new();
            let alg = &rsig::ECDSA_P256_SHA256_FIXED_SIGNING;
            let pkcs8 = EcdsaKeyPair::generate_pkcs8(alg, &rng).unwrap();
            Self::Ec(
                EcdsaKeyPair::from_pkcs8(alg, pkcs8.as_ref(), &rng).unwrap(),
                Algorithm::ES256,
            )
        }

        pub(crate) fn es384() -> Self {
            let rng = SystemRandom::new();
            let alg = &rsig::ECDSA_P384_SHA384_FIXED_SIGNING;
            let pkcs8 = EcdsaKeyPair::generate_pkcs8(alg, &rng).unwrap();
            Self::Ec(
                EcdsaKeyPair::from_pkcs8(alg, pkcs8.as_ref(), &rng).unwrap(),
                Algorithm::ES384,
            )
        }

        pub(crate) fn ed25519() -> Self {
            let rng = SystemRandom::new();
            let pkcs8 = Ed25519KeyPair::generate_pkcs8(&rng).unwrap();
            Self::Ed(Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).unwrap())
        }

        pub(crate) fn alg(&self) -> &'static str {
            match self {
                TestKey::Ec(_, a) => alg_name(*a),
                TestKey::Ed(_) => "EdDSA",
            }
        }

        pub(crate) fn jwk(&self, kid: &str) -> serde_json::Value {
            match self {
                TestKey::Ec(k, a) => {
                    let p = k.public_key().as_ref();
                    let len = if *a == Algorithm::ES256 { 32 } else { 48 };
                    serde_json::json!({
                        "kty": "EC", "use": "sig", "kid": kid,
                        "crv": if len == 32 { "P-256" } else { "P-384" },
                        "x": b64(&p[1..=len]), "y": b64(&p[len + 1..]),
                    })
                }
                TestKey::Ed(k) => serde_json::json!({
                    "kty": "OKP", "use": "sig", "kid": kid, "crv": "Ed25519",
                    "x": b64(k.public_key().as_ref()),
                }),
            }
        }

        pub(crate) fn sign(
            &self,
            header: &serde_json::Value,
            claims: &serde_json::Value,
        ) -> String {
            let input = format!(
                "{}.{}",
                b64(header.to_string().as_bytes()),
                b64(claims.to_string().as_bytes())
            );
            let sig = match self {
                TestKey::Ec(k, _) => k
                    .sign(&SystemRandom::new(), input.as_bytes())
                    .unwrap()
                    .as_ref()
                    .to_vec(),
                TestKey::Ed(k) => k.sign(input.as_bytes()).as_ref().to_vec(),
            };
            format!("{input}.{}", b64(&sig))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::testing::{TestKey, b64};
    use super::*;
    use serde_json::json;

    const ISS: &str = "https://idm.example.com/oauth2/openid/checkgate";
    const CLIENT: &str = "checkgate";
    const NONCE: &str = "n-0S6_WzA2Mj";

    fn now() -> i64 {
        jsonwebtoken::get_current_timestamp().try_into().unwrap()
    }

    fn claims() -> serde_json::Value {
        let now = now();
        json!({
            "iss": ISS, "sub": "user-1", "aud": CLIENT, "exp": now + 300,
            "iat": now, "nonce": NONCE, "email": "a@example.com", "name": "Alice",
        })
    }

    fn expected() -> Expected<'static> {
        Expected {
            issuers: Box::leak(vec![ISS.to_string()].into_boxed_slice()),
            client_id: CLIENT,
            nonce: NONCE,
            transaction_started: now() - 5,
            now: now(),
            skew: 0,
            authenticated_after: None,
        }
    }

    fn all() -> Vec<Algorithm> {
        SUPPORTED_ALGS.iter().filter_map(|a| parse_alg(a)).collect()
    }

    fn check(key: &TestKey, kid: &str, token: &str) -> Result<IdClaims, TokenError> {
        let keys = parse_jwks(json!({ "keys": [key.jwk(kid)] }).to_string().as_bytes()).unwrap();
        let (alg, kid) = header_of(token, &all())?;
        let k = select_key(&keys, alg, kid.as_deref())?;
        verify(token, alg, k, &expected())
    }

    fn token(key: &TestKey, kid: &str, claims: &serde_json::Value) -> String {
        key.sign(
            &json!({ "alg": key.alg(), "kid": kid, "typ": "JWT" }),
            claims,
        )
    }

    #[test]
    fn es256_es384_and_ed25519_tokens_verify() {
        for key in [TestKey::es256(), TestKey::es384(), TestKey::ed25519()] {
            let c = check(&key, "k1", &token(&key, "k1", &claims())).unwrap();
            assert_eq!(c.subject, "user-1");
            assert_eq!(c.email.as_deref(), Some("a@example.com"));
        }
    }

    #[test]
    fn signature_and_key_mismatches_are_refused() {
        let a = TestKey::es256();
        let b = TestKey::es256();
        // Signed by another key with the same kid.
        let keys = parse_jwks(json!({ "keys": [b.jwk("k1")] }).to_string().as_bytes()).unwrap();
        let t = token(&a, "k1", &claims());
        let (alg, kid) = header_of(&t, &all()).unwrap();
        let k = select_key(&keys, alg, kid.as_deref()).unwrap();
        assert_eq!(
            verify(&t, alg, k, &expected()).unwrap_err(),
            TokenError::Signature
        );
        // Tampered payload.
        let mut parts: Vec<String> = t.split('.').map(str::to_string).collect();
        let mut c = claims();
        c["sub"] = json!("admin");
        parts[1] = b64(c.to_string().as_bytes());
        assert_eq!(
            check(&a, "k1", &parts.join(".")).unwrap_err(),
            TokenError::Signature
        );
        // ES256 header with an Ed25519 key: no usable key.
        let ed = TestKey::ed25519();
        let keys = parse_jwks(json!({ "keys": [ed.jwk("k1")] }).to_string().as_bytes()).unwrap();
        assert_eq!(
            select_key(&keys, Algorithm::ES256, Some("k1")).err(),
            Some(TokenError::UnknownKey)
        );
    }

    #[test]
    fn unsigned_symmetric_and_disallowed_algorithms_are_refused() {
        let key = TestKey::es256();
        let good = token(&key, "k1", &claims());
        let payload = good.split('.').nth(1).unwrap();
        for alg in ["none", "HS256", "HS512", "RS1", "", "ES512"] {
            let h = b64(json!({ "alg": alg, "kid": "k1" }).to_string().as_bytes());
            let forged = format!("{h}.{payload}.");
            assert_eq!(
                header_of(&forged, &all()).unwrap_err(),
                TokenError::Algorithm,
                "{alg}"
            );
        }
        // Allowed by Checkgate, not by this provider.
        assert_eq!(
            header_of(&good, &[Algorithm::RS256]).unwrap_err(),
            TokenError::Algorithm
        );
        let crit = key.sign(
            &json!({ "alg": "ES256", "kid": "k1", "crit": ["b64"], "b64": false }),
            &claims(),
        );
        assert_eq!(
            header_of(&crit, &all()).unwrap_err(),
            TokenError::CriticalHeader
        );
        for bad in ["", "a.b", "a.b.c.d", "!!.e30.x"] {
            assert_eq!(
                header_of(bad, &all()).unwrap_err(),
                TokenError::Malformed,
                "{bad}"
            );
        }
        assert_eq!(
            header_of(&"a".repeat(MAX_TOKEN_LEN + 1), &all()).unwrap_err(),
            TokenError::Malformed
        );
    }

    #[test]
    fn every_claim_rule_is_enforced() {
        let key = TestKey::es256();
        let now = now();
        let cases: Vec<(&str, serde_json::Value, TokenError)> = vec![
            (
                "iss",
                json!({ "iss": "https://evil.example.com" }),
                TokenError::Issuer,
            ),
            (
                "iss trailing slash",
                json!({ "iss": format!("{ISS}/") }),
                TokenError::Issuer,
            ),
            ("iss array", json!({ "iss": [ISS] }), TokenError::Malformed),
            ("aud", json!({ "aud": "other" }), TokenError::Audience),
            (
                "aud extra",
                json!({ "aud": [CLIENT, "other"] }),
                TokenError::Audience,
            ),
            ("aud number", json!({ "aud": 1 }), TokenError::Malformed),
            (
                "azp",
                json!({ "azp": "other" }),
                TokenError::AuthorizedParty,
            ),
            ("exp", json!({ "exp": now - 1 }), TokenError::Expired),
            (
                "exp string",
                json!({ "exp": "soon" }),
                TokenError::Malformed,
            ),
            (
                "iat future",
                json!({ "iat": now + 30 }),
                TokenError::IssuedInFuture,
            ),
            (
                "iat stale",
                json!({ "iat": now - 3600 }),
                TokenError::IssuedBeforeTransaction,
            ),
            ("iat missing", json!({ "iat": null }), TokenError::Malformed),
            ("nbf", json!({ "nbf": now + 60 }), TokenError::NotYetValid),
            ("nonce", json!({ "nonce": "other" }), TokenError::Nonce),
            ("nonce missing", json!({ "nonce": null }), TokenError::Nonce),
            ("sub empty", json!({ "sub": "" }), TokenError::Subject),
            (
                "sub long",
                json!({ "sub": "x".repeat(256) }),
                TokenError::Subject,
            ),
            (
                "sub control",
                json!({ "sub": "a\u{0}b" }),
                TokenError::Subject,
            ),
            ("sub missing", json!({ "sub": null }), TokenError::Malformed),
        ];
        for (name, patch, want) in cases {
            let mut c = claims();
            for (k, v) in patch.as_object().unwrap() {
                if v.is_null() {
                    c.as_object_mut().unwrap().remove(k);
                } else {
                    c[k] = v.clone();
                }
            }
            let got = check(&key, "k1", &token(&key, "k1", &c));
            assert_eq!(got.err(), Some(want), "{name}");
        }
        // azp equal to the client id and a one-element audience array pass.
        let mut c = claims();
        c["azp"] = json!(CLIENT);
        c["aud"] = json!([CLIENT]);
        assert!(check(&key, "k1", &token(&key, "k1", &c)).is_ok());
    }

    #[test]
    fn issuer_aliases_are_exact_and_extra_claims_are_kept() {
        let key = TestKey::es256();
        let keys = parse_jwks(json!({ "keys": [key.jwk("k1")] }).to_string().as_bytes()).unwrap();
        let bare = ISS.trim_start_matches("https://").to_string();
        let aliases = vec![ISS.to_string(), bare.clone()];
        let run = |c: &serde_json::Value, issuers: &[String]| {
            let t = token(&key, "k1", c);
            let (alg, kid) = header_of(&t, &all()).unwrap();
            verify(
                &t,
                alg,
                select_key(&keys, alg, kid.as_deref()).unwrap(),
                &Expected {
                    issuers,
                    ..expected()
                },
            )
        };
        let mut c = claims();
        c["iss"] = json!(bare);
        c["tid"] = json!("t");
        c["groups"] = json!(["a"]);
        // Only accepted where the preset lists the alias (Google).
        assert_eq!(run(&c, &[ISS.to_string()]).unwrap_err(), TokenError::Issuer);
        let ok = run(&c, &aliases).unwrap();
        assert_eq!(ok.extra.get("tid"), Some(&json!("t")));
        assert_eq!(ok.extra.get("groups"), Some(&json!(["a"])));
        // Registered claims are not duplicated into `extra`.
        assert!(ok.extra.get("sub").is_none() && ok.extra.get("nonce").is_none());
        c["iss"] = json!(format!("{bare}/"));
        assert_eq!(run(&c, &aliases).unwrap_err(), TokenError::Issuer);
    }

    #[test]
    fn linking_requires_a_fresh_authentication() {
        let key = TestKey::es256();
        let keys = parse_jwks(json!({ "keys": [key.jwk("k1")] }).to_string().as_bytes()).unwrap();
        let fresh = Expected {
            authenticated_after: Some(now() - 5),
            ..expected()
        };
        let run = |c: &serde_json::Value| {
            let t = token(&key, "k1", c);
            let (alg, kid) = header_of(&t, &all()).unwrap();
            verify(
                &t,
                alg,
                select_key(&keys, alg, kid.as_deref()).unwrap(),
                &fresh,
            )
        };
        let mut c = claims();
        assert_eq!(run(&c).unwrap_err(), TokenError::AuthTimeMissing, "missing");
        c["auth_time"] = json!(now() - 3600);
        assert_eq!(
            run(&c).unwrap_err(),
            TokenError::AuthenticationNotFresh,
            "stale"
        );
        c["auth_time"] = json!(now() + 3600);
        assert_eq!(
            run(&c).unwrap_err(),
            TokenError::AuthenticationNotFresh,
            "future"
        );
        c["auth_time"] = json!(now());
        assert!(run(&c).is_ok());
    }

    #[test]
    fn key_selection_and_jwks_bounds() {
        let a = TestKey::es256();
        let b = TestKey::es256();
        let both = json!({ "keys": [a.jwk("a"), b.jwk("b")] }).to_string();
        let keys = parse_jwks(both.as_bytes()).unwrap();
        assert!(select_key(&keys, Algorithm::ES256, Some("b")).is_ok());
        assert_eq!(
            select_key(&keys, Algorithm::ES256, Some("c")).err(),
            Some(TokenError::UnknownKey)
        );
        assert_eq!(
            select_key(&keys, Algorithm::ES256, None).err(),
            Some(TokenError::AmbiguousKey)
        );
        // Skipped entries: encryption, symmetric, unknown, wrong lengths.
        let mixed = json!({ "keys": [
            { "kty": "oct", "k": "c2VjcmV0", "kid": "h" },
            { "kty": "EC", "use": "enc", "crv": "P-256", "x": "AA", "y": "AA" },
            { "kty": "EC", "crv": "P-256", "x": b64(&[1; 31]), "y": b64(&[1; 32]) },
            { "kty": "RSA", "n": b64(&[0xff; 128]), "e": "AQAB" },
            { "kty": "AKP", "alg": "ML-DSA-44", "pub": "AA" },
            a.jwk("only"),
        ]})
        .to_string();
        let keys = parse_jwks(mixed.as_bytes()).unwrap();
        assert_eq!(keys.len(), 1);
        assert_eq!(keys[0].kid.as_deref(), Some("only"));
        // A key whose `alg` is HS256 is never usable.
        let mut hs = a.jwk("x");
        hs["alg"] = json!("HS256");
        assert_eq!(
            parse_jwks(json!({ "keys": [hs] }).to_string().as_bytes()).err(),
            Some("no_usable_keys")
        );
        let many: Vec<_> = (0..=MAX_JWKS_ENTRIES)
            .map(|i| a.jwk(&i.to_string()))
            .collect();
        assert_eq!(
            parse_jwks(json!({ "keys": many }).to_string().as_bytes()).err(),
            Some("too_many_keys")
        );
        let fifty: Vec<_> = (0..50).map(|i| a.jwk(&i.to_string())).collect();
        assert_eq!(
            parse_jwks(json!({ "keys": fifty }).to_string().as_bytes())
                .unwrap()
                .len(),
            MAX_KEYS
        );
        assert_eq!(parse_jwks(b"not json").err(), Some("invalid_jwks"));
    }

    #[test]
    fn rsa_tokens_verify_with_ring() {
        // A 2048-bit RSA key generated once for tests (PKCS#8 DER, test-only).
        let der = include_bytes!("../../tests/fixtures/oidc_test_rsa2048.pk8");
        let pair = ring::signature::RsaKeyPair::from_pkcs8(der).unwrap();
        let comps: RsaPublicKeyComponents<Vec<u8>> = pair.public().into();
        let (n, e) = (comps.n, comps.e);
        let jwk = json!({ "kty": "RSA", "kid": "r1", "n": b64(&n), "e": b64(&e) });
        let keys = parse_jwks(json!({ "keys": [jwk] }).to_string().as_bytes()).unwrap();
        for (name, padding) in [
            ("RS256", &rsig::RSA_PKCS1_SHA256 as &dyn rsig::RsaEncoding),
            ("PS256", &rsig::RSA_PSS_SHA256),
            ("RS512", &rsig::RSA_PKCS1_SHA512),
        ] {
            let input = format!(
                "{}.{}",
                b64(json!({ "alg": name, "kid": "r1" }).to_string().as_bytes()),
                b64(claims().to_string().as_bytes())
            );
            let mut sig = vec![0u8; pair.public().modulus_len()];
            pair.sign(
                padding,
                &ring::rand::SystemRandom::new(),
                input.as_bytes(),
                &mut sig,
            )
            .unwrap();
            let t = format!("{input}.{}", b64(&sig));
            let (alg, kid) = header_of(&t, &all()).unwrap();
            let k = select_key(&keys, alg, kid.as_deref()).unwrap();
            assert!(verify(&t, alg, k, &expected()).is_ok(), "{name}");
            // The same signature under another RSA algorithm fails.
            let other = if name == "RS256" { "RS384" } else { "RS256" };
            let swapped = t.replacen(
                t.split('.').next().unwrap(),
                &b64(json!({ "alg": other, "kid": "r1" }).to_string().as_bytes()),
                1,
            );
            let (alg, _) = header_of(&swapped, &all()).unwrap();
            assert_eq!(
                verify(&swapped, alg, k, &expected()).unwrap_err(),
                TokenError::Signature
            );
        }
    }
}

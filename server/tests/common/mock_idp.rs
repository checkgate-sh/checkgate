//! An in-process OpenID Connect provider for the M1b protocol tests.
//!
//! It serves discovery, a JWK set, `/authorize` (auto-approves the current
//! test user and binds the code to the PKCE challenge, nonce, client and
//! redirect URI), `/token` (checks the code once, the verifier, the redirect
//! URI and the client secret) and `/userinfo`. Every claim, header, status
//! and body can be changed by the test through [`Knobs`], and every endpoint
//! counts its hits so a test can assert that no request was made.
//!
//! Private keys exist only in test memory, plus the test-only RSA key in
//! `tests/fixtures/oidc_test_rsa2048.pk8`.

#![allow(dead_code)]

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use axum::extract::{Form, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::Engine as _;
use ring::rand::SystemRandom;
use ring::signature::{self as rsig, EcdsaKeyPair, Ed25519KeyPair, KeyPair as _, RsaKeyPair};
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};

pub const CLIENT_ID: &str = "checkgate";
pub const CLIENT_SECRET: &str = "mock-client-secret-9f8e7d6c";
/// The origin the server under test uses for redirect URIs; the test browser
/// rewrites it to the real server address.
pub const PUBLIC_URL: &str = "http://checkgate.test";

pub fn b64(bytes: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

pub enum Key {
    Es256(EcdsaKeyPair),
    Es384(EcdsaKeyPair),
    Ed(Ed25519KeyPair),
    Rs(RsaKeyPair),
}

impl Key {
    pub fn es256() -> Self {
        let rng = SystemRandom::new();
        let alg = &rsig::ECDSA_P256_SHA256_FIXED_SIGNING;
        let pkcs8 = EcdsaKeyPair::generate_pkcs8(alg, &rng).unwrap();
        Key::Es256(EcdsaKeyPair::from_pkcs8(alg, pkcs8.as_ref(), &rng).unwrap())
    }

    pub fn es384() -> Self {
        let rng = SystemRandom::new();
        let alg = &rsig::ECDSA_P384_SHA384_FIXED_SIGNING;
        let pkcs8 = EcdsaKeyPair::generate_pkcs8(alg, &rng).unwrap();
        Key::Es384(EcdsaKeyPair::from_pkcs8(alg, pkcs8.as_ref(), &rng).unwrap())
    }

    pub fn ed25519() -> Self {
        let pkcs8 = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).unwrap();
        Key::Ed(Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).unwrap())
    }

    pub fn rsa() -> Self {
        let der = include_bytes!("../fixtures/oidc_test_rsa2048.pk8");
        Key::Rs(RsaKeyPair::from_pkcs8(der).unwrap())
    }

    pub fn alg(&self) -> &'static str {
        match self {
            Key::Es256(_) => "ES256",
            Key::Es384(_) => "ES384",
            Key::Ed(_) => "EdDSA",
            Key::Rs(_) => "RS256",
        }
    }

    pub fn jwk(&self, kid: &str) -> Value {
        match self {
            Key::Es256(k) | Key::Es384(k) => {
                let p = k.public_key().as_ref();
                let len = (p.len() - 1) / 2;
                json!({
                    "kty": "EC", "use": "sig", "kid": kid, "alg": self.alg(),
                    "crv": if len == 32 { "P-256" } else { "P-384" },
                    "x": b64(&p[1..=len]), "y": b64(&p[len + 1..]),
                })
            }
            Key::Ed(k) => json!({
                "kty": "OKP", "use": "sig", "kid": kid, "crv": "Ed25519", "alg": "EdDSA",
                "x": b64(k.public_key().as_ref()),
            }),
            Key::Rs(k) => {
                let c: rsig::RsaPublicKeyComponents<Vec<u8>> = k.public().into();
                json!({ "kty": "RSA", "use": "sig", "kid": kid, "alg": "RS256",
                        "n": b64(&c.n), "e": b64(&c.e) })
            }
        }
    }

    pub fn sign(&self, input: &[u8]) -> Vec<u8> {
        let rng = SystemRandom::new();
        match self {
            Key::Es256(k) | Key::Es384(k) => k.sign(&rng, input).unwrap().as_ref().to_vec(),
            Key::Ed(k) => k.sign(input).as_ref().to_vec(),
            Key::Rs(k) => {
                let mut sig = vec![0u8; k.public().modulus_len()];
                k.sign(&rsig::RSA_PKCS1_SHA256, &rng, input, &mut sig)
                    .unwrap();
                sig
            }
        }
    }
}

/// How the ID token is signed.
#[derive(Clone, Debug)]
pub enum Signing {
    /// With the key of this kid (must be in `keys`).
    Kid(String),
    /// With the key of `key_kid`, but naming `header_kid` in the header.
    Mislabelled { key_kid: String, header_kid: String },
    /// `alg: none`, empty signature.
    Unsigned,
    /// HS256 keyed with the client secret.
    Hs256,
}

/// What the test controls.
pub struct Knobs {
    pub sub: String,
    pub email: Option<String>,
    /// Applied to the ID token claims; `null` removes a claim.
    pub claims: serde_json::Map<String, Value>,
    /// Applied to the ID token header; `null` removes a field.
    pub header: serde_json::Map<String, Value>,
    pub signing: Signing,
    /// kids published in the JWK set.
    pub published: Vec<String>,
    /// RFC 9207: advertise and send `iss`.
    pub advertise_iss: bool,
    /// Overrides the `iss` sent with the authorization response.
    pub iss_param: Option<String>,
    pub discovery: serde_json::Map<String, Value>,
    pub discovery_status: u16,
    pub jwks_body: Option<Vec<u8>>,
    pub jwks_max_age: Option<u64>,
    pub token_status: u16,
    pub token_body: Option<Value>,
    pub omit_id_token: bool,
    pub userinfo_sub: Option<String>,
    /// Answer `error=...` from `/authorize` instead of a code.
    pub authorize_error: Option<String>,
    /// Hand out the same code twice (a provider that does not enforce
    /// single use).
    pub reusable_codes: bool,
    pub token_delay_ms: u64,
}

impl Default for Knobs {
    fn default() -> Self {
        Self {
            sub: "alice-sub".into(),
            email: Some("alice@idp.test".into()),
            claims: serde_json::Map::new(),
            header: serde_json::Map::new(),
            signing: Signing::Kid("k1".into()),
            published: vec!["k1".into()],
            advertise_iss: false,
            iss_param: None,
            discovery: serde_json::Map::new(),
            discovery_status: 200,
            jwks_body: None,
            jwks_max_age: None,
            token_status: 200,
            token_body: None,
            omit_id_token: false,
            userinfo_sub: None,
            authorize_error: None,
            reusable_codes: false,
            token_delay_ms: 0,
        }
    }
}

#[derive(Default)]
pub struct Hits {
    pub discovery: AtomicUsize,
    pub jwks: AtomicUsize,
    pub authorize: AtomicUsize,
    pub token: AtomicUsize,
    pub userinfo: AtomicUsize,
}

impl Hits {
    pub fn total(&self) -> usize {
        self.discovery.load(Ordering::SeqCst)
            + self.jwks.load(Ordering::SeqCst)
            + self.authorize.load(Ordering::SeqCst)
            + self.token.load(Ordering::SeqCst)
            + self.userinfo.load(Ordering::SeqCst)
    }
}

struct Grant {
    redirect_uri: String,
    challenge: String,
    nonce: String,
    sub: String,
    used: bool,
}

struct Inner {
    issuer: String,
    knobs: Mutex<Knobs>,
    keys: Mutex<HashMap<String, Key>>,
    grants: Mutex<HashMap<String, Grant>>,
    hits: Hits,
    /// The `id_token` values handed out (for log-redaction checks).
    issued_tokens: Mutex<Vec<String>>,
}

#[derive(Clone)]
pub struct MockIdp {
    inner: Arc<Inner>,
    pub base: String,
    task: Arc<tokio::task::JoinHandle<()>>,
}

impl MockIdp {
    /// Starts a provider whose issuer is `http://127.0.0.1:<port><path>`,
    /// signing with an ES256 key `k1`.
    pub async fn start(path: &str) -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let issuer = format!("{base}{path}");
        let mut keys = HashMap::new();
        keys.insert("k1".to_string(), Key::es256());
        let inner = Arc::new(Inner {
            issuer: issuer.clone(),
            knobs: Mutex::new(Knobs::default()),
            keys: Mutex::new(keys),
            grants: Mutex::new(HashMap::new()),
            hits: Hits::default(),
            issued_tokens: Mutex::new(Vec::new()),
        });
        let prefix = path.trim_end_matches('/').to_string();
        let app = Router::new()
            .route(
                &format!("{prefix}/.well-known/openid-configuration"),
                get(discovery),
            )
            .route("/jwks", get(jwks))
            .route("/authorize", get(authorize))
            .route("/token", post(token))
            .route("/userinfo", get(userinfo))
            .with_state(Arc::clone(&inner));
        let task = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        Self {
            inner,
            base,
            task: Arc::new(task),
        }
    }

    pub fn issuer(&self) -> String {
        self.inner.issuer.clone()
    }

    pub fn hits(&self) -> &Hits {
        &self.inner.hits
    }

    pub fn set(&self, f: impl FnOnce(&mut Knobs)) {
        f(&mut self.inner.knobs.lock().unwrap());
    }

    pub fn reset(&self) {
        *self.inner.knobs.lock().unwrap() = Knobs::default();
    }

    pub fn add_key(&self, kid: &str, key: Key) {
        self.inner.keys.lock().unwrap().insert(kid.to_string(), key);
    }

    pub fn issued_tokens(&self) -> Vec<String> {
        self.inner.issued_tokens.lock().unwrap().clone()
    }

    /// Stops answering (connections are refused).
    pub fn stop(&self) {
        self.task.abort();
    }
}

async fn discovery(State(s): State<Arc<Inner>>) -> Response {
    s.hits.discovery.fetch_add(1, Ordering::SeqCst);
    let k = s.knobs.lock().unwrap();
    if k.discovery_status != 200 {
        return StatusCode::from_u16(k.discovery_status)
            .unwrap()
            .into_response();
    }
    let base = s.issuer.split('/').take(3).collect::<Vec<_>>().join("/");
    let mut doc = json!({
        "issuer": s.issuer,
        "authorization_endpoint": format!("{base}/authorize"),
        "token_endpoint": format!("{base}/token"),
        "jwks_uri": format!("{base}/jwks"),
        "userinfo_endpoint": format!("{base}/userinfo"),
        "response_types_supported": ["code"],
        "subject_types_supported": ["public"],
        "id_token_signing_alg_values_supported": ["ES256", "RS256", "EdDSA"],
        "code_challenge_methods_supported": ["S256"],
        "token_endpoint_auth_methods_supported": ["client_secret_basic", "client_secret_post"],
    });
    if k.advertise_iss {
        doc["authorization_response_iss_parameter_supported"] = json!(true);
    }
    for (key, v) in &k.discovery {
        doc[key] = v.clone();
    }
    Json(doc).into_response()
}

async fn jwks(State(s): State<Arc<Inner>>) -> Response {
    s.hits.jwks.fetch_add(1, Ordering::SeqCst);
    let k = s.knobs.lock().unwrap();
    let mut headers = HeaderMap::new();
    if let Some(age) = k.jwks_max_age {
        headers.insert("cache-control", format!("max-age={age}").parse().unwrap());
    }
    if let Some(body) = &k.jwks_body {
        return (headers, body.clone()).into_response();
    }
    let keys = s.keys.lock().unwrap();
    let list: Vec<Value> = k
        .published
        .iter()
        .filter_map(|kid| keys.get(kid).map(|key| key.jwk(kid)))
        .collect();
    (headers, Json(json!({ "keys": list }))).into_response()
}

async fn authorize(
    State(s): State<Arc<Inner>>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    s.hits.authorize.fetch_add(1, Ordering::SeqCst);
    let k = s.knobs.lock().unwrap();
    let redirect = q.get("redirect_uri").cloned().unwrap_or_default();
    let state = q.get("state").cloned().unwrap_or_default();
    let mut target = reqwest::Url::parse(&redirect).unwrap();
    {
        let mut pairs = target.query_pairs_mut();
        if let Some(err) = &k.authorize_error {
            pairs.append_pair("error", err).append_pair("state", &state);
        } else {
            assert_eq!(q.get("response_type").map(String::as_str), Some("code"));
            assert_eq!(q.get("client_id").map(String::as_str), Some(CLIENT_ID));
            assert_eq!(
                q.get("code_challenge_method").map(String::as_str),
                Some("S256")
            );
            assert!(
                q.get("scope")
                    .is_some_and(|s| s.split(' ').any(|x| x == "openid"))
            );
            let code = b64(&rand_bytes());
            s.grants.lock().unwrap().insert(
                code.clone(),
                Grant {
                    redirect_uri: redirect.clone(),
                    challenge: q.get("code_challenge").cloned().unwrap_or_default(),
                    nonce: q.get("nonce").cloned().unwrap_or_default(),
                    sub: k.sub.clone(),
                    used: false,
                },
            );
            pairs
                .append_pair("code", &code)
                .append_pair("state", &state);
            if let Some(iss) = &k.iss_param {
                pairs.append_pair("iss", iss);
            } else if k.advertise_iss {
                pairs.append_pair("iss", &s.issuer);
            }
        }
    }
    Redirect::to(target.as_str()).into_response()
}

fn rand_bytes() -> [u8; 24] {
    use ring::rand::SecureRandom as _;
    let mut b = [0u8; 24];
    SystemRandom::new().fill(&mut b).unwrap();
    b
}

fn client_ok(headers: &HeaderMap, form: &HashMap<String, String>) -> bool {
    if let Some(auth) = headers.get("authorization").and_then(|v| v.to_str().ok()) {
        let Some(b) = auth.strip_prefix("Basic ") else {
            return false;
        };
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(b)
            .unwrap_or_default();
        let text = String::from_utf8(decoded).unwrap_or_default();
        return text == format!("{CLIENT_ID}:{CLIENT_SECRET}");
    }
    form.get("client_id").map(String::as_str) == Some(CLIENT_ID)
        && form.get("client_secret").map(String::as_str) == Some(CLIENT_SECRET)
}

fn merge(target: &mut Value, patch: &serde_json::Map<String, Value>) {
    for (k, v) in patch {
        if v.is_null() {
            target.as_object_mut().unwrap().remove(k);
        } else {
            target[k] = v.clone();
        }
    }
}

async fn token(
    State(s): State<Arc<Inner>>,
    headers: HeaderMap,
    Form(form): Form<HashMap<String, String>>,
) -> Response {
    s.hits.token.fetch_add(1, Ordering::SeqCst);
    let delay = s.knobs.lock().unwrap().token_delay_ms;
    if delay > 0 {
        tokio::time::sleep(std::time::Duration::from_millis(delay)).await;
    }
    let k = s.knobs.lock().unwrap();
    let bad = |e: &str| (StatusCode::BAD_REQUEST, Json(json!({ "error": e }))).into_response();
    if !client_ok(&headers, &form) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "error": "invalid_client" })),
        )
            .into_response();
    }
    let code = form.get("code").cloned().unwrap_or_default();
    let (nonce, sub) = {
        let mut grants = s.grants.lock().unwrap();
        let Some(grant) = grants.get_mut(&code) else {
            return bad("invalid_grant");
        };
        if grant.used && !k.reusable_codes {
            return bad("invalid_grant");
        }
        if form.get("redirect_uri") != Some(&grant.redirect_uri) {
            return bad("invalid_grant");
        }
        let verifier = form.get("code_verifier").cloned().unwrap_or_default();
        if b64(&Sha256::digest(verifier.as_bytes())) != grant.challenge {
            return bad("invalid_grant");
        }
        grant.used = true;
        (grant.nonce.clone(), grant.sub.clone())
    };
    if k.token_status != 200 {
        return (
            StatusCode::from_u16(k.token_status).unwrap(),
            Json(json!({ "error": "server_error" })),
        )
            .into_response();
    }
    if let Some(body) = &k.token_body {
        return Json(body.clone()).into_response();
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let mut claims = json!({
        "iss": s.issuer, "sub": sub, "aud": CLIENT_ID, "exp": now + 300, "iat": now,
        "nonce": nonce, "name": "Alice Example", "auth_time": now,
    });
    if let Some(email) = &k.email {
        claims["email"] = json!(email);
        claims["email_verified"] = json!(true);
    }
    merge(&mut claims, &k.claims);
    let keys = s.keys.lock().unwrap();
    let (alg, kid, signer): (&str, Option<String>, Option<&Key>) = match &k.signing {
        Signing::Kid(kid) => {
            let key = keys.get(kid).expect("signing key");
            (key.alg(), Some(kid.clone()), Some(key))
        }
        Signing::Mislabelled {
            key_kid,
            header_kid,
        } => {
            let key = keys.get(key_kid).expect("signing key");
            (key.alg(), Some(header_kid.clone()), Some(key))
        }
        Signing::Unsigned => ("none", None, None),
        Signing::Hs256 => ("HS256", Some("k1".into()), None),
    };
    let mut header = json!({ "alg": alg, "typ": "JWT" });
    if let Some(kid) = kid {
        header["kid"] = json!(kid);
    }
    merge(&mut header, &k.header);
    let input = format!(
        "{}.{}",
        b64(header.to_string().as_bytes()),
        b64(claims.to_string().as_bytes())
    );
    let sig = match (&k.signing, signer) {
        (Signing::Hs256, _) => {
            let key = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, CLIENT_SECRET.as_bytes());
            b64(ring::hmac::sign(&key, input.as_bytes()).as_ref())
        }
        (_, Some(key)) => b64(&key.sign(input.as_bytes())),
        _ => String::new(),
    };
    let id_token = format!("{input}.{sig}");
    s.issued_tokens.lock().unwrap().push(id_token.clone());
    let mut body =
        json!({ "access_token": "mock-access-token", "token_type": "Bearer", "expires_in": 300 });
    if !k.omit_id_token {
        body["id_token"] = json!(id_token);
    }
    Json(body).into_response()
}

async fn userinfo(State(s): State<Arc<Inner>>, headers: HeaderMap) -> Response {
    s.hits.userinfo.fetch_add(1, Ordering::SeqCst);
    if headers.get("authorization").and_then(|v| v.to_str().ok())
        != Some("Bearer mock-access-token")
    {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let k = s.knobs.lock().unwrap();
    let sub = k.userinfo_sub.clone().unwrap_or_else(|| k.sub.clone());
    Json(json!({ "sub": sub, "email": "alice@userinfo.test", "name": "Alice U" })).into_response()
}

/// A browser: keeps cookies, never follows redirects on its own.
pub fn browser() -> reqwest::Client {
    reqwest::Client::builder()
        .cookie_store(true)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap()
}

fn location(r: &reqwest::Response) -> String {
    r.headers()
        .get("location")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_string()
}

/// Where a sign-in or link ended.
#[derive(Debug, Clone)]
pub struct Landing {
    /// The final `Location` (a dashboard path).
    pub location: String,
    /// The callback URL the provider sent the browser to (for replays).
    pub callback: String,
}

impl Landing {
    pub fn error(&self) -> Option<String> {
        let url = reqwest::Url::parse(&format!("http://x{}", self.location)).ok()?;
        url.query_pairs()
            .find(|(k, _)| k == "sso_error")
            .map(|(_, v)| v.into_owned())
    }
}

/// Follows an authorization URL through the provider and back to the
/// server's callback.
pub async fn finish(browser: &reqwest::Client, server_base: &str, authorize_url: &str) -> Landing {
    let r = browser.get(authorize_url).send().await.unwrap();
    assert!(r.status().is_redirection(), "authorize: {}", r.status());
    let callback = location(&r).replacen(PUBLIC_URL, server_base, 1);
    assert!(callback.starts_with(server_base), "callback {callback}");
    let r = browser.get(&callback).send().await.unwrap();
    assert_eq!(r.status(), 303, "callback status");
    Landing {
        location: location(&r),
        callback,
    }
}

/// `GET /api/auth/oidc/{slug}/start`, then [`finish`].
pub async fn sign_in(browser: &reqwest::Client, server_base: &str, slug: &str) -> Landing {
    let r = browser
        .get(format!(
            "{server_base}/api/auth/oidc/{slug}/start?return_to=/flags"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 303, "start");
    let to = location(&r);
    if to.starts_with('/') {
        // Refused before reaching the provider.
        return Landing {
            location: to,
            callback: String::new(),
        };
    }
    finish(browser, server_base, &to).await
}

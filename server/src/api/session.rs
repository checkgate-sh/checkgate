use argon2::{
    Argon2,
    password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString, rand_core::OsRng},
};
use axum::{
    Json, Router,
    extract::State,
    http::{HeaderMap, StatusCode},
    routing::{get, post},
};
use axum_extra::extract::cookie::PrivateCookieJar;
use serde::{Deserialize, Serialize};
use sqlx::Row;
use tracing::{error, info, warn};

use crate::audit_events::{self as audit, Action, Outcome};
use crate::client_ip::ClientIp;
use crate::sessions::{self, AuthMethod, ClientInfo, RevokeReason};
use crate::setup;
use crate::state::AppState;

// ---------------------------------------------------------------------------
// Lockout policy
// ---------------------------------------------------------------------------

/// Lockout window in minutes. After this window attempts are forgotten.
const WINDOW_MINUTES: i64 = 10;
/// How long (minutes) a client (or the account) stays locked after reaching
/// its limit, counted from the oldest failure in the window.
const LOCKOUT_MINUTES: i64 = 15;

/// Failed-login limits per window (see `docs/self-hosting.md`, "Login lockout").
///
/// - **Per client** (`LOGIN_MAX_FAILURES_PER_CLIENT`, default 5): failures for
///   one email from one client address. Reaching it locks that client out of
///   that account; other clients are unaffected. The client address is the
///   one `TRUSTED_PROXIES` resolves (the TCP peer without it), so behind a
///   proxy that is not trusted every client shares one address and this is
///   the per-account limit of 0.2.0.
/// - **Per account** (`LOGIN_MAX_FAILURES_PER_ACCOUNT`, default 50): failures
///   for one email from all clients together, which bounds the passwords
///   anyone can test against an account per window however many addresses
///   they use. Reaching it locks the account for everyone — the remaining
///   denial-of-service trade-off: an attacker with enough addresses can still
///   lock a legitimate user out, just no longer from a single client.
///
/// Both are checked by the same insert-then-count step, so concurrent
/// attempts cannot exceed either.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LoginPolicy {
    pub per_client: i64,
    pub per_account: i64,
}

impl Default for LoginPolicy {
    fn default() -> Self {
        Self {
            per_client: 5,
            per_account: 50,
        }
    }
}

static LOGIN_POLICY: std::sync::OnceLock<LoginPolicy> = std::sync::OnceLock::new();

impl LoginPolicy {
    /// Reads and validates the policy; call once at startup.
    pub fn init_from_env() -> Result<Self, String> {
        let policy = Self::from_lookup(|n| std::env::var(n).ok())?;
        Ok(*LOGIN_POLICY.get_or_init(|| policy))
    }

    fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Result<Self, String> {
        let defaults = Self::default();
        let read = |name: &str, default: i64| -> Result<i64, String> {
            match lookup(name) {
                None => Ok(default),
                Some(v) => match v.trim().parse::<i64>() {
                    Ok(n) if (1..=10_000).contains(&n) => Ok(n),
                    _ => Err(format!(
                        "{name} must be an integer from 1 to 10000, got {v:?}"
                    )),
                },
            }
        };
        let per_client = read("LOGIN_MAX_FAILURES_PER_CLIENT", defaults.per_client)?;
        let per_account = read("LOGIN_MAX_FAILURES_PER_ACCOUNT", defaults.per_account)?;
        if per_account < per_client {
            return Err(format!(
                "LOGIN_MAX_FAILURES_PER_ACCOUNT ({per_account}) must be at least \
                 LOGIN_MAX_FAILURES_PER_CLIENT ({per_client})"
            ));
        }
        Ok(Self {
            per_client,
            per_account,
        })
    }

    fn current() -> Self {
        LOGIN_POLICY.get().copied().unwrap_or_default()
    }
}

/// Failures in the window for one email: from this client, and in total.
#[derive(Clone, Copy, Debug, Default)]
struct AttemptCounts {
    client: i64,
    account: i64,
}

impl AttemptCounts {
    fn locked(self, policy: LoginPolicy) -> bool {
        self.client >= policy.per_client || self.account >= policy.per_account
    }

    fn within(self, policy: LoginPolicy) -> bool {
        self.client <= policy.per_client && self.account <= policy.per_account
    }
}

const COUNT_ATTEMPTS_SQL: &str = "SELECT COUNT(*) FILTER (WHERE ip = $3), COUNT(*) FROM login_attempts \
     WHERE email = $1 AND attempted_at > NOW() - ($2 || ' minutes')::interval";

async fn count_attempts(
    state: &AppState,
    email: &str,
    ip: &str,
) -> Result<AttemptCounts, sqlx::Error> {
    let (client, account): (i64, i64) = sqlx::query_as(COUNT_ATTEMPTS_SQL)
        .bind(email)
        .bind(WINDOW_MINUTES)
        .bind(ip)
        .fetch_one(&state.db)
        .await?;
    Ok(AttemptCounts { client, account })
}

// ---------------------------------------------------------------------------
// Shared types
// ---------------------------------------------------------------------------

/// Shape returned by `/api/auth/login`, `/api/auth/me`, and `/api/setup/complete`.
#[derive(Serialize)]
pub struct UserInfo {
    /// The account's id (v0.3.0 M7: the dashboard recognises the signed-in
    /// person's own requests and memberships by it, not by email).
    pub user_id: i64,
    pub email: String,
    pub name: String,
    pub role: String,
    pub workspace_name: String,
    pub is_setup_complete: bool,
}

/// Body expected by `POST /api/auth/login`.
#[derive(Deserialize)]
pub struct LoginRequest {
    pub email: String,
    pub password: String,
}

/// Body for the first-run `POST /api/setup/complete`.
#[derive(Deserialize)]
pub struct SetupRequest {
    pub workspace_name: String,
    /// Name for the first project (e.g. "My App"). The migration seeds a
    /// "Default Project" placeholder; setup renames it to this value.
    #[serde(default = "default_project_name")]
    pub project_name: String,
    pub name: String,
    pub email: String,
    pub password: String,
}

fn default_project_name() -> String {
    "Default Project".into()
}

/// Error body returned on lockout so the UI can show a meaningful message.
#[derive(Serialize)]
#[allow(dead_code)]
struct LockoutError {
    error: &'static str,
    retry_after_seconds: i64,
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn internal_json() -> (StatusCode, Json<serde_json::Value>) {
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(serde_json::json!({ "error": "Internal error." })),
    )
}

/// What failed-sign-in log lines say about the typed address (S-13): a
/// short SHA-256 prefix, never the text. People sometimes type a password
/// into the address field, and the text is attacker-controlled (log
/// forging). The prefix still lets an operator correlate repeated attempts
/// with `printf %s "$email" | sha256sum`.
pub(crate) fn login_hint(email: &str) -> String {
    use sha2::{Digest as _, Sha256};
    Sha256::digest(email.as_bytes())
        .iter()
        .take(4)
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// A sign-in attempt that changed nothing, for the audit log. The attempted
/// address is recorded as the target (it may name no account).
///
/// The typed address is **never** stored: it is attacker-chosen, and people
/// sometimes type a password into it. The target is the account it names,
/// if any; otherwise the event records only that no account matched.
async fn audit_attempt(
    state: &AppState,
    client: &ClientInfo,
    outcome: Outcome,
    email: &str,
    reason: &'static str,
) {
    let target: Option<i64> = sqlx::query_scalar("SELECT id FROM users WHERE email = $1")
        .bind(email)
        .fetch_optional(&state.db)
        .await
        .unwrap_or_else(|e| {
            warn!(error = %e, "Could not resolve the account of a failed sign-in");
            None
        });
    let actor = audit::Actor {
        user_id: None,
        display: None,
        auth_method: Some(AuthMethod::Password.as_str()),
        credential_id: None,
    };
    audit::record_attempt(
        &state.db,
        audit::Event {
            action: Action::Login,
            outcome,
            actor: &actor,
            client,
            target_type: Some("user"),
            target_id: target.map(|id| id.to_string()),
            details: Some(serde_json::json!({
                "reason": reason,
                "account": if target.is_some() { "existing" } else { "unknown" },
            })),
        },
    )
    .await;
}

/// Why a sign-in that passed the password check still gets no session.
#[derive(Debug)]
pub(crate) enum StartError {
    Db(sqlx::Error),
    /// The account was disabled meanwhile.
    Disabled,
    /// The account was deleted, or its password changed, meanwhile.
    Changed,
}

impl From<sqlx::Error> for StartError {
    fn from(e: sqlx::Error) -> Self {
        StartError::Db(e)
    }
}

/// Starts a session for `user_id` and records the sign-in, in one
/// transaction. The session the browser already had (`replaces`, the hash
/// its cookie names) is revoked: a sign-in always gets a new id, never one
/// set before it (fixation).
///
/// The account row is re-read `FOR SHARE` first. The password was checked
/// before this transaction (Argon2 can wait in a queue), so a password
/// change or a disable may have committed since: the sign-in is refused
/// unless the account is still enabled and, for a password sign-in, still
/// has `verified_hash`. The lock also orders this sign-in against such a
/// change that has not committed yet: the change waits, and then revokes
/// the session this transaction creates.
#[allow(
    clippy::too_many_arguments,
    reason = "one call site per sign-in kind; a struct would only rename the arguments"
)]
pub(crate) async fn start_session(
    conn: &mut sqlx::PgConnection,
    state: &AppState,
    replaces: Option<&[u8]>,
    user_id: i64,
    email: &str,
    method: AuthMethod,
    action: Action,
    client: &ClientInfo,
    verified_hash: Option<&str>,
    details: Option<serde_json::Value>,
) -> Result<sessions::NewSession, StartError> {
    let current: Option<(Option<String>, bool)> = sqlx::query_as(
        "SELECT password_hash, disabled_at IS NOT NULL FROM users WHERE id = $1 FOR SHARE",
    )
    .bind(user_id)
    .fetch_optional(&mut *conn)
    .await?;
    match current {
        None => return Err(StartError::Changed),
        Some((_, true)) => return Err(StartError::Disabled),
        Some((hash, false)) => {
            if verified_hash.is_some_and(|v| hash.as_deref() != Some(v)) {
                return Err(StartError::Changed);
            }
        }
    }
    if let Some(hash) = replaces {
        sessions::revoke_by_hash(conn, hash, RevokeReason::Replaced).await?;
    }
    let session = sessions::create(conn, &state.sessions, user_id, method, client).await?;
    let actor = audit::Actor {
        user_id: Some(user_id),
        display: Some(email.to_string()),
        auth_method: Some(method.as_str()),
        credential_id: Some(session.id),
    };
    audit::record(
        conn,
        audit::Event {
            action,
            outcome: Outcome::Success,
            actor: &actor,
            client,
            target_type: Some("user"),
            target_id: Some(user_id.to_string()),
            details,
        },
    )
    .await?;
    Ok(session)
}

/// The browser's cookies after a sign-in: the new session, and no legacy one.
fn signed_in(state: &AppState, jar: PrivateCookieJar, token: String) -> PrivateCookieJar {
    state.sessions.clear(jar).add(state.sessions.cookie(token))
}

/// Runs `f` (an Argon2 hash or verification) on the blocking pool, at most one
/// per CPU at a time.
///
/// Argon2 is deliberately expensive: about 19 MiB and tens of milliseconds per
/// call in a release build. It used to run inline on a Tokio worker thread, so
/// a burst of logins — an unauthenticated endpoint — could occupy every worker
/// and stall all SSE streams and requests on the instance, including the
/// transactions that other requests were waiting on. On the blocking pool the
/// async workers stay free; the permit bounds the CPU spent on hashing to the
/// machine's parallelism, and further callers wait their turn.
async fn run_argon2<T: Send + 'static>(
    f: impl FnOnce() -> T + Send + 'static,
) -> Result<T, StatusCode> {
    static PERMITS: std::sync::OnceLock<tokio::sync::Semaphore> = std::sync::OnceLock::new();
    let permits = PERMITS.get_or_init(|| {
        tokio::sync::Semaphore::new(
            std::thread::available_parallelism().map_or(2, std::num::NonZeroUsize::get),
        )
    });
    let _permit = permits
        .acquire()
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    tokio::task::spawn_blocking(f).await.map_err(|e| {
        error!(error = %e, "Password hashing task failed");
        StatusCode::INTERNAL_SERVER_ERROR
    })
}

pub(crate) async fn hash_password(password: &str) -> Result<String, StatusCode> {
    let password = password.to_owned();
    run_argon2(move || {
        let salt = SaltString::generate(&mut OsRng);
        Argon2::default()
            .hash_password(password.as_bytes(), &salt)
            .map(|h| h.to_string())
    })
    .await?
    .map_err(|e| {
        error!(error = %e, "Failed to hash password");
        StatusCode::INTERNAL_SERVER_ERROR
    })
}

/// Dummy Argon2id hash used when no real hash is available, so that the "user
/// not found" and "wrong password" paths take the same time. Generated with
/// default Argon2id parameters over an empty input; always fails verification.
pub(crate) const DUMMY_HASH: &str = "$argon2id$v=19$m=19456,t=2,p=1$c29tZXNhbHRzb21lc2FsdA$AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";

pub(crate) async fn verify_password(password: &str, hash: &str) -> bool {
    let (password, hash) = (password.to_owned(), hash.to_owned());
    run_argon2(move || {
        PasswordHash::new(&hash).is_ok_and(|parsed| {
            Argon2::default()
                .verify_password(password.as_bytes(), &parsed)
                .is_ok()
        })
    })
    .await
    .unwrap_or(false)
}

async fn get_workspace_name(state: &AppState) -> String {
    sqlx::query_scalar::<_, String>("SELECT value FROM settings WHERE key = 'workspace_name'")
        .fetch_optional(&state.db)
        .await
        .ok()
        .flatten()
        .unwrap_or_default()
}

async fn get_is_setup_complete(state: &AppState) -> bool {
    setup::is_setup_complete(&state.db).await.unwrap_or(false)
}

// ---------------------------------------------------------------------------
// Lockout helpers
// ---------------------------------------------------------------------------

/// Returns `Some(retry_after_seconds)` if this client is locked out of the
/// account (or the whole account is locked), `None` if the attempt may
/// proceed.
#[allow(
    clippy::arithmetic_side_effects,
    reason = "`oldest` is a timestamp read back from a NOW()-bounded window, so adding 15 minutes cannot approach the year-9999 overflow point"
)]
pub(crate) async fn check_lockout(
    state: &AppState,
    email: &str,
    ip: &str,
) -> Result<Option<i64>, StatusCode> {
    let policy = LoginPolicy::current();
    let counts = count_attempts(state, email, ip).await.map_err(|e| {
        error!(error = %e, "DB error checking login attempts");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;
    if !counts.locked(policy) {
        return Ok(None);
    }

    // Locked — until the oldest failure of the exhausted scope leaves the
    // window plus the lockout (the later one if both are exhausted).
    let account_locked = counts.account >= policy.per_account;
    let oldest_in_window: Option<time::OffsetDateTime> = sqlx::query_scalar(
        "SELECT attempted_at FROM login_attempts \
         WHERE email = $1 AND attempted_at > NOW() - ($2 || ' minutes')::interval \
           AND ($4 OR ip = $3) \
         ORDER BY attempted_at ASC LIMIT 1",
    )
    .bind(email)
    .bind(WINDOW_MINUTES)
    .bind(ip)
    .bind(account_locked)
    .fetch_optional(&state.db)
    .await
    .map_err(|e| {
        error!(error = %e, "DB error fetching oldest attempt");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;

    let retry_after = if let Some(oldest) = oldest_in_window {
        let unlock_at = oldest + time::Duration::minutes(LOCKOUT_MINUTES);
        let now = time::OffsetDateTime::now_utc();
        (unlock_at - now).whole_seconds().max(1)
    } else {
        LOCKOUT_MINUTES * 60
    };

    Ok(Some(retry_after))
}

/// Records this attempt before its password is checked and reports whether
/// it is within the limit.
///
/// Checking the count and recording a failure as separate steps let any
/// number of concurrent attempts pass the check before the first failure was
/// recorded, so a burst could test far more than `MAX_ATTEMPTS` passwords.
/// Now each attempt inserts its row first and then counts: the k-th row to
/// commit sees at least k rows — in its client's count and in the account's —
/// so at most `LOGIN_MAX_FAILURES_PER_CLIENT` attempts per client and
/// `LOGIN_MAX_FAILURES_PER_ACCOUNT` per account reach the password check per
/// window. The row stays as the failure record if the password is wrong (or
/// the attempt is refused), and is cleared with the client's others on
/// success.
pub(crate) async fn reserve_attempt(
    state: &AppState,
    email: &str,
    ip: &str,
) -> Result<bool, StatusCode> {
    sqlx::query("INSERT INTO login_attempts (email, ip) VALUES ($1, $2)")
        .bind(email)
        .bind(ip)
        .execute(&state.db)
        .await
        .map_err(|e| {
            error!(error = %e, "Failed to record login attempt");
            StatusCode::INTERNAL_SERVER_ERROR
        })?;
    let counts = count_attempts(state, email, ip).await.map_err(|e| {
        error!(error = %e, "DB error checking login attempts");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;
    Ok(counts.within(LoginPolicy::current()))
}

/// Purges attempt rows older than twice the window.
pub(crate) async fn prune_attempts(state: &AppState) {
    // Best-effort cleanup: delete rows older than the lockout window to keep
    // the table from growing unbounded.
    let _ = sqlx::query(
        "DELETE FROM login_attempts \
         WHERE attempted_at < NOW() - ($1 || ' minutes')::interval",
    )
    .bind(WINDOW_MINUTES * 2)
    .execute(&state.db)
    .await;
}

/// Clears this client's failed attempts for the email on a successful login.
/// Other clients' failures stay: a successful login elsewhere must not hand
/// an attacker a fresh allowance, and they still count toward the account
/// limit until they leave the window.
pub(crate) async fn clear_attempts(state: &AppState, email: &str, ip: &str) {
    let _ = sqlx::query("DELETE FROM login_attempts WHERE email = $1 AND ip = $2")
        .bind(email)
        .bind(ip)
        .execute(&state.db)
        .await;
}

// ---------------------------------------------------------------------------
// Handlers
// ---------------------------------------------------------------------------

/// Validate email + password, enforce lockout, issue session cookie.
#[allow(
    clippy::arithmetic_side_effects,
    reason = "the policy limits and `failures` are i64 bounded by 10 000 and the window's row count; a negative difference is clamped by .max(0) rather than underflowing"
)]
pub async fn login(
    State(state): State<AppState>,
    ClientIp(client_ip): ClientIp,
    headers: HeaderMap,
    jar: PrivateCookieJar,
    Json(req): Json<LoginRequest>,
) -> Result<(PrivateCookieJar, Json<UserInfo>), (StatusCode, Json<serde_json::Value>)> {
    let client = ClientInfo::from_parts(Some(client_ip), &headers);
    let email = req.email.trim().to_lowercase();
    // Failures are counted per client the way the rate limiter counts
    // requests: an IPv6 client usually controls a whole /64, so keying the
    // full address would give one host 2^64 "clients" (and so the whole
    // per-account ceiling) instead of one per-client allowance.
    let ip = crate::rate_limit::rate_key(client_ip).to_string();

    if email.is_empty() || req.password.is_empty() {
        return Err((
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(serde_json::json!({ "error": "Email and password are required." })),
        ));
    }

    // ── Lockout check (before DB user lookup to avoid user enumeration) ───────
    let lockout = check_lockout(&state, &email, &ip)
        .await
        .map_err(|s| (s, Json(serde_json::json!({ "error": "Internal error." }))))?;

    if let Some(retry_after) = lockout {
        warn!(
            account = %login_hint(&email),
            ip = %ip,
            retry_after_seconds = retry_after,
            "Login blocked: account locked out"
        );
        audit_attempt(&state, &client, Outcome::Denied, &email, "locked_out").await;
        return Err((
            StatusCode::TOO_MANY_REQUESTS,
            Json(serde_json::json!({
                "error": "Too many failed attempts. Account temporarily locked.",
                "retry_after_seconds": retry_after
            })),
        ));
    }

    // ── Reserve the attempt (see `reserve_attempt`) ───────────────────────────
    let within_limit = reserve_attempt(&state, &email, &ip)
        .await
        .map_err(|s| (s, Json(serde_json::json!({ "error": "Internal error." }))))?;
    if !within_limit {
        let retry_after = check_lockout(&state, &email, &ip)
            .await
            .ok()
            .flatten()
            .unwrap_or(LOCKOUT_MINUTES * 60);
        warn!(
            account = %login_hint(&email),
            ip = %ip,
            retry_after_seconds = retry_after,
            "Login blocked: account locked out"
        );
        audit_attempt(&state, &client, Outcome::Denied, &email, "locked_out").await;
        return Err((
            StatusCode::TOO_MANY_REQUESTS,
            Json(serde_json::json!({
                "error": "Too many failed attempts. Account temporarily locked.",
                "retry_after_seconds": retry_after
            })),
        ));
    }

    // ── User lookup ───────────────────────────────────────────────────────────
    let row = sqlx::query(
        "SELECT id, name, role, password_hash, disabled_at IS NOT NULL AS disabled \
         FROM users WHERE email = $1",
    )
    .bind(&email)
    .fetch_optional(&state.db)
    .await
    .map_err(|e| {
        error!(error = %e, "DB error during login user lookup");
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": "Internal error." })),
        )
    })?;

    // ── Credential validation ─────────────────────────────────────────────────
    // Always call verify_password — even when the user doesn't exist or has no
    // password hash — so that "user not found" and "wrong password" take the same
    // time and cannot be distinguished by a timing side-channel.
    let verified_hash: Option<String> = match &row {
        None => {
            verify_password(&req.password, DUMMY_HASH).await;
            None
        }
        Some(r) => {
            let hash: Option<String> = r.get("password_hash");
            match hash {
                None => {
                    verify_password(&req.password, DUMMY_HASH).await;
                    None
                }
                Some(h) => verify_password(&req.password, &h).await.then_some(h),
            }
        }
    };
    let auth_ok = verified_hash.is_some();

    if !auth_ok {
        // The reserved row is the failure record, whether or not the user
        // exists.
        prune_attempts(&state).await;

        // Re-count to tell this client how many attempts it has left. Only
        // its own failures are reported: other clients' activity on the
        // account is not disclosed (reaching the account limit answers 429
        // like any lockout).
        let policy = LoginPolicy::current();
        let counts = count_attempts(&state, &email, &ip)
            .await
            .unwrap_or_default();
        let failures = counts.client;
        let remaining = if counts.account >= policy.per_account {
            0
        } else {
            (policy.per_client - failures).max(0)
        };

        warn!(
            account = %login_hint(&email),
            ip = %ip,
            failures = failures,
            remaining_attempts = remaining,
            "Login failed: invalid credentials"
        );
        audit_attempt(
            &state,
            &client,
            Outcome::Failure,
            &email,
            "invalid_credentials",
        )
        .await;

        if remaining == 0 {
            return Err((
                StatusCode::TOO_MANY_REQUESTS,
                Json(serde_json::json!({
                    "error": "Too many failed attempts. Account locked for 15 minutes.",
                    "retry_after_seconds": LOCKOUT_MINUTES * 60
                })),
            ));
        }

        return Err((
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({
                "error": "Incorrect email or password.",
                "attempts_remaining": remaining
            })),
        ));
    }

    // ── Success ───────────────────────────────────────────────────────────────
    // `auth_ok` can only be true in the `Some(r)` arm above, so this always
    // binds. Written as a `let ... else` rather than an `unwrap` so that a future
    // change to the matching above degrades to a 500 instead of panicking the
    // request handler.
    let Some(row) = row else {
        error!(account = %login_hint(&email), "auth_ok with no user row — unreachable");
        return Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": "Internal error." })),
        ));
    };
    let user_id: i64 = row.get("id");
    let name: String = row.get("name");
    let role: String = row.get("role");

    // Checked only after the password, so it reveals nothing to someone who
    // does not know it. The reserved attempt stays as a failure record.
    if row.get::<bool, _>("disabled") {
        warn!(user_id, ip = %ip, "Login refused: account disabled");
        audit_attempt(&state, &client, Outcome::Denied, &email, "account_disabled").await;
        return Err((
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({
                "error": "This account is disabled. Ask a workspace administrator to reactivate it."
            })),
        ));
    }

    // Clear failure history on successful login.
    clear_attempts(&state, &email, &ip).await;

    let mut tx = state.db.begin().await.map_err(|e| {
        error!(error = %e, "Failed to begin login transaction");
        internal_json()
    })?;
    // Single sign-on enforcement (M2), decided under a share lock on the
    // policy row: a concurrent "require SSO" waits for this sign-in and then
    // revokes the session it creates, or commits first and is seen here.
    let password_rule = crate::identity::policy::password_sign_in(&mut tx, &state, user_id)
        .await
        .map_err(|e| {
            error!(error = %e, "Failed to read the sign-in policy");
            internal_json()
        })?;
    let (details, method) = match password_rule {
        crate::identity::policy::PasswordRule::Allowed => (None, AuthMethod::Password),
        crate::identity::policy::PasswordRule::Recovery => (
            Some(serde_json::json!({ "recovery_override": true })),
            AuthMethod::BreakGlass,
        ),
        crate::identity::policy::PasswordRule::SsoRequired => {
            drop(tx);
            warn!(
                user_id,
                "Password sign-in refused: single sign-on is required"
            );
            audit_attempt(&state, &client, Outcome::Denied, &email, "sso_required").await;
            return Err((
                StatusCode::FORBIDDEN,
                Json(serde_json::json!({
                    "error": "This workspace requires single sign-on. Use your organization's sign-in button.",
                    "code": "sso_required"
                })),
            ));
        }
    };
    let replaces = sessions::presented_hash(&state.sessions, &jar);
    let session = start_session(
        &mut tx,
        &state,
        replaces.as_deref(),
        user_id,
        &email,
        method,
        Action::Login,
        &client,
        verified_hash.as_deref(),
        details,
    )
    .await
    .map_err(|e| match e {
        StartError::Disabled => (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({
                "error": "This account is disabled. Ask a workspace administrator to reactivate it."
            })),
        ),
        StartError::Changed => (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({ "error": "Incorrect email or password." })),
        ),
        StartError::Db(e) => {
            error!(error = %e, "Failed to create session");
            internal_json()
        }
    })?;
    tx.commit().await.map_err(|e| {
        error!(error = %e, "Failed to commit login");
        internal_json()
    })?;

    let workspace_name = get_workspace_name(&state).await;
    let is_setup_complete = get_is_setup_complete(&state).await;

    info!(user_id, session_id = session.id, role = %role, ip = %ip, "Session created");

    Ok((
        state
            .sessions
            .clear(jar)
            .add(state.sessions.cookie_for(method, session.token)),
        Json(UserInfo {
            user_id,
            email,
            name,
            role,
            workspace_name,
            is_setup_complete,
        }),
    ))
}

/// Ends the session server-side (on every instance at its next request) and
/// clears the cookies. A legacy cookie is converted first, so its row is what
/// is revoked and the cookie stays refused. `204`, also without a valid
/// session. The cookies are cleared even when the database cannot record the
/// revocation; that case answers `503`, so the caller knows the session may
/// still be valid elsewhere.
pub async fn logout(
    State(state): State<AppState>,
    ClientIp(client_ip): ClientIp,
    headers: HeaderMap,
    jar: PrivateCookieJar,
) -> (PrivateCookieJar, StatusCode) {
    let client = ClientInfo::from_parts(Some(client_ip), &headers);
    let status = match end_session(&state, &jar, &client).await {
        Ok(()) => StatusCode::NO_CONTENT,
        Err(e) => {
            error!(error = %e, "Could not record logout; the session may still be valid");
            StatusCode::SERVICE_UNAVAILABLE
        }
    };
    (state.sessions.clear(jar), status)
}

async fn end_session(
    state: &AppState,
    jar: &PrivateCookieJar,
    client: &ClientInfo,
) -> Result<(), String> {
    let claims = crate::auth::resolve_session(state, jar)
        .await
        .map_err(|s| format!("session lookup: {s}"))?;
    let Some(claims) = claims else {
        return Ok(());
    };
    let Some(session_id) = claims.session_id else {
        return Ok(());
    };
    let mut tx = state.db.begin().await.map_err(|e| e.to_string())?;
    let revoked = sessions::revoke_one(&mut tx, claims.user_id, session_id, RevokeReason::Logout)
        .await
        .map_err(|e| e.to_string())?;
    if revoked {
        let actor = audit::Actor {
            user_id: Some(claims.user_id),
            display: Some(claims.email.clone()),
            auth_method: Some("session"),
            credential_id: Some(session_id),
        };
        audit::record(
            &mut tx,
            audit::Event {
                action: Action::Logout,
                outcome: Outcome::Success,
                actor: &actor,
                client,
                target_type: Some("session"),
                target_id: Some(session_id.to_string()),
                details: None,
            },
        )
        .await
        .map_err(|e| e.to_string())?;
    }
    tx.commit().await.map_err(|e| e.to_string())?;
    info!(
        user_id = claims.user_id,
        session_id, "Session ended (logout)"
    );
    crate::api::account::signal_recheck(state, claims.user_id).await;
    Ok(())
}

/// Return the current user from the session cookie.
pub async fn me(
    State(state): State<AppState>,
    jar: PrivateCookieJar,
) -> Result<Json<UserInfo>, StatusCode> {
    let session = crate::auth::resolve_session(&state, &jar)
        .await?
        .ok_or(StatusCode::UNAUTHORIZED)?;

    let workspace_name = get_workspace_name(&state).await;
    let is_setup_complete = get_is_setup_complete(&state).await;

    Ok(Json(UserInfo {
        user_id: session.user_id,
        email: session.email,
        name: session.name,
        role: session.role,
        workspace_name,
        is_setup_complete,
    }))
}

/// First-run setup: creates the admin user and workspace, issues a session cookie.
///
/// Requires the one-time setup token (see [`crate::setup`]). The whole claim
/// runs in one transaction under a database-wide advisory lock, and
/// `setup_complete` is re-read while holding it, so of any number of
/// concurrent requests — on any number of server instances — exactly one
/// creates the admin; the rest see setup already complete and get 404.
pub async fn setup_complete(
    State(state): State<AppState>,
    ClientIp(client_ip): ClientIp,
    jar: PrivateCookieJar,
    headers: HeaderMap,
    Json(req): Json<SetupRequest>,
) -> Result<(PrivateCookieJar, Json<UserInfo>), StatusCode> {
    let client = ClientInfo::from_parts(Some(client_ip), &headers);
    // Cheap pre-check so a finished installation answers 404 without a token.
    // Not relied upon: the authoritative check is repeated under the lock.
    if setup::is_setup_complete(&state.db)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
    {
        return Err(StatusCode::NOT_FOUND);
    }
    setup::verify(&state, &headers).await?;

    let workspace_name = req.workspace_name.trim().to_string();
    let name = req.name.trim().to_string();
    let email = req.email.trim().to_lowercase();

    if workspace_name.is_empty() || name.is_empty() || email.is_empty() || req.password.is_empty() {
        return Err(StatusCode::UNPROCESSABLE_ENTITY);
    }

    if req.password.len() < 8 {
        warn!("Setup rejected: password too short");
        return Err(StatusCode::UNPROCESSABLE_ENTITY);
    }

    let password_hash = hash_password(&req.password).await?;

    // Any early return drops `db_tx`, which rolls the transaction back and
    // releases the advisory lock.
    let mut db_tx = state.db.begin().await.map_err(|e| {
        error!(error = %e, "Failed to begin setup transaction");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;

    // READ COMMITTED takes a fresh snapshot per statement, so the re-check
    // below sees a commit that happened while this request waited for the
    // lock. Set explicitly: under a REPEATABLE READ database default the
    // snapshot would predate the wait.
    sqlx::query("SET TRANSACTION ISOLATION LEVEL READ COMMITTED")
        .execute(&mut *db_tx)
        .await
        .map_err(|e| {
            error!(error = %e, "Failed to set setup transaction isolation");
            StatusCode::INTERNAL_SERVER_ERROR
        })?;

    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(setup::SETUP_ADVISORY_LOCK)
        .execute(&mut *db_tx)
        .await
        .map_err(|e| {
            error!(error = %e, "Failed to acquire setup lock");
            StatusCode::INTERNAL_SERVER_ERROR
        })?;

    if setup::is_setup_complete(&mut *db_tx).await.map_err(|e| {
        error!(error = %e, "Failed to re-check setup state");
        StatusCode::INTERNAL_SERVER_ERROR
    })? {
        info!("Setup request lost the race — setup was completed concurrently");
        return Err(StatusCode::NOT_FOUND);
    }

    // A row for this email may predate password auth (migration
    // 20260416000004 left such rows without a password); setup may claim it.
    // An account that already has a password is never overwritten.
    // First-run setup is the one administrator grant without a second
    // administrator (there is none yet): marked approved for the database
    // guard (migration 038, M5-3), for this transaction only.
    sqlx::query("SELECT set_config('checkgate.admin_grant', 'approved', true)")
        .execute(&mut *db_tx)
        .await
        .map_err(|e| {
            error!(error = %e, "Failed to mark the setup grant");
            StatusCode::INTERNAL_SERVER_ERROR
        })?;
    let row = sqlx::query(
        "INSERT INTO users (name, email, role, password_hash) VALUES ($1, $2, 'admin', $3) \
         ON CONFLICT (email) DO UPDATE SET name = EXCLUDED.name, role = 'admin', \
         password_hash = EXCLUDED.password_hash WHERE users.password_hash IS NULL \
         RETURNING id",
    )
    .bind(&name)
    .bind(&email)
    .bind(&password_hash)
    .fetch_optional(&mut *db_tx)
    .await
    .map_err(|e| {
        error!(error = %e, "Failed to create admin user during setup");
        StatusCode::INTERNAL_SERVER_ERROR
    })?
    .ok_or_else(|| {
        warn!("Setup rejected: an account with this email already has a password");
        StatusCode::CONFLICT
    })?;

    sqlx::query(
        "INSERT INTO settings (key, value) VALUES ('workspace_name', $1) \
         ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value",
    )
    .bind(&workspace_name)
    .execute(&mut *db_tx)
    .await
    .map_err(|e| {
        error!(error = %e, "Failed to store workspace name");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;

    // Rename the seeded Default Project to the user's chosen name.
    let project_name = req.project_name.trim().to_string();
    if !project_name.is_empty() {
        sqlx::query("UPDATE projects SET name = $1 WHERE slug = 'default'")
            .bind(&project_name)
            .execute(&mut *db_tx)
            .await
            .map_err(|e| {
                error!(error = %e, "Failed to rename default project during setup");
                StatusCode::INTERNAL_SERVER_ERROR
            })?;
    }

    sqlx::query(
        "INSERT INTO settings (key, value) VALUES ('setup_complete', 'true') \
         ON CONFLICT (key) DO UPDATE SET value = 'true'",
    )
    .execute(&mut *db_tx)
    .await
    .map_err(|e| {
        error!(error = %e, "Failed to mark setup complete");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;

    setup::revoke_all(&mut *db_tx).await.map_err(|e| {
        error!(error = %e, "Failed to revoke setup tokens");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;

    let user_id: i64 = row.get("id");
    let replaces = sessions::presented_hash(&state.sessions, &jar);
    let session = start_session(
        &mut db_tx,
        &state,
        replaces.as_deref(),
        user_id,
        &email,
        AuthMethod::Setup,
        Action::Setup,
        &client,
        None,
        None,
    )
    .await
    .map_err(|e| {
        error!(error = ?e, "Failed to create the first session during setup");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;

    db_tx.commit().await.map_err(|e| {
        error!(error = %e, "Failed to commit setup transaction");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;
    setup::remove_token_file();

    info!(account = %login_hint(&email), workspace = %workspace_name, project = %project_name, "Setup complete — admin user created");

    Ok((
        signed_in(&state, jar, session.token),
        Json(UserInfo {
            user_id,
            email,
            name,
            role: "admin".into(),
            workspace_name,
            is_setup_complete: true,
        }),
    ))
}

/// Returns workspace name and setup status — public (no session required),
/// so the frontend can tell "setup already done, go to /login" apart from
/// "setup not done yet" *before* the user has any session cookie. `/api/auth/me`
/// can't be used for this on its own: it 401s for anyone without a valid
/// session, which is exactly the case of someone who needs to log in.
pub async fn workspace_info(State(state): State<AppState>) -> Json<serde_json::Value> {
    let workspace_name = get_workspace_name(&state).await;
    let is_setup_complete = get_is_setup_complete(&state).await;
    // The sign-in page leads with the provider buttons when single sign-on
    // is required (M2); token forms show the lifetime limit. Unknown (the
    // database cannot be asked) reads as not required: the server still
    // enforces it.
    let policy = crate::identity::policy::current(&state.db).await.ok();
    let sso_required = policy
        .as_ref()
        .is_some_and(crate::identity::policy::Policy::required);
    Json(serde_json::json!({
        "workspace_name": workspace_name,
        "is_setup_complete": is_setup_complete,
        "sso_required": sso_required,
        "pat_max_days": policy.filter(crate::identity::policy::Policy::required).map(|p| p.pat_max_days),
    }))
}

// ---------------------------------------------------------------------------
// Router
// ---------------------------------------------------------------------------

pub fn setup_router() -> Router<AppState> {
    Router::new().route("/setup/complete", post(setup_complete))
}

#[allow(dead_code)]
pub fn auth_router() -> Router<AppState> {
    Router::new()
        .route("/login", post(login))
        .route("/logout", post(logout))
        .route("/me", get(me))
        .route("/workspace", get(workspace_info))
}

#[cfg(test)]
mod argon2_tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU32, Ordering};

    /// On a single-threaded runtime, a task can only keep running while a
    /// password is being hashed if the hash runs off the runtime thread.
    #[tokio::test(flavor = "current_thread")]
    async fn hashing_does_not_block_the_async_runtime() {
        let ticks = Arc::new(AtomicU32::new(0));
        let ticker = {
            let ticks = Arc::clone(&ticks);
            tokio::spawn(async move {
                loop {
                    tokio::time::sleep(std::time::Duration::from_millis(1)).await;
                    ticks.fetch_add(1, Ordering::Relaxed);
                }
            })
        };
        tokio::task::yield_now().await;
        let hash = hash_password("correct horse battery").await.unwrap();
        let during_hash = ticks.load(Ordering::Relaxed);
        assert!(verify_password("correct horse battery", &hash).await);
        assert!(!verify_password("wrong", &hash).await);
        assert!(!verify_password("anything", DUMMY_HASH).await);
        ticker.abort();
        assert!(
            during_hash >= 3,
            "the runtime stalled while hashing ({during_hash} ticks)"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::LoginPolicy;

    #[test]
    fn login_policy_defaults_and_validation() {
        let policy = LoginPolicy::from_lookup(|_| None).unwrap();
        assert_eq!(policy, LoginPolicy::default());
        assert_eq!((policy.per_client, policy.per_account), (5, 50));
        let set = |client: &'static str, account: &'static str| {
            LoginPolicy::from_lookup(move |n| match n {
                "LOGIN_MAX_FAILURES_PER_CLIENT" => Some(client.into()),
                "LOGIN_MAX_FAILURES_PER_ACCOUNT" => Some(account.into()),
                _ => None,
            })
        };
        assert_eq!(
            set("3", "3").unwrap(),
            LoginPolicy {
                per_client: 3,
                per_account: 3
            }
        );
        for (client, account) in [
            ("0", "50"),
            ("5", "4"),
            ("x", "50"),
            ("5", "10001"),
            ("-1", "5"),
        ] {
            assert!(set(client, account).is_err(), "{client}/{account}");
        }
    }
}

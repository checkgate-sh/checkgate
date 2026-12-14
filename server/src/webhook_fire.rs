use crate::state::AppState;
use hmac::{Hmac, Mac};
use sha2::Sha256;
use sqlx::{PgPool, Row};
use std::time::Duration;
use tracing::{error, info, warn};

type HmacSha256 = Hmac<Sha256>;

fn hex_encode(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// HMAC-SHA256 of `body` using `secret`. Returns `sha256=<hex>`.
#[allow(
    clippy::expect_used,
    reason = "HMAC accepts a key of any length, so new_from_slice cannot return InvalidLength here"
)]
fn sign_payload(secret: &str, body: &[u8]) -> String {
    let mut mac =
        HmacSha256::new_from_slice(secret.as_bytes()).expect("HMAC accepts any key length");
    mac.update(body);
    format!("sha256={}", hex_encode(&mac.finalize().into_bytes()))
}

/// Bytes of a webhook or integration response kept for the delivery log.
pub(crate) const MAX_STORED_RESPONSE_BYTES: usize = 1024;

/// Reads at most [`MAX_STORED_RESPONSE_BYTES`] of a response body, stopping as
/// soon as the cap is reached. Reading the whole body (`text()`) let a
/// receiver stream an arbitrarily large response into memory for the length of
/// the request timeout, and stored all of it where every project viewer can
/// read it.
pub(crate) async fn read_capped_body(mut resp: reqwest::Response) -> String {
    let mut body = Vec::new();
    while body.len() < MAX_STORED_RESPONSE_BYTES {
        match resp.chunk().await {
            Ok(Some(chunk)) => {
                let room = MAX_STORED_RESPONSE_BYTES.saturating_sub(body.len());
                body.extend_from_slice(chunk.get(..room.min(chunk.len())).unwrap_or_default());
            }
            Ok(None) | Err(_) => break,
        }
    }
    String::from_utf8_lossy(&body).into_owned()
}

/// The shared client for outbound webhook and integration deliveries.
///
/// Redirects are not followed. A receiver could otherwise answer `303` with a
/// `Location` on an internal address (cloud metadata, a service on the
/// server's network); the client would GET it and the response body would be
/// stored in the delivery log, readable by project viewers. A redirect now
/// lands in the log as its 3xx status.
///
/// Names are resolved through [`DestinationFilter`], so a hostname that
/// resolves to a link-local address is refused at connect time, with no
/// window between the check and the connection.
///
/// Proxies from the environment (`HTTP_PROXY`, `HTTPS_PROXY`, `ALL_PROXY`)
/// are honoured by default, as before. A proxy resolves the destination
/// itself, so the resolver check above does not apply to hostnames sent
/// through it: with `WEBHOOK_ALLOW_PRIVATE_TARGETS=false` the client
/// therefore connects directly and ignores those variables, so the setting
/// holds. Deployments that must send webhooks through a proxy keep the
/// default and enforce destination rules at the proxy.
///
/// # Errors
///
/// Fails when the client cannot be built (for example, the TLS backend cannot
/// load its roots). The caller must refuse to start rather than fall back to
/// a default client: a default client has no destination filter, follows
/// redirects and never times out (#113).
pub(crate) fn delivery_client() -> Result<reqwest::Client, reqwest::Error> {
    let builder = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .redirect(reqwest::redirect::Policy::none())
        .user_agent("Checkgate-Webhooks/1.0")
        .dns_resolver(std::sync::Arc::new(DestinationFilter));
    let builder = if EgressPolicy::current().allow_private {
        builder
    } else {
        builder.no_proxy()
    };
    builder.build()
}

/// Why a delivery to a refused destination did not happen; stored in the
/// delivery log and returned by an integration test.
pub(crate) const DESTINATION_REFUSED: &str =
    "destination refused: link-local or unspecified address";

/// The same, when `WEBHOOK_ALLOW_PRIVATE_TARGETS=false` refuses private and
/// loopback ranges as well.
pub(crate) const DESTINATION_REFUSED_PRIVATE: &str =
    "destination refused: link-local, unspecified, loopback or private address";

/// The reason recorded for a refused destination under the current policy.
pub(crate) fn destination_refused_reason() -> &'static str {
    if EgressPolicy::current().allow_private {
        DESTINATION_REFUSED
    } else {
        DESTINATION_REFUSED_PRIVATE
    }
}

/// Which destinations webhooks and integrations may reach, beyond the
/// always-refused link-local and unspecified addresses
/// (`WEBHOOK_ALLOW_PRIVATE_TARGETS`, default `true`: unchanged behaviour).
///
/// With `allow_private = false`, loopback (`127.0.0.0/8`, `::1`, the name
/// `localhost`), RFC 1918 (`10/8`, `172.16/12`, `192.168/16`), CGNAT
/// (`100.64.0.0/10`) and IPv6 ULA (`fc00::/7`) are refused too, including
/// their IPv4-mapped (`::ffff:a.b.c.d`) and NAT64 (`64:ff9b::a.b.c.d`)
/// spellings, on create/patch and in the connect-time resolver alike. It is
/// defence in depth, not a substitute for egress rules.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EgressPolicy {
    pub allow_private: bool,
}

impl Default for EgressPolicy {
    fn default() -> Self {
        Self {
            allow_private: true,
        }
    }
}

static EGRESS_POLICY: std::sync::OnceLock<EgressPolicy> = std::sync::OnceLock::new();

impl EgressPolicy {
    /// Reads and validates `WEBHOOK_ALLOW_PRIVATE_TARGETS`; call once at startup.
    pub fn init_from_env() -> Result<Self, String> {
        let policy = Self::parse(
            std::env::var("WEBHOOK_ALLOW_PRIVATE_TARGETS")
                .ok()
                .as_deref(),
        )?;
        Ok(*EGRESS_POLICY.get_or_init(|| policy))
    }

    fn parse(value: Option<&str>) -> Result<Self, String> {
        let allow_private = match value.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
            None | Some("" | "true" | "1") => true,
            Some("false" | "0") => false,
            Some(other) => {
                return Err(format!(
                    "WEBHOOK_ALLOW_PRIVATE_TARGETS must be true or false, got {other:?}"
                ));
            }
        };
        Ok(Self { allow_private })
    }

    pub(crate) fn current() -> Self {
        EGRESS_POLICY.get().copied().unwrap_or_default()
    }
}

/// Loopback, RFC 1918, CGNAT or IPv6 ULA (after unwrapping the IPv4-mapped,
/// IPv4-compatible, 6to4 and well-known NAT64 forms), plus the local-use
/// NAT64 prefix `64:ff9b:1::/48` and deprecated site-local `fec0::/10`, which
/// can lead anywhere on the local network.
pub(crate) fn private_ip(ip: std::net::IpAddr) -> bool {
    use std::net::IpAddr;
    match ip {
        IpAddr::V4(v4) => {
            let [a, b, ..] = v4.octets();
            v4.is_loopback() || v4.is_private() || (a == 100 && (64..=127).contains(&b))
        }
        IpAddr::V6(v6) => {
            if v6.is_loopback() {
                return true;
            }
            // IPv4-mapped `::ffff:a.b.c.d` and IPv4-compatible `::a.b.c.d`
            // (`::` and `::1` are handled above and by `always_refused_ip`).
            if let Some(v4) = v6.to_ipv4() {
                return private_ip(IpAddr::V4(v4));
            }
            // Local-use NAT64 64:ff9b:1::/48 (RFC 8215) is translator-defined:
            // private whatever IPv4 address it carries.
            if matches!(v6.segments(), [0x64, 0xff9b, 1, ..]) {
                return true;
            }
            // Well-known NAT64 64:ff9b::/96, SIIT and 6to4 2002:AABB:CCDD::/48.
            if let Some(v4) = embedded_ipv4(v6) {
                return private_ip(IpAddr::V4(v4));
            }
            match v6.segments() {
                // Local-use NAT64 64:ff9b:1::/48 (RFC 8215): translator-defined.
                [0x64, 0xff9b, 1, ..] => true,
                // ULA fc00::/7, deprecated site-local fec0::/10.
                [first, ..] => first & 0xfe00 == 0xfc00 || first & 0xffc0 == 0xfec0,
            }
        }
    }
}

/// AWS's IPv6 instance metadata endpoint (`fd00:ec2::254`).
const AWS_METADATA_V6: std::net::Ipv6Addr =
    std::net::Ipv6Addr::new(0xfd00, 0x0ec2, 0, 0, 0, 0, 0, 0x0254);

/// Addresses no webhook or integration may reach: link-local (where cloud
/// metadata services answer, `169.254.169.254` and `fe80::/10`), AWS's IPv6
/// metadata address, and the unspecified address `0.0.0.0/8` / `::` (which
/// reaches the server's own host). Loopback and private ranges stay allowed
/// unless [`EgressPolicy`] refuses them: by default, self-hosted operators
/// deliver to internal receivers on purpose.
fn refused_ip_under(ip: std::net::IpAddr, policy: EgressPolicy) -> bool {
    (!policy.allow_private && private_ip(ip)) || always_refused_ip(ip)
}

/// Also refuses the IPv6 forms that embed a refused IPv4 address:
/// IPv4-mapped `::ffff:a.b.c.d`, IPv4-compatible `::a.b.c.d`, SIIT
/// `::ffff:0:a.b.c.d`, 6to4 `2002:AABB:CCDD::/48`, well-known NAT64
/// `64:ff9b::/96` (#113) and local-use NAT64 `64:ff9b:1::/48` in either
/// layout (M1b L-8), and Teredo `2001::/32` entirely. These
/// are the same unwrappings [`private_ip`] applies, so `169.254.169.254` is
/// refused in every spelling whatever `WEBHOOK_ALLOW_PRIVATE_TARGETS` says.
pub(crate) fn always_refused_ip(ip: std::net::IpAddr) -> bool {
    use std::net::IpAddr;
    match ip {
        IpAddr::V4(v4) => v4.is_link_local() || matches!(v4.octets(), [0, ..]),
        IpAddr::V6(v6) => {
            if v6.is_unspecified()
                || v6.is_unicast_link_local()
                || v6 == AWS_METADATA_V6
                || teredo(v6)
            {
                return true;
            }
            // `::1` is loopback, not the IPv4-compatible form of 0.0.0.1.
            if v6.is_loopback() {
                return false;
            }
            if let Some(v4) = v6.to_ipv4() {
                return always_refused_ip(IpAddr::V4(v4));
            }
            // Either layout carrying a link-local (metadata) address. Zero
            // octets are not checked here: they are ordinary padding in
            // one layout or the other.
            if let Some(candidates) = local_use_nat64_candidates(v6) {
                return candidates.iter().any(std::net::Ipv4Addr::is_link_local);
            }
            match embedded_ipv4(v6) {
                Some(v4) => always_refused_ip(IpAddr::V4(v4)),
                None => false,
            }
        }
    }
}

/// The IPv4 address carried by a 6to4 (`2002::/16`), well-known NAT64
/// (`64:ff9b::/96`) or SIIT IPv4-translated (`::ffff:0:a.b.c.d`, RFC 7915)
/// address. Local-use NAT64 is ambiguous: see
/// [`local_use_nat64_candidates`].
fn embedded_ipv4(v6: std::net::Ipv6Addr) -> Option<std::net::Ipv4Addr> {
    let v4 = |hi: u16, lo: u16| {
        let [a, b] = hi.to_be_bytes();
        let [c, d] = lo.to_be_bytes();
        std::net::Ipv4Addr::new(a, b, c, d)
    };
    match v6.segments() {
        [0x64, 0xff9b, 0, 0, 0, 0, hi, lo]
        | [0, 0, 0, 0, 0xffff, 0, hi, lo]
        | [0x2002, hi, lo, ..] => Some(v4(hi, lo)),
        _ => None,
    }
}

/// Local-use NAT64 (`64:ff9b:1::/48`, RFC 8215) may use any RFC 6052 prefix
/// length inside the /48 (48, 56, 64 or 96 bits), so where the IPv4 address
/// sits is up to the translator: every layout is a candidate (review F10).
/// RFC 6052 §2.2 skips bits 64–71 (the "u" octet) in the shorter layouts.
fn local_use_nat64_candidates(v6: std::net::Ipv6Addr) -> Option<[std::net::Ipv4Addr; 4]> {
    if !matches!(v6.segments(), [0x64, 0xff9b, 1, ..]) {
        return None;
    }
    let x = u128::from(v6);
    let v4 = |bits: u128| {
        std::net::Ipv4Addr::from(u32::try_from(bits & 0xffff_ffff).unwrap_or_default())
    };
    Some([
        // /96: the last 32 bits.
        v4(x),
        // /64: bits 72–103.
        v4(x >> 24),
        // /56: a in bits 56–63, b.c.d in bits 72–95.
        v4((((x >> 64) & 0xff) << 24) | ((x >> 32) & 0xff_ffff)),
        // /48: a.b in bits 48–63, c.d in bits 72–87.
        v4((((x >> 64) & 0xffff) << 16) | ((x >> 40) & 0xffff)),
    ])
}

/// Teredo (`2001::/32`, RFC 4380): the client address inside is obfuscated
/// and the packets go through third-party relays. Never a legitimate
/// webhook or identity provider destination, so always refused.
fn teredo(v6: std::net::Ipv6Addr) -> bool {
    matches!(v6.segments(), [0x2001, 0, ..])
}

/// Whether `url` names a refused address literally. Hostnames are checked
/// after resolution by [`DestinationFilter`]; the HTTP client never resolves
/// an IP literal, so literals are checked here, on write and before sending.
/// The URL parser normalizes alternative IPv4 spellings (`0xa9fea9fe`,
/// `2852039166`) to the address they denote.
///
/// When private targets are refused, the name `localhost` (and any
/// `*.localhost`, which resolvers map to loopback) is refused here too, so
/// the obvious case fails on write rather than only at delivery.
pub(crate) fn refused_destination(url: &str) -> bool {
    refused_destination_under(url, EgressPolicy::current())
}

pub(crate) fn refused_destination_under(url: &str, policy: EgressPolicy) -> bool {
    let Ok(url) = reqwest::Url::parse(url) else {
        return false;
    };
    // `host_str` is the parsed, normalized host: dotted IPv4, bracketed IPv6.
    let Some(host) = url.host_str() else {
        return false;
    };
    let host = host.trim_start_matches('[').trim_end_matches(']');
    if let Ok(ip) = host.parse::<std::net::IpAddr>() {
        return refused_ip_under(ip, policy);
    }
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    !policy.allow_private && (host == "localhost" || host.ends_with(".localhost"))
}

/// Resolves delivery hostnames and drops refused addresses; a name that only
/// resolves to refused addresses fails to connect.
struct DestinationFilter;

impl reqwest::dns::Resolve for DestinationFilter {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        Box::pin(resolve_allowed(name.as_str().to_owned()))
    }
}

async fn resolve_allowed(
    host: String,
) -> Result<reqwest::dns::Addrs, Box<dyn std::error::Error + Send + Sync>> {
    resolve_allowed_under(host, EgressPolicy::current()).await
}

pub(crate) async fn resolve_allowed_under(
    host: String,
    policy: EgressPolicy,
) -> Result<reqwest::dns::Addrs, Box<dyn std::error::Error + Send + Sync>> {
    let allowed: Vec<std::net::SocketAddr> = tokio::net::lookup_host((host.as_str(), 0))
        .await?
        .filter(|addr| !refused_ip_under(addr.ip(), policy))
        .collect();
    if allowed.is_empty() {
        return Err(if policy.allow_private {
            DESTINATION_REFUSED
        } else {
            DESTINATION_REFUSED_PRIVATE
        }
        .into());
    }
    Ok(Box::new(allowed.into_iter()))
}

struct WebhookRow {
    id: String,
    url: String,
    secret: Option<String>,
}

/// Spawn a fire-and-forget task that delivers the event to all enabled webhooks
/// for `env_id`. Called from flag mutation handlers — never blocks the response.
pub fn fire_webhooks(state: AppState, env_id: String, payload: serde_json::Value) {
    tokio::spawn(async move {
        deliver_to_env(&state, &env_id, payload).await;
    });
}

async fn deliver_to_env(state: &AppState, env_id: &str, payload: serde_json::Value) {
    let rows = match sqlx::query(
        "SELECT id::text, url, secret FROM webhooks \
         WHERE environment_id = $1::uuid AND enabled = true",
    )
    .bind(env_id)
    .fetch_all(&state.db)
    .await
    {
        Ok(r) => r,
        Err(e) => {
            error!(error = %e, "Failed to query webhooks for delivery");
            return;
        }
    };

    if rows.is_empty() {
        return;
    }

    let body = match serde_json::to_vec(&payload) {
        Ok(b) => b,
        Err(e) => {
            error!(error = %e, "Failed to serialize webhook payload");
            return;
        }
    };

    let hooks: Vec<WebhookRow> = rows
        .iter()
        .map(|r| WebhookRow {
            id: r.get("id"),
            url: r.get("url"),
            secret: r.get("secret"),
        })
        .collect();

    for hook in hooks {
        let sig = hook
            .secret
            .as_deref()
            .map(|s| sign_payload(s, &body))
            .unwrap_or_default();

        deliver_with_retry(state, &hook.id, &hook.url, &sig, &body, &payload).await;
    }
}

async fn deliver_with_retry(
    state: &AppState,
    webhook_id: &str,
    url: &str,
    signature: &str,
    body: &[u8],
    payload: &serde_json::Value,
) {
    if refused_destination(url) {
        // Stored before this check existed; never retried.
        warn!(
            webhook_id,
            reason = destination_refused_reason(),
            "Webhook destination refused"
        );
        log_delivery(
            &state.db,
            webhook_id,
            payload,
            None,
            None,
            Some(destination_refused_reason()),
        )
        .await;
        return;
    }
    let backoff_secs = [1u64, 5, 15];

    for (attempt, &wait) in backoff_secs.iter().enumerate() {
        let mut req = state
            .webhook_client
            .post(url)
            .header("Content-Type", "application/json")
            .header("User-Agent", "Checkgate-Webhooks/1.0")
            .body(body.to_vec());

        if !signature.is_empty() {
            req = req.header("X-Checkgate-Signature", signature);
        }

        match req.send().await {
            Ok(resp) => {
                let status = resp.status().as_u16() as i32;
                let body_text = read_capped_body(resp).await;
                let ok = (200..300).contains(&status);

                log_delivery(
                    &state.db,
                    webhook_id,
                    payload,
                    Some(status),
                    Some(&body_text),
                    None,
                )
                .await;

                if ok {
                    info!(webhook_id, status, "Webhook delivered");
                } else {
                    warn!(webhook_id, status, "Webhook returned non-2xx");
                }
                return;
            }
            Err(e) => {
                // The URL may carry a credential (a token in the path or
                // query); keep it out of the stored error and the log.
                let e = e.without_url();
                let is_last = attempt == backoff_secs.len().saturating_sub(1);
                if is_last {
                    let err_str = e.to_string();
                    warn!(webhook_id, error = %e, "Webhook delivery failed after all retries");
                    log_delivery(&state.db, webhook_id, payload, None, None, Some(&err_str)).await;
                } else {
                    warn!(webhook_id, attempt, error = %e, "Webhook delivery failed — retrying");
                    tokio::time::sleep(Duration::from_secs(wait)).await;
                }
            }
        }
    }
}

async fn log_delivery(
    db: &PgPool,
    webhook_id: &str,
    payload: &serde_json::Value,
    status_code: Option<i32>,
    response_body: Option<&str>,
    error: Option<&str>,
) {
    let event = payload
        .get("event")
        .and_then(|v| v.as_str())
        .unwrap_or("unknown");

    if let Err(e) = sqlx::query(
        "INSERT INTO webhook_deliveries (webhook_id, event, payload, status_code, response_body, error) \
         VALUES ($1::uuid, $2, $3, $4, $5, $6)",
    )
    .bind(webhook_id)
    .bind(event)
    .bind(payload)
    .bind(status_code)
    .bind(response_body)
    .bind(error)
    .execute(db)
    .await
    {
        error!(error = %e, "Failed to log webhook delivery");
    }

    // Prune deliveries older than the most recent 200 to keep the table bounded.
    if let Err(e) = sqlx::query(
        "DELETE FROM webhook_deliveries \
         WHERE webhook_id = $1::uuid \
           AND id NOT IN ( \
               SELECT id FROM webhook_deliveries \
               WHERE webhook_id = $1::uuid \
               ORDER BY delivered_at DESC \
               LIMIT 200 \
           )",
    )
    .bind(webhook_id)
    .execute(db)
    .await
    {
        warn!(error = %e, "Failed to prune old webhook deliveries");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    /// Serves each accepted connection one canned HTTP/1.1 response.
    async fn serve(responses: Vec<Vec<u8>>) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            for response in responses {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut buf = [0u8; 4096];
                let _ = socket.read(&mut buf).await;
                let _ = socket.write_all(&response).await;
                let _ = socket.shutdown().await;
            }
        });
        format!("http://{addr}")
    }

    #[tokio::test]
    async fn redirects_are_not_followed() {
        // The receiver points the client at an internal address. Following it
        // would GET that address and store its body in the delivery log.
        let base = serve(vec![
            b"HTTP/1.1 303 See Other\r\nLocation: http://169.254.169.254/latest/meta-data/\r\nContent-Length: 0\r\n\r\n"
                .to_vec(),
        ])
        .await;
        let resp = delivery_client()
            .unwrap()
            .post(&base)
            .body("{}")
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status().as_u16(), 303);
    }

    #[tokio::test]
    async fn stored_response_bodies_are_capped() {
        let big = "x".repeat(5 * 1024 * 1024);
        let response = format!(
            "HTTP/1.1 500 Internal Server Error\r\nContent-Length: {}\r\n\r\n{big}",
            big.len()
        );
        let base = serve(vec![response.into_bytes()]).await;
        let resp = delivery_client()
            .unwrap()
            .post(&base)
            .body("{}")
            .send()
            .await
            .unwrap();
        let body = read_capped_body(resp).await;
        assert_eq!(body.len(), MAX_STORED_RESPONSE_BYTES);
    }

    #[test]
    fn link_local_and_unspecified_destinations_are_refused() {
        for url in [
            "http://169.254.169.254/latest/meta-data/",
            "https://169.254.170.2/v2/credentials",
            "http://2852039166/", // 169.254.169.254 as one decimal number
            "http://0xa9fea9fe/", // ... and in hexadecimal
            // v0.3.0 M9 (#113 residual): octal, mixed and shortened IPv4
            // spellings are normalized by the URL parser too.
            "http://0251.0376.0251.0376/", // octal, every part
            "http://0251.254.169.0376/",   // octal parts mixed with decimal
            "http://0xa9.0xfe.0xa9.0xfe/", // hexadecimal parts
            "http://169.254.43518/",       // a.b.c, last part 16 bits
            "http://169.16689662/",        // a.b, last part 24 bits
            "http://025177524776/",        // one octal number
            "http://169.254.169.254./",    // trailing dot
            "http://0.0.0.0:3000/",
            "http://0/",
            "https://[fe80::1]/",
            "https://[fd00:ec2::254]/latest",
            "https://[::ffff:169.254.169.254]/",
            "https://[::]/",
        ] {
            assert!(refused_destination(url), "{url}");
        }
        for url in [
            "https://hooks.slack.com/services/T/B/x",
            "http://127.0.0.1:8080/hook",
            "http://[::1]/hook",
            "http://localhost/hook",
            "http://10.0.0.5/hook",
            "http://192.168.1.10/hook",
            "http://172.16.0.1/hook",
            "https://100.100.100.200/",
            "https://169.254.example.com/",
            "not a url",
        ] {
            assert!(!refused_destination(url), "{url}");
        }
    }

    #[test]
    fn private_targets_are_refused_only_when_the_policy_says_so() {
        let allow = EgressPolicy {
            allow_private: true,
        };
        let refuse = EgressPolicy {
            allow_private: false,
        };
        let private = [
            "http://127.0.0.1:8080/hook",
            "http://127.9.9.9/",
            "http://[::1]/hook",
            "http://localhost/hook",
            "http://LOCALHOST./hook",
            "https://api.localhost/hook",
            "http://10.0.0.5/hook",
            "http://172.16.0.1/hook",
            "http://172.31.255.255/hook",
            "http://192.168.1.10/hook",
            "https://100.64.0.1/",
            "https://100.127.255.254/",
            "https://[fc00::1]/",
            "https://[fd12:3456::1]/",
            "https://[::ffff:10.0.0.1]/",
            "https://[::ffff:127.0.0.1]/",
            "https://[64:ff9b::a00:1]/",     // NAT64 of 10.0.0.1
            "https://[::10.0.0.1]/",         // IPv4-compatible
            "https://[2002:a00:1::1]/",      // 6to4 of 10.0.0.1
            "https://[2002:7f00:1::]/",      // 6to4 of 127.0.0.1
            "https://[64:ff9b:1::808:808]/", // local-use NAT64
            "https://[fec0::1]/",            // site-local
            "http://2130706433/",            // 127.0.0.1 as one decimal number
            "http://0x0a000001/",            // 10.0.0.1 in hexadecimal
        ];
        for url in private {
            assert!(
                !refused_destination_under(url, allow),
                "allowed by default: {url}"
            );
            assert!(
                refused_destination_under(url, refuse),
                "refused when off: {url}"
            );
        }
        for url in [
            "https://hooks.slack.com/services/T/B/x",
            "https://100.63.255.255/", // just below CGNAT
            "https://100.128.0.1/",    // just above
            "https://172.32.0.1/",     // just above 172.16/12
            "https://[fe00::1]/",      // outside fc00::/7 (and not link-local)
            "https://[2001:db8::1]/",
            "https://[2002:808:808::1]/",  // 6to4 of 8.8.8.8
            "https://[64:ff9b::808:808]/", // NAT64 of 8.8.8.8
            "https://notlocalhost.example/",
            "https://8.8.8.8/",
        ] {
            assert!(!refused_destination_under(url, refuse), "public: {url}");
        }
        // Link-local stays refused under both settings.
        for policy in [allow, refuse] {
            assert!(refused_destination_under("http://169.254.169.254/", policy));
            assert!(refused_destination_under("https://[fe80::1]/", policy));
        }
    }

    /// M1b L-8: SIIT, local-use NAT64 and Teredo forms.
    #[test]
    fn translation_forms_are_unwrapped_or_refused() {
        let allow = EgressPolicy {
            allow_private: true,
        };
        let refuse = EgressPolicy {
            allow_private: false,
        };
        for (form, url) in [
            ("SIIT link-local", "https://[::ffff:0:a9fe:a9fe]/"),
            ("SIIT unspecified", "https://[::ffff:0:0:7]/"),
            (
                "local-use NAT64 /48 layout",
                "https://[64:ff9b:1:a9fe:a9:fe00::]/",
            ),
            (
                "local-use NAT64 /96 layout",
                "https://[64:ff9b:1::a9fe:a9fe]/",
            ),
            (
                "local-use NAT64 /64 layout",
                "https://[64:ff9b:1:0:a9:fea9:fe00:0]/",
            ),
            (
                "local-use NAT64 /56 layout",
                "https://[64:ff9b:1:a9:fe:a9fe::]/",
            ),
            ("Teredo", "https://[2001:0:4136:e378:8000:63bf:3fff:fdd2]/"),
            ("Teredo, bare", "https://[2001::1]/"),
        ] {
            for policy in [allow, refuse] {
                assert!(
                    refused_destination_under(url, policy),
                    "{form} under {policy:?}"
                );
            }
        }
        // SIIT of a private address: private, refused only when private
        // targets are.
        assert!(!refused_destination_under(
            "https://[::ffff:0:a00:1]/",
            allow
        ));
        assert!(refused_destination_under(
            "https://[::ffff:0:a00:1]/",
            refuse
        ));
        // SIIT and local-use NAT64 of a public address stay as before.
        assert!(!refused_destination_under(
            "https://[::ffff:0:808:808]/",
            refuse
        ));
        assert!(!refused_destination_under(
            "https://[64:ff9b:1:808:8:800::]/",
            allow
        ));
        assert!(refused_destination_under(
            "https://[64:ff9b:1:808:8:800::]/",
            refuse
        ));
        // 2001:db8::/32 and other 2001:: space are not Teredo.
        assert!(!refused_destination_under("https://[2001:db8::1]/", refuse));
        assert!(!refused_destination_under(
            "https://[2001:4860::8888]/",
            refuse
        ));
        let v6: std::net::Ipv6Addr = "64:ff9b:1:a9fe:a9:fe00::".parse().unwrap();
        assert_eq!(
            local_use_nat64_candidates(v6).map(|c| c[3]),
            Some(std::net::Ipv4Addr::new(169, 254, 169, 254))
        );
        // Local-use NAT64 of a public address: allowed by default, as before.
        assert!(!refused_destination_under(
            "https://[64:ff9b:1::808:808]/",
            allow
        ));
    }

    /// #113: the always-refused set unwraps the same embedded IPv4 forms as
    /// the private set, whatever the policy says.
    #[test]
    fn embedded_link_local_forms_are_always_refused() {
        let allow = EgressPolicy {
            allow_private: true,
        };
        let refuse = EgressPolicy {
            allow_private: false,
        };
        let cases = [
            ("IPv4-mapped", "https://[::ffff:169.254.169.254]/"),
            ("IPv4-compatible", "https://[::169.254.169.254]/"),
            ("IPv4-compatible, hex", "https://[::a9fe:a9fe]/"),
            ("6to4", "https://[2002:a9fe:a9fe::1]/"),
            ("6to4, bare prefix", "https://[2002:a9fe:a9fe::]/"),
            ("NAT64", "https://[64:ff9b::a9fe:a9fe]/"),
            ("NAT64, dotted", "https://[64:ff9b::169.254.169.254]/"),
            ("IPv4-compatible unspecified", "https://[::0.0.0.7]/"),
            ("6to4 unspecified", "https://[2002:0:1::]/"),
            ("NAT64 unspecified", "https://[64:ff9b::0.1.2.3]/"),
        ];
        for (form, url) in cases {
            for policy in [allow, refuse] {
                assert!(
                    refused_destination_under(url, policy),
                    "{form} must be refused under {policy:?}: {url}"
                );
            }
        }
        // Loopback stays loopback (allowed by default), not 0.0.0.1.
        assert!(!refused_destination_under("http://[::1]/", allow));
        // Embedded public addresses stay allowed.
        for url in [
            "https://[2002:808:808::1]/",
            "https://[64:ff9b::808:808]/",
            "https://[::ffff:8.8.8.8]/",
        ] {
            assert!(!refused_destination_under(url, allow), "{url}");
            assert!(!refused_destination_under(url, refuse), "{url}");
        }
    }

    /// The connect-time resolver applies the same rule to names that resolve
    /// to an embedded form (an IP literal given as a name exercises it).
    #[tokio::test]
    async fn the_resolver_refuses_embedded_link_local_forms() {
        for policy in [
            EgressPolicy {
                allow_private: true,
            },
            EgressPolicy {
                allow_private: false,
            },
        ] {
            for host in [
                "::169.254.169.254",
                "2002:a9fe:a9fe::1",
                "64:ff9b::a9fe:a9fe",
            ] {
                assert!(
                    resolve_allowed_under(host.into(), policy).await.is_err(),
                    "{host} under {policy:?}"
                );
            }
        }
    }

    #[test]
    fn egress_policy_parses_strictly() {
        let parse = |v| EgressPolicy::parse(v).map(|p| p.allow_private);
        assert_eq!(parse(None), Ok(true));
        assert_eq!(parse(Some("")), Ok(true));
        assert_eq!(parse(Some("TRUE")), Ok(true));
        assert_eq!(parse(Some("false")), Ok(false));
        assert_eq!(parse(Some("0")), Ok(false));
        assert!(parse(Some("no")).is_err());
    }

    #[tokio::test]
    async fn hostnames_resolving_only_to_refused_addresses_fail_to_connect() {
        use reqwest::dns::Resolve;
        let resolve = |host: &str| DestinationFilter.resolve(host.parse().unwrap());
        // An IP literal given as a name still goes through the filter.
        let err = match resolve("169.254.169.254").await {
            Ok(_) => panic!("a link-local address must not resolve"),
            Err(e) => e.to_string(),
        };
        assert_eq!(err, DESTINATION_REFUSED);
        let addrs: Vec<_> = resolve("127.0.0.1").await.unwrap().collect();
        assert_eq!(addrs.len(), 1);
    }

    #[tokio::test]
    async fn the_resolver_drops_private_addresses_when_the_policy_refuses_them() {
        let refuse = EgressPolicy {
            allow_private: false,
        };
        // `localhost` resolves locally (hosts file), to loopback only: with
        // private targets refused, nothing is left to connect to.
        for host in ["localhost", "127.0.0.1", "10.0.0.1", "::ffff:192.168.0.1"] {
            let err = match resolve_allowed_under(host.into(), refuse).await {
                Ok(_) => panic!("{host} must not resolve when private targets are refused"),
                Err(e) => e.to_string(),
            };
            assert_eq!(err, DESTINATION_REFUSED_PRIVATE, "{host}");
        }
        let allow = EgressPolicy::default();
        assert!(
            resolve_allowed_under("localhost".into(), allow)
                .await
                .is_ok()
        );
    }
}

use std::collections::{HashMap, VecDeque};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use axum::http::HeaderMap;
use sha2::{Digest, Sha256};

use crate::db::{random_hex, sha256_hex};

const MAX_TRACKED_KEYS: usize = 10_000;
const LOGIN_FAIL_WINDOW: Duration = Duration::from_secs(15 * 60);
const LOGIN_LOCKOUT_DURATION: Duration = Duration::from_secs(15 * 60);
const LOGIN_MAX_FAILURES: usize = 5;
const LOGIN_REQ_WINDOW: Duration = Duration::from_secs(60);
const LOGIN_MAX_REQS_PER_MIN: usize = 15;
const TURNSTILE_REPLAY_TTL: Duration = Duration::from_secs(10 * 60);
const MCP_FLASH_TTL: Duration = Duration::from_secs(60);

pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Standard RFC 2104 HMAC-SHA256 returning lowercase hex.
pub fn hmac_sha256_hex(secret: &[u8], message: &str) -> String {
    const BLOCK_SIZE: usize = 64;
    let mut key_block = [0u8; BLOCK_SIZE];
    if secret.len() > BLOCK_SIZE {
        let mut hasher = Sha256::new();
        hasher.update(secret);
        let hashed = hasher.finalize();
        key_block[..32].copy_from_slice(&hashed);
    } else {
        key_block[..secret.len()].copy_from_slice(secret);
    }

    let mut ipad = [0x36u8; BLOCK_SIZE];
    let mut opad = [0x5cu8; BLOCK_SIZE];
    for i in 0..BLOCK_SIZE {
        ipad[i] ^= key_block[i];
        opad[i] ^= key_block[i];
    }

    let mut inner = Sha256::new();
    inner.update(ipad);
    inner.update(message.as_bytes());
    let inner_digest = inner.finalize();

    let mut outer = Sha256::new();
    outer.update(opad);
    outer.update(inner_digest);
    hex::encode(outer.finalize())
}

pub fn derive_admin_csrf_token(csrf_secret: &str, raw_session_cookie: &str) -> String {
    hmac_sha256_hex(
        csrf_secret.as_bytes(),
        &format!("admin-csrf:{raw_session_cookie}"),
    )
}

pub fn derive_cancel_csrf_token(csrf_secret: &str, manage_token: &str) -> String {
    hmac_sha256_hex(
        csrf_secret.as_bytes(),
        &format!("guest-cancel:{manage_token}"),
    )
}

pub fn derive_oauth_state(csrf_secret: &str, raw_session_cookie: &str, nonce: &str) -> String {
    let sig = hmac_sha256_hex(
        csrf_secret.as_bytes(),
        &format!("oauth-state:{raw_session_cookie}:{nonce}"),
    );
    format!("{nonce}.{sig}")
}

pub fn verify_oauth_state(
    csrf_secret: &str,
    raw_session_cookie: &str,
    cookie_nonce: &str,
    query_state: &str,
) -> bool {
    if cookie_nonce.trim().is_empty() || raw_session_cookie.trim().is_empty() {
        return false;
    }
    let Some((nonce, sig)) = query_state.split_once('.') else {
        return false;
    };
    if !constant_time_eq(nonce.as_bytes(), cookie_nonce.as_bytes()) {
        return false;
    }
    let expected = hmac_sha256_hex(
        csrf_secret.as_bytes(),
        &format!("oauth-state:{raw_session_cookie}:{nonce}"),
    );
    constant_time_eq(sig.as_bytes(), expected.as_bytes())
}

pub fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub fn issue_booking_form_guard(secret: &[u8], slug: &str, now_unix: u64) -> String {
    let sig = hmac_sha256_hex(secret, &format!("book-form:{slug}:{now_unix}"));
    format!("{now_unix}.{sig}")
}

pub fn verify_booking_form_guard(
    secret: &[u8],
    slug: &str,
    token: &str,
    now_unix: u64,
    max_age_secs: u64,
) -> bool {
    let Some((ts_str, sig)) = token.trim().split_once('.') else {
        return false;
    };
    let Ok(ts) = ts_str.parse::<u64>() else {
        return false;
    };
    if ts > now_unix.saturating_add(5) {
        return false;
    }
    if now_unix.saturating_sub(ts) > max_age_secs {
        return false;
    }
    let expected = hmac_sha256_hex(secret, &format!("book-form:{slug}:{ts}"));
    constant_time_eq(sig.as_bytes(), expected.as_bytes())
}

pub fn is_trusted_proxy_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_loopback() || v4.is_private() || v4.is_link_local(),
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return v4.is_loopback() || v4.is_private() || v4.is_link_local();
            }
            let seg = v6.segments();
            v6.is_loopback() || (seg[0] & 0xfe00) == 0xfc00 || (seg[0] & 0xffc0) == 0xfe80
        }
    }
}

/// Extracts the effective client IP, trusting Cloudflare / reverse-proxy headers only when
/// the direct TCP peer is a trusted loopback/private proxy (e.g. cloudflared, Caddy, Nginx, Docker).
pub fn extract_client_ip(headers: &HeaderMap, peer_addr: Option<SocketAddr>) -> IpAddr {
    let trust_forwarded = match peer_addr {
        Some(addr) => is_trusted_proxy_ip(addr.ip()),
        None => true,
    };

    if trust_forwarded {
        if let Some(cf) = headers
            .get("cf-connecting-ip")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.trim().parse::<IpAddr>().ok())
        {
            return cf;
        }
        if let Some(xff) = headers.get("x-forwarded-for").and_then(|v| v.to_str().ok()) {
            if let Some(first) = xff
                .split(',')
                .next()
                .and_then(|s| s.trim().parse::<IpAddr>().ok())
            {
                return first;
            }
        }
        if let Some(real_ip) = headers
            .get("x-real-ip")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.trim().parse::<IpAddr>().ok())
        {
            return real_ip;
        }
    }

    peer_addr
        .map(|a| a.ip())
        .unwrap_or(IpAddr::V4(Ipv4Addr::LOCALHOST))
}

#[derive(Default)]
struct LoginState {
    attempts: VecDeque<Instant>,
    failures: VecDeque<Instant>,
    locked_until: Option<Instant>,
}

pub struct SecurityGuard {
    pub setup_token: String,
    pub form_secret: Vec<u8>,
    login_states: Mutex<HashMap<IpAddr, LoginState>>,
    rate_windows: Mutex<HashMap<String, VecDeque<Instant>>>,
    turnstile_used: Mutex<HashMap<String, Instant>>,
    mcp_token_flash: Mutex<HashMap<String, (String, Instant)>>,
}

impl Default for SecurityGuard {
    fn default() -> Self {
        Self::new()
    }
}

impl SecurityGuard {
    pub fn new() -> Self {
        Self {
            setup_token: random_hex(16),
            form_secret: random_hex(32).into_bytes(),
            login_states: Mutex::new(HashMap::new()),
            rate_windows: Mutex::new(HashMap::new()),
            turnstile_used: Mutex::new(HashMap::new()),
            mcp_token_flash: Mutex::new(HashMap::new()),
        }
    }

    pub fn check_login_allowed(&self, ip: IpAddr) -> Result<(), u64> {
        let now = Instant::now();
        let mut map = match self.login_states.lock() {
            Ok(g) => g,
            Err(_) => return Ok(()),
        };

        if map.len() >= MAX_TRACKED_KEYS {
            map.retain(|_, st| {
                st.locked_until.is_some_and(|u| u > now)
                    || st
                        .failures
                        .back()
                        .is_some_and(|t| now.duration_since(*t) < LOGIN_FAIL_WINDOW)
                    || st
                        .attempts
                        .back()
                        .is_some_and(|t| now.duration_since(*t) < LOGIN_REQ_WINDOW)
            });
            if map.len() >= MAX_TRACKED_KEYS {
                if let Some(first_key) = map.keys().next().copied() {
                    map.remove(&first_key);
                }
            }
        }

        let entry = map.entry(ip).or_default();
        if let Some(until) = entry.locked_until {
            if until > now {
                return Err(until.duration_since(now).as_secs().max(1));
            }
            entry.locked_until = None;
            entry.failures.clear();
        }

        while let Some(&front) = entry.attempts.front() {
            if now.duration_since(front) >= LOGIN_REQ_WINDOW {
                entry.attempts.pop_front();
            } else {
                break;
            }
        }
        if entry.attempts.len() >= LOGIN_MAX_REQS_PER_MIN {
            let oldest = entry.attempts.front().copied().unwrap_or(now);
            let wait = LOGIN_REQ_WINDOW
                .saturating_sub(now.duration_since(oldest))
                .as_secs()
                .max(1);
            return Err(wait);
        }
        entry.attempts.push_back(now);
        Ok(())
    }

    /// Records a failed login attempt. Returns `true` if the IP is now locked out.
    pub fn record_login_failure(&self, ip: IpAddr) -> bool {
        let now = Instant::now();
        let mut map = match self.login_states.lock() {
            Ok(g) => g,
            Err(_) => return false,
        };
        let entry = map.entry(ip).or_default();
        while let Some(&front) = entry.failures.front() {
            if now.duration_since(front) >= LOGIN_FAIL_WINDOW {
                entry.failures.pop_front();
            } else {
                break;
            }
        }
        entry.failures.push_back(now);
        if entry.failures.len() >= LOGIN_MAX_FAILURES {
            entry.locked_until = Some(now + LOGIN_LOCKOUT_DURATION);
            return true;
        }
        false
    }

    pub fn clear_login_failures(&self, ip: IpAddr) {
        if let Ok(mut map) = self.login_states.lock() {
            if let Some(entry) = map.get_mut(&ip) {
                entry.failures.clear();
                entry.locked_until = None;
            }
        }
    }

    /// Sliding-window rate limit. Returns `true` if allowed, `false` if limit exceeded.
    pub fn check_rate_limit(
        &self,
        bucket: &str,
        key: &str,
        max_hits: usize,
        window: Duration,
    ) -> bool {
        let now = Instant::now();
        let full_key = format!("{bucket}:{key}");
        let mut map = match self.rate_windows.lock() {
            Ok(g) => g,
            Err(_) => return true,
        };

        if map.len() >= MAX_TRACKED_KEYS && !map.contains_key(&full_key) {
            map.retain(|_, dq| dq.back().is_some_and(|t| now.duration_since(*t) < window));
            if map.len() >= MAX_TRACKED_KEYS {
                if let Some(oldest_key) = map.keys().next().cloned() {
                    map.remove(&oldest_key);
                }
            }
        }

        let dq = map.entry(full_key).or_default();
        while let Some(&front) = dq.front() {
            if now.duration_since(front) >= window {
                dq.pop_front();
            } else {
                break;
            }
        }
        if dq.len() >= max_hits {
            return false;
        }
        dq.push_back(now);
        true
    }

    pub fn is_turnstile_token_used(&self, raw_token: &str) -> bool {
        let now = Instant::now();
        let hash = sha256_hex(raw_token);
        let Ok(mut map) = self.turnstile_used.lock() else {
            return false;
        };
        if let Some(&exp) = map.get(&hash) {
            if exp > now {
                return true;
            }
            map.remove(&hash);
        }
        false
    }

    /// Marks a Turnstile token as redeemed. Returns `false` if already redeemed (replay).
    pub fn mark_turnstile_token_used(&self, raw_token: &str) -> bool {
        let now = Instant::now();
        let hash = sha256_hex(raw_token);
        let Ok(mut map) = self.turnstile_used.lock() else {
            return true;
        };
        if map.len() >= MAX_TRACKED_KEYS {
            map.retain(|_, exp| *exp > now);
            if map.len() >= MAX_TRACKED_KEYS {
                if let Some(k) = map.keys().next().cloned() {
                    map.remove(&k);
                }
            }
        }
        if let Some(&exp) = map.get(&hash) {
            if exp > now {
                return false;
            }
        }
        map.insert(hash, now + TURNSTILE_REPLAY_TTL);
        true
    }

    pub fn put_mcp_token_flash(&self, session_hash: &str, raw_token: String) {
        let now = Instant::now();
        if let Ok(mut map) = self.mcp_token_flash.lock() {
            map.retain(|_, (_, exp)| *exp > now);
            if map.len() >= 1000 {
                map.clear();
            }
            map.insert(session_hash.to_string(), (raw_token, now + MCP_FLASH_TTL));
        }
    }

    pub fn take_mcp_token_flash(&self, session_hash: &str) -> Option<String> {
        let now = Instant::now();
        let mut map = self.mcp_token_flash.lock().ok()?;
        let (tok, exp) = map.remove(session_hash)?;
        if exp > now {
            Some(tok)
        } else {
            None
        }
    }
}

/// Canonical Cloudflare Turnstile Siteverify response validator.
/// Enforces `success == true`, exact `action`, and case-insensitive `hostname` allowlist match.
pub fn validate_turnstile_siteverify_response(
    body: &str,
    expected_action: &str,
    expected_hostnames: &[String],
) -> Result<(), String> {
    if expected_hostnames.is_empty() {
        return Err("No expected Turnstile hostnames configured".to_string());
    }
    let v: serde_json::Value =
        serde_json::from_str(body).map_err(|_| "Invalid JSON from Turnstile siteverify".to_string())?;
    if v.get("success").and_then(|s| s.as_bool()) != Some(true) {
        let codes = v
            .get("error-codes")
            .and_then(|c| c.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|x| x.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            })
            .unwrap_or_default();
        return Err(if codes.is_empty() {
            "Turnstile verification returned success=false".to_string()
        } else {
            format!("Turnstile verification failed: {codes}")
        });
    }

    let action = v.get("action").and_then(|a| a.as_str()).unwrap_or("");
    if action != expected_action {
        return Err(format!(
            "Turnstile action mismatch (expected '{expected_action}', got '{action}')"
        ));
    }

    let hostname = v.get("hostname").and_then(|h| h.as_str()).unwrap_or("");
    let host_ok = !hostname.is_empty()
        && expected_hostnames
            .iter()
            .any(|allowed| allowed.eq_ignore_ascii_case(hostname));
    if !host_ok {
        return Err(format!("Turnstile hostname mismatch ('{hostname}')"));
    }

    Ok(())
}

//! Regression tests for the January 2027 security review findings
//! (IP spoofing, login throttling, open redirect, reschedule/cancel abuse, login CSRF, SSRF gaps).

use std::net::{IpAddr, SocketAddr};
use std::time::Duration as StdDuration;

use axum::http::{HeaderMap, HeaderValue};
use chrono::{DateTime, Duration, Utc};
use rustcal::db::Database;
use rustcal::security::{
    extract_client_ip, issue_booking_form_guard, normalize_email_for_rate_limit, now_unix_secs,
    SecurityGuard, TrustedProxy,
};
use rustcal::AppState;

fn peer(ip: &str) -> Option<SocketAddr> {
    Some(SocketAddr::new(ip.parse().unwrap(), 50000))
}

fn headers(pairs: &[(&'static str, &str)]) -> HeaderMap {
    let mut h = HeaderMap::new();
    for (k, v) in pairs {
        h.insert(*k, HeaderValue::from_str(v).unwrap());
    }
    h
}

fn ip(s: &str) -> IpAddr {
    s.parse().unwrap()
}

// ---------- H1: client IP extraction ----------

#[test]
fn client_ip_ignores_forwarded_headers_by_default() {
    let h = headers(&[
        ("x-forwarded-for", "1.2.3.4"),
        ("cf-connecting-ip", "5.6.7.8"),
        ("x-real-ip", "9.9.9.9"),
    ]);
    assert_eq!(
        extract_client_ip(&h, peer("127.0.0.1"), TrustedProxy::None),
        ip("127.0.0.1")
    );
    assert_eq!(
        extract_client_ip(&h, peer("172.17.0.1"), TrustedProxy::None),
        ip("172.17.0.1")
    );
}

#[test]
fn client_ip_cloudflare_mode_trusts_only_cf_header_from_local_proxy() {
    let h = headers(&[("x-forwarded-for", "1.2.3.4"), ("cf-connecting-ip", "5.6.7.8")]);
    assert_eq!(
        extract_client_ip(&h, peer("127.0.0.1"), TrustedProxy::Cloudflare),
        ip("5.6.7.8")
    );
    // XFF alone is never trusted in Cloudflare mode
    let xff_only = headers(&[("x-forwarded-for", "1.2.3.4")]);
    assert_eq!(
        extract_client_ip(&xff_only, peer("127.0.0.1"), TrustedProxy::Cloudflare),
        ip("127.0.0.1")
    );
    // Public peer (origin hit directly, bypassing the tunnel) is never trusted
    assert_eq!(
        extract_client_ip(&h, peer("203.0.113.9"), TrustedProxy::Cloudflare),
        ip("203.0.113.9")
    );
}

#[test]
fn client_ip_xff_mode_uses_rightmost_hops_not_client_supplied_leftmost() {
    // Attacker sends "X-Forwarded-For: 6.6.6.6"; nginx appends the real client 198.51.100.4
    let h = headers(&[("x-forwarded-for", "6.6.6.6, 198.51.100.4")]);
    assert_eq!(
        extract_client_ip(&h, peer("127.0.0.1"), TrustedProxy::XForwardedFor { hops: 1 }),
        ip("198.51.100.4")
    );
    // Two proxies (CDN -> nginx -> app)
    let h2 = headers(&[("x-forwarded-for", "6.6.6.6, 198.51.100.4, 10.0.0.2")]);
    assert_eq!(
        extract_client_ip(&h2, peer("127.0.0.1"), TrustedProxy::XForwardedFor { hops: 2 }),
        ip("198.51.100.4")
    );
    // CF-Connecting-IP is ignored in XFF mode (Caddy/nginx pass it through untouched)
    let h3 = headers(&[("cf-connecting-ip", "6.6.6.6"), ("x-forwarded-for", "198.51.100.4")]);
    assert_eq!(
        extract_client_ip(&h3, peer("127.0.0.1"), TrustedProxy::XForwardedFor { hops: 1 }),
        ip("198.51.100.4")
    );
}

#[test]
fn trusted_proxy_parses_config_values() {
    assert_eq!("".parse::<TrustedProxy>().unwrap(), TrustedProxy::None);
    assert_eq!("none".parse::<TrustedProxy>().unwrap(), TrustedProxy::None);
    assert_eq!("cloudflare".parse::<TrustedProxy>().unwrap(), TrustedProxy::Cloudflare);
    assert_eq!(
        "xff".parse::<TrustedProxy>().unwrap(),
        TrustedProxy::XForwardedFor { hops: 1 }
    );
    assert_eq!(
        "xff:2".parse::<TrustedProxy>().unwrap(),
        TrustedProxy::XForwardedFor { hops: 2 }
    );
    assert!("xff:0".parse::<TrustedProxy>().is_err());
    assert!("bogus".parse::<TrustedProxy>().is_err());
}

// ---------- H1 / L2: global login throttle ----------

#[test]
fn global_login_throttle_slows_distributed_bruteforce() {
    let guard = SecurityGuard::new();
    for i in 0..10u8 {
        let addr = IpAddr::from([198, 51, 100, i]);
        assert!(guard.check_login_allowed(addr).is_ok());
        guard.record_login_failure(addr);
    }
    // Fresh IPs are throttled right after the burst (global, not per-IP)...
    assert!(guard.check_login_allowed(ip("203.0.113.1")).is_err());
    assert!(guard.check_login_allowed(ip("203.0.113.2")).is_err());
    // ...but the owner is never hard-locked: after the slowdown interval one attempt goes through
    std::thread::sleep(StdDuration::from_millis(5100));
    assert!(guard.check_login_allowed(ip("203.0.113.3")).is_ok());
    assert!(guard.check_login_allowed(ip("203.0.113.4")).is_err());
}

// ---------- M3: email normalization ----------

#[test]
fn email_rate_limit_key_strips_plus_tags_and_case() {
    assert_eq!(normalize_email_for_rate_limit("Victim+1@Corp.COM"), "victim@corp.com");
    assert_eq!(normalize_email_for_rate_limit(" victim@corp.com "), "victim@corp.com");
    assert_eq!(normalize_email_for_rate_limit("v.i.c+x@gmail.com"), "vic@gmail.com");
}

// ---------- L6: SSRF embedded IPv4 ----------

#[test]
fn ssrf_blocks_nat64_6to4_teredo_and_ietf_protocol_ranges() {
    use rustcal::outbound::is_non_global_ip;
    assert!(is_non_global_ip(ip("64:ff9b::7f00:1"))); // NAT64 127.0.0.1
    assert!(is_non_global_ip(ip("64:ff9b::a9fe:a9fe"))); // NAT64 169.254.169.254
    assert!(is_non_global_ip(ip("2002:7f00:1::1"))); // 6to4 127.0.0.1
    assert!(is_non_global_ip(ip("2002:a00:1::1"))); // 6to4 10.0.0.1
    assert!(is_non_global_ip(ip("2001:0:4136:e378::1"))); // Teredo
    assert!(is_non_global_ip(ip("192.0.0.8"))); // IETF protocol assignments
    assert!(!is_non_global_ip(ip("64:ff9b::808:808"))); // NAT64 8.8.8.8 is public
    assert!(!is_non_global_ip(ip("2606:4700:4700::1111")));
}

// ---------- M3: idempotent cancel ----------

#[test]
fn cancelling_an_already_cancelled_booking_is_a_noop() {
    let mut db = Database::open_in_memory().unwrap();
    let start = next_weekday_utc(10);
    let booking = db
        .create_booking_atomic(
            rustcal::db::NewBookingRequest {
                meeting_slug: "30m".into(),
                guest_name: "G".into(),
                guest_email: "g@example.com".into(),
                guest_timezone: "UTC".into(),
                topic: String::new(),
                start_utc: start,
                end_utc: start + Duration::minutes(30),
                video_url: String::new(),
                sync_adapter: "none".into(),
                google_event_id: None,
                burn_link_token: None,
            },
            0,
            10,
        )
        .unwrap();
    assert!(db
        .cancel_confirmed_booking_by_manage_token(&booking.manage_token)
        .unwrap()
        .is_some());
    assert!(db
        .cancel_confirmed_booking_by_manage_token(&booking.manage_token)
        .unwrap()
        .is_none());
}

fn next_weekday_utc(hour: u32) -> DateTime<Utc> {
    use chrono::{Datelike, TimeZone, Weekday};
    let mut d = Utc::now().date_naive() + Duration::days(2);
    while matches!(d.weekday(), Weekday::Sat | Weekday::Sun) {
        d += Duration::days(1);
    }
    Utc.from_utc_datetime(&d.and_hms_opt(hour, 0, 0).unwrap())
}

// ---------- HTTP-level tests ----------

struct TestServer {
    base: String,
    state: AppState,
    client: reqwest::Client,
    handle: tokio::task::JoinHandle<()>,
}

impl Drop for TestServer {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

async fn spawn_server(mode: TrustedProxy) -> TestServer {
    spawn_server_with_url(mode, "http://127.0.0.1").await
}

async fn spawn_server_with_url(mode: TrustedProxy, public_url: &str) -> TestServer {
    let db = Database::open_in_memory().unwrap();
    db.ensure_public_url(public_url).unwrap();
    db.bootstrap_admin_password("CorrectHorseBattery1").unwrap();
    let state = AppState::with_trusted_proxy(db, mode);
    let app = rustcal::web::router(state.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let _ = axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await;
    });
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(StdDuration::from_secs(20))
        .build()
        .unwrap();
    TestServer {
        base: format!("http://{addr}"),
        state,
        client,
        handle,
    }
}

fn extract_input_val(html: &str, name: &str) -> String {
    let needle = format!(r#"name="{name}" value=""#);
    let idx = html.find(&needle).expect("input needle");
    let rest = &html[idx + needle.len()..];
    rest[..rest.find('"').unwrap()].to_string()
}

fn all_slot_values(html: &str) -> Vec<String> {
    let needle = r#"name="slot" value=""#;
    let mut out = Vec::new();
    let mut rest = html;
    while let Some(idx) = rest.find(needle) {
        rest = &rest[idx + needle.len()..];
        let v = rest[..rest.find('"').unwrap()].to_string();
        if !out.contains(&v) {
            out.push(v);
        }
    }
    out
}

#[tokio::test]
async fn login_lockout_cannot_be_bypassed_by_rotating_x_forwarded_for() {
    let srv = spawn_server(TrustedProxy::None).await;
    for i in 0..5 {
        let r = srv
            .client
            .post(format!("{}/admin/login", srv.base))
            .header("x-forwarded-for", format!("10.9.{i}.1"))
            .header("cf-connecting-ip", format!("198.51.100.{i}"))
            .form(&[("password", "wrong")])
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 401);
    }
    let r = srv
        .client
        .post(format!("{}/admin/login", srv.base))
        .header("x-forwarded-for", "203.0.113.77")
        .form(&[("password", "CorrectHorseBattery1")])
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 429, "spoofed XFF must not reset the lockout");
}

#[tokio::test]
async fn login_rejects_cross_site_form_post() {
    let srv = spawn_server(TrustedProxy::None).await;
    let r = srv
        .client
        .post(format!("{}/admin/login", srv.base))
        .header("origin", "https://evil.example")
        .header("sec-fetch-site", "cross-site")
        .form(&[("password", "CorrectHorseBattery1")])
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 403);
}

#[tokio::test]
async fn booking_post_with_encoded_slash_or_crlf_slug_never_redirects_offsite() {
    let srv = spawn_server(TrustedProxy::None).await;
    for path in ["/%2Fevil.example/book", "/%2F%2Fevil.example/book", "/a%0d%0aX:1/book"] {
        let r = srv
            .client
            .post(format!("{}{path}", srv.base))
            .form(&[("form_guard", "x"), ("slot", "x"), ("guest_timezone", "UTC")])
            .send()
            .await
            .unwrap_or_else(|e| panic!("{path}: connection dropped (handler panic?): {e}"));
        assert_eq!(r.status(), 404, "{path}");
        assert!(r.headers().get("location").is_none(), "{path}");
    }
}

#[tokio::test]
async fn reschedule_cannot_extend_booking_via_a_longer_meeting_type() {
    let srv = spawn_server(TrustedProxy::None).await;
    srv.state
        .db
        .lock()
        .unwrap()
        .upsert_meeting_type("2h", "Long", 120, "Meet", "")
        .unwrap();

    let html = srv
        .client
        .get(format!("{}/30m?tz=UTC", srv.base))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    let slot = extract_input_val(&html, "slot");
    let guard = extract_input_val(&html, "form_guard");
    let r = srv
        .client
        .post(format!("{}/30m/book", srv.base))
        .form(&[
            ("slot", slot.as_str()),
            ("guest_timezone", "UTC"),
            ("form_guard", guard.as_str()),
            ("guest_name", "Guest"),
            ("guest_email", "guest@example.com"),
        ])
        .send()
        .await
        .unwrap();
    let loc = r.headers().get("location").unwrap().to_str().unwrap().to_string();
    let manage = loc.strip_prefix("/b/").expect("booking created").to_string();

    let html2h = srv
        .client
        .get(format!("{}/2h?tz=UTC&reschedule={manage}", srv.base))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    let slots2h = all_slot_values(&html2h);
    let target = slots2h
        .iter()
        .find(|s| **s != slot)
        .cloned()
        .unwrap_or_else(|| slots2h[0].clone());
    let guard2h = issue_booking_form_guard(&srv.state.security.form_secret, "2h", now_unix_secs());
    let _ = srv
        .client
        .post(format!("{}/2h/book", srv.base))
        .form(&[
            ("slot", target.as_str()),
            ("guest_timezone", "UTC"),
            ("form_guard", guard2h.as_str()),
            ("reschedule_token", manage.as_str()),
        ])
        .send()
        .await
        .unwrap();

    let b = srv
        .state
        .db
        .lock()
        .unwrap()
        .get_booking_by_manage_token(&manage)
        .unwrap()
        .unwrap();
    assert_eq!(b.meeting_slug, "30m");
    assert_eq!((b.end_utc - b.start_utc).num_minutes(), 30);
}

#[tokio::test]
async fn reschedules_are_limited_per_booking() {
    let srv = spawn_server(TrustedProxy::None).await;
    let html = srv
        .client
        .get(format!("{}/30m?tz=UTC", srv.base))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    let slot = extract_input_val(&html, "slot");
    let guard = extract_input_val(&html, "form_guard");
    let r = srv
        .client
        .post(format!("{}/30m/book", srv.base))
        .form(&[
            ("slot", slot.as_str()),
            ("guest_timezone", "UTC"),
            ("form_guard", guard.as_str()),
            ("guest_name", "Guest"),
            ("guest_email", "guest@example.com"),
        ])
        .send()
        .await
        .unwrap();
    let loc = r.headers().get("location").unwrap().to_str().unwrap().to_string();
    let manage = loc.strip_prefix("/b/").unwrap().to_string();

    let far = (Utc::now() + Duration::days(3650)).to_rfc3339();
    let mut last_loc = String::new();
    for _ in 0..4 {
        let r = srv
            .client
            .post(format!("{}/30m/book", srv.base))
            .form(&[
                ("slot", far.as_str()),
                ("guest_timezone", "UTC"),
                ("form_guard", guard.as_str()),
                ("reschedule_token", manage.as_str()),
            ])
            .send()
            .await
            .unwrap();
        last_loc = r
            .headers()
            .get("location")
            .map(|v| v.to_str().unwrap().to_string())
            .unwrap_or_default();
    }
    assert!(
        last_loc.contains("Too%20many%20reschedule"),
        "4th reschedule must be rate limited, got {last_loc}"
    );
}

#[tokio::test]
async fn setup_requires_twelve_character_password() {
    let db = Database::open_in_memory().unwrap();
    let state = AppState::new(db);
    let token = state.security.setup_token.clone();
    let app = rustcal::web::router(state.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let h = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let r = client
        .post(format!("http://{addr}/setup"))
        .form(&[
            ("setup_token", token.as_str()),
            ("host_name", "Owner"),
            ("host_email", "owner@example.com"),
            ("host_timezone", "Europe/Berlin"),
            ("public_base_url", "https://meet.example.com"),
            ("password", "Short12345"),
        ])
        .send()
        .await
        .unwrap();
    assert!(!r.status().is_redirection());
    assert!(!state.db.lock().unwrap().get_settings().unwrap().initialized);
    h.abort();
}

// ---------- L4: admin session 24h idle timeout, legacy migration, and __Host- cookie ----------

#[test]
fn admin_session_enforces_24h_idle_timeout_and_migrates_legacy_rows() {
    let db = Database::open_in_memory().unwrap();
    let tok_idle = db.create_admin_session().unwrap();
    let tok_active = db.create_admin_session().unwrap();
    let t0 = Utc::now();

    assert!(db.validate_admin_session(&tok_idle).unwrap());
    // 25 hours of inactivity invalidates and deletes the idle session (even though expires_at is 14d)
    assert!(
        !db.validate_admin_session_at(&tok_idle, t0 + Duration::hours(25))
            .unwrap(),
        "session idle for 25h must be rejected"
    );
    assert!(
        !db.validate_admin_session_at(&tok_idle, t0 + Duration::hours(1))
            .unwrap(),
        "expired idle session must be removed from DB"
    );

    // Activity at +12h refreshes last_active_at, so +25h from creation (+13h from last activity) stays valid
    assert!(
        db.validate_admin_session_at(&tok_active, t0 + Duration::hours(12))
            .unwrap()
    );
    assert!(
        db.validate_admin_session_at(&tok_active, t0 + Duration::hours(25))
            .unwrap(),
        "sliding idle window should keep active session valid at +13h since last use"
    );
    // Still rejects once 25h elapse after the +25h activity
    assert!(
        !db.validate_admin_session_at(&tok_active, t0 + Duration::hours(50))
            .unwrap()
    );

    // Legacy migration: DB with pre-existing 2-column admin_sessions table (no last_active_at)
    let tmp_path = std::env::temp_dir().join(format!(
        "rustcal-l4-migration-{}.db",
        rustcal::db::random_hex(8)
    ));
    let raw_legacy = "legacy_session_token_value_123456";
    let legacy_hash = rustcal::db::sha256_hex(raw_legacy);
    let legacy_exp = (Utc::now() + Duration::days(7)).to_rfc3339();
    {
        let conn = rusqlite::Connection::open(&tmp_path).unwrap();
        conn.execute_batch(
            "CREATE TABLE admin_sessions (
                token_hash TEXT PRIMARY KEY,
                expires_at TEXT NOT NULL
            );",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO admin_sessions (token_hash, expires_at) VALUES (?1, ?2)",
            rusqlite::params![legacy_hash, legacy_exp],
        )
        .unwrap();
    }

    let migrated = Database::open(&tmp_path).unwrap();
    assert!(
        migrated.validate_admin_session(raw_legacy).unwrap(),
        "migrated legacy session should remain valid immediately after migration"
    );
    assert!(
        !migrated
            .validate_admin_session_at(raw_legacy, Utc::now() + Duration::hours(25))
            .unwrap(),
        "migrated legacy session should also obey 24h idle timeout"
    );

    drop(migrated);
    let _ = std::fs::remove_file(&tmp_path);
    let _ = std::fs::remove_file(format!("{}-wal", tmp_path.display()));
    let _ = std::fs::remove_file(format!("{}-shm", tmp_path.display()));
}

#[tokio::test]
async fn https_login_issues_host_prefixed_secure_session_cookie() {
    let srv = spawn_server_with_url(TrustedProxy::None, "https://cal.example.com").await;

    let r_login = srv
        .client
        .post(format!("{}/admin/login", srv.base))
        .header("x-forwarded-proto", "https")
        .header("origin", "https://cal.example.com")
        .header("sec-fetch-site", "same-origin")
        .form(&[("password", "CorrectHorseBattery1")])
        .send()
        .await
        .unwrap();
    assert!(r_login.status().is_redirection());
    let set_cookie = r_login
        .headers()
        .get("set-cookie")
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    assert!(
        set_cookie.starts_with("__Host-rustcal_session="),
        "HTTPS login must set __Host-rustcal_session cookie, got: {set_cookie}"
    );
    assert!(set_cookie.contains("Path=/"));
    assert!(set_cookie.contains("HttpOnly"));
    assert!(set_cookie.contains("SameSite=Lax"));
    assert!(set_cookie.contains("Secure"));
    assert!(!set_cookie.contains("Domain="));

    let tok = set_cookie
        .split(';')
        .next()
        .unwrap()
        .strip_prefix("__Host-rustcal_session=")
        .unwrap()
        .to_string();
    let cookie_hdr = format!("__Host-rustcal_session={tok}");
    let csrf_tok = rustcal::web::csrf_token_for_session(&srv.state, &tok);

    // Authenticated GET /admin works with __Host- cookie
    let r_admin = srv
        .client
        .get(format!("{}/admin", srv.base))
        .header("cookie", &cookie_hdr)
        .send()
        .await
        .unwrap();
    assert_eq!(r_admin.status(), 200);

    // Authenticated CSRF-protected POST works with __Host- cookie
    let r_post = srv
        .client
        .post(format!("{}/admin/calendars/refresh-all", srv.base))
        .header("cookie", &cookie_hdr)
        .header("origin", "https://cal.example.com")
        .header("sec-fetch-site", "same-origin")
        .form(&[("csrf_token", csrf_tok.as_str())])
        .send()
        .await
        .unwrap();
    assert!(r_post.status().is_redirection());

    // Logout clears both __Host-rustcal_session and legacy rustcal_session
    let r_logout = srv
        .client
        .post(format!("{}/admin/logout", srv.base))
        .header("cookie", &cookie_hdr)
        .header("x-forwarded-proto", "https")
        .header("origin", "https://cal.example.com")
        .header("sec-fetch-site", "same-origin")
        .form(&[("csrf_token", csrf_tok.as_str())])
        .send()
        .await
        .unwrap();
    assert!(r_logout.status().is_redirection());
    let cleared: Vec<String> = r_logout
        .headers()
        .get_all("set-cookie")
        .iter()
        .filter_map(|v| v.to_str().ok().map(str::to_string))
        .collect();
    assert!(
        cleared
            .iter()
            .any(|c| c.starts_with("__Host-rustcal_session=;") && c.contains("Max-Age=0")),
        "logout must clear __Host-rustcal_session, got: {cleared:?}"
    );
    assert!(
        cleared
            .iter()
            .any(|c| c.starts_with("rustcal_session=;") && c.contains("Max-Age=0")),
        "logout must also clear legacy rustcal_session, got: {cleared:?}"
    );
}

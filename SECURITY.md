# Security & AI-Audit Guide

RustCal is engineered so your coding agent (or a human reviewer) can read **100% of the source code in ~2 minutes** and independently verify there are no backdoors, telemetry beacons, hidden supply-chain bundles, or unsafe memory operations.

## Security Guarantees

1. **Zero `unsafe` Rust:** Both `src/lib.rs` and `src/main.rs` enforce `#![forbid(unsafe_code)]`.
2. **Zero Node / npm Supply Chain:** All HTML templates (`templates/*.html`) are compiled into the binary by `askama`. CSS (`static/app.css`) and Vanilla JS (`static/app.js`) are embedded via `include_str!`. Zero third-party trackers; optional Cloudflare Turnstile (`challenges.cloudflare.com`) loads only on guest booking forms when explicitly enabled by the owner.
3. **100% Parameterized SQLite Queries & `0600` Permissions:** Every SQL query in `src/db.rs` uses `rusqlite::params![]` — no string-interpolated SQL. On Unix, `Database::open` restricts `rustcal.db` (and `-wal`/`-shm` sidecars) to mode `0600`.
4. **Argon2id Passwords, Brute-Force Lockout & Hashed Tokens:**
   - Admin passwords are hashed with **Argon2id** (`argon2` crate) and verified on Tokio's blocking threadpool outside the SQLite mutex (legacy `sha256$` hashes auto-upgrade on login).
   - `POST /admin/login` enforces same-origin checks (login CSRF), per-IP sliding-window throttling, a 15-minute per-IP lockout after 5 failed attempts, and a global brake (one attempt per 5 s after 10 failures from any IPs within 15 minutes). Argon2id work is capped at 4 concurrent operations. First-run `/setup` requires a one-time random token printed to server startup logs unless `RUSTCAL_ADMIN_PASSWORD` is provided, and requires at least 12 characters.
   - Client IPs come from the TCP peer unless `RUSTCAL_TRUSTED_PROXY` is set to `cloudflare` (`CF-Connecting-IP`) or `xff[:N]` (rightmost `X-Forwarded-For` hops). Headers are honoured only from loopback/private peers, so clients cannot spoof their way past rate limits.
   - Guest abuse limits: reschedules stay within the original meeting type and are capped at 3 per booking per day; repeated cancels do not re-send notifications; per-email limits normalize `+tags` and Gmail dots; validated new bookings are capped at 20 per hour globally; malformed slugs are rejected before any redirect.
   - Admin session cookies use `__Host-rustcal_session` (`Path=/; HttpOnly; SameSite=Lax; Secure`) over HTTPS (falling back to `rustcal_session` on local HTTP dev), are stored only as SHA-256 hashes in `admin_sessions`, enforce a 24-hour sliding idle timeout (14-day max lifetime), and are invalidated on password change.
   - Scoped MCP bearer tokens (`rc_live_...`) are delivered once via an in-memory session flash (never in redirect query strings) and stored only as SHA-256 hashes in `mcp_tokens`, with IP rate limiting on `/mcp`.
5. **CSRF, OAuth `state`, & HTTP Security Headers:**
   - All `POST /admin/*` routes are protected by centralized session-bound HMAC-SHA256 CSRF middleware plus `Origin` / `Sec-Fetch-Site` checks.
   - Google OAuth (`/admin/google/connect` → `/admin/google/callback`) verifies an `HttpOnly` nonce cookie + session-bound HMAC `state` parameter.
   - Guest cancellations (`POST /b/:manage_token/cancel`) require a per-booking HMAC CSRF token.
   - Global middleware enforces `Content-Security-Policy`, `X-Frame-Options: DENY`, `X-Content-Type-Options: nosniff`, `Referrer-Policy: same-origin`, `Cross-Origin-Opener-Policy: same-origin`, and `Strict-Transport-Security` (over HTTPS). Uploaded SVG logos, avatars, and wallpapers are served with `Content-Security-Policy: default-src 'none'; style-src 'unsafe-inline'`.
6. **Bot Protection (Cloudflare Turnstile + Defense in Depth) & Schedule Integrity:**
   - Guest slot bookings (`POST /:slug/book`) support **Cloudflare Turnstile** with canonical server-side Siteverify (`https://challenges.cloudflare.com/turnstile/v0/siteverify`) enforcing `success == true`, `action == "book"`, exact hostname allowlist matching (stripping `localhost`/`127.0.0.1` in production HTTPS), and single-use replay prevention.
   - Defense-in-depth layers run even without Turnstile: offscreen honeypot, stateless HMAC-signed `form_guard` token, per-IP and per-email rate limits, strict `lettre::Address` email validation + input length bounds, single-flight external calendar sync deduplication, and authoritative schedule/horizon verification against `compute_slots_for_date` inside `BEGIN IMMEDIATE` SQLite transactions (enforcing `daily_cap` in the host's local timezone for both new bookings and reschedules).
   - Generated `.ics` invites sanitize and escape CRLF/property injection across all fields and use a domain-qualified RFC 5545 `UID` (`RC-...@<public-domain>`). Outbound emails set an explicit sender-domain `Message-ID`, use iMIP `multipart/alternative` (`text/plain` + clean zero-tracker `text/html` + inline `text/calendar`), assign per-recipient `Reply-To`, and deduplicate guest invites when Google Calendar `sendUpdates=all` is active.
7. **DNS-Pinned Outbound Network Guard (`src/outbound.rs`):** Every outbound HTTP request goes through `OutboundClient`, which requires HTTPS, disables blind HTTP redirects (validating up to 3 HTTPS hops on `.ics` feeds), resolves and pins public IPs before connecting to user `.ics` hosts (blocking DNS rebinding, IPv4/IPv6 loopback/private/ULA/link-local/CGNAT, `192.0.0.0/24`, IPv4-mapped IPv6 like `::ffff:127.0.0.1`, NAT64 `64:ff9b::/96`, 6to4 `2002::/16`, and Teredo `2001:0::/32`), enforces a 2 MB response body cap, validates SMTP hosts before connecting, restricts calls strictly to `api.resend.com`, `api.telegram.org`, `oauth2.googleapis.com`, `www.googleapis.com`, `gmail.googleapis.com`, `challenges.cloudflare.com`, and the owner's configured `.ics` hosts, and logs events to `outbound_audit` and `security_audit`.
8. **Secrets at Rest:** Admin passwords (Argon2id), session cookies (SHA-256), and MCP tokens (SHA-256) are stored strictly as one-way hashes. Outbound integration credentials (Google OAuth refresh tokens, Resend/SMTP/Telegram/Turnstile keys) are stored in `rustcal.db` (enforced mode `0600` on Unix) so the binary can call those services — protect database backups with `0600` permissions or encryption.

## Complete Source Map

| File | Responsibility |
|------|----------------|
| `src/main.rs` | CLI (`serve`, `mcp`, `token create`), Turnstile/admin env bootstrap, and graceful shutdown |
| `src/lib.rs` | Crate root (`#![forbid(unsafe_code)]`) and `AppState` |
| `src/security.rs` | HMAC-SHA256 CSRF/OAuth/form-guard tokens, trusted proxy IP extraction, rate limiters, login lockout, Turnstile validator |
| `src/db.rs` | SQLite WAL schema (`0600`), migrations, Argon2id hashing, validation, atomic booking transactions, audit tables |
| `src/outbound.rs` | Strict HTTPS outbound host allowlist + redirect/DNS-rebinding/IPv6 SSRF protection + 2 MB body cap |
| `src/ics.rs` | RFC 5545 `.ics` invite generator (CRLF-safe) and bounded `.ics` busy-feed parser |
| `src/slots.rs` | Timezone-aware slot calculation, buffers, daily cap, evening overrides |
| `src/providers.rs` | Hybrid Simple ↔ Advanced calendar/video/notification adapters + Turnstile Siteverify |
| `src/mcp.rs` | Native MCP JSON-RPC 2.0 server (`stdio` and Streamable HTTP `/mcp`) |
| `src/web.rs` | Axum HTTP routes, security headers & CSRF middleware, `__Host-` session auth, Askama SSR view models |
| `tests/integration.rs` | End-to-end HTTP, slot engine, multi-calendar, Turnstile, and MCP integration suite |
| `tests/security_hardening.rs` | Regression tests for proxy IP trust, brute-force throttle, redirects, reschedule/cancel abuse, `__Host-` sessions & 24h idle timeout, and SSRF |
| `tests/email_deliverability.rs` | Tests for sender-domain `Message-ID`, iMIP `multipart/alternative`, domain `.ics` `UID`, and Google Calendar invite deduplication |

## 2-Minute Agent Audit Checklist

```bash
# 1. Verify zero unsafe Rust blocks across the crate (#![forbid(unsafe_code)])
grep -rn "unsafe" src/

# 2. Verify only local app.js and optional Cloudflare Turnstile script appear in templates
grep -rn "<script" templates/

# 3. Verify all outbound HTTP goes through OutboundClient
grep -rn "reqwest::" src/

# 4. Run full compiler checks and security/integration test suite
cargo check --all-targets
cargo test
```

# Security & AI-Audit Guide

RustCal is engineered so your coding agent (or a human reviewer) can read **100% of the source code in ~2 minutes** and independently verify there are no backdoors, telemetry beacons, hidden supply-chain bundles, or unsafe memory operations.

## Security Guarantees

1. **Zero `unsafe` Rust:** Both `src/lib.rs` and `src/main.rs` enforce `#![forbid(unsafe_code)]`.
2. **Zero Node / npm Supply Chain:** All HTML templates (`templates/*.html`) are compiled into the binary by `askama`. CSS (`static/app.css`) and ~100 lines of Vanilla JS (`static/app.js`) are embedded via `include_str!`. Zero third-party frontend scripts or trackers.
3. **100% Parameterized SQLite Queries:** Every SQL query in `src/db.rs` uses `rusqlite::params![]` — no string-interpolated SQL.
4. **Hashed Secrets & Tokens:**
   - Admin password is stored salted and stretched (`sha256$<salt>$<digest>`) and compared in constant time.
   - Admin session cookies are `HttpOnly; SameSite=Lax`, stored only as SHA-256 hashes in `admin_sessions`.
   - Scoped MCP bearer tokens (`rc_live_...`) are shown once on creation and stored only as SHA-256 hashes in `mcp_tokens`.
5. **Transactional Double-Booking & Burn-Link Guard:** Booking creation and 1-time invite redemption run inside a SQLite `BEGIN IMMEDIATE` transaction.
6. **Audited Outbound Network Guard (`src/outbound.rs`):** Every outbound HTTP request goes through `OutboundClient`, which requires HTTPS, blocks loopback/private/link-local SSRF IPs (`127.0.0.1`, `169.254.169.254`, `10.0.0.0/8`, `localhost`), restricts calls strictly to `api.resend.com`, `api.telegram.org`, `oauth2.googleapis.com`, `www.googleapis.com`, and the owner's configured `.ics` host, and logs denied attempts to the `outbound_audit` table.

## Complete Source Map

| File | Responsibility |
|------|----------------|
| `src/main.rs` | CLI (`serve`, `mcp`, `token create`) and graceful shutdown |
| `src/lib.rs` | Crate root (`#![forbid(unsafe_code)]`) and `AppState` |
| `src/db.rs` | SQLite WAL schema, migrations, hashing, atomic booking transactions |
| `src/outbound.rs` | Strict HTTPS outbound host allowlist + SSRF protection + audit logging |
| `src/ics.rs` | RFC 5545 `.ics` invite generator and Simple Mode `.ics` busy-feed parser |
| `src/slots.rs` | Timezone-aware slot calculation, buffers, daily cap, evening overrides |
| `src/providers.rs` | Hybrid Simple ↔ Advanced calendar/video/notification adapters |
| `src/mcp.rs` | Native MCP JSON-RPC 2.0 server (`stdio` and Streamable HTTP `/mcp`) |
| `src/web.rs` | Axum HTTP routes, session auth, Askama SSR view models |

## 2-Minute Agent Audit Checklist

```bash
# 1. Verify zero unsafe blocks across the crate
grep -rn "unsafe" src/

# 2. Verify zero external scripts or trackers in templates
grep -rn "<script" templates/

# 3. Verify all outbound HTTP goes through OutboundClient
grep -rn "reqwest::" src/

# 4. Run full compiler lints and test suite
cargo clippy --all-targets -- -D warnings
cargo test
```

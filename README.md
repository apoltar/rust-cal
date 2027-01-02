# RustCal

**Ultra-fast, single-binary, AI-auditable self-hosted Calendly in Rust + SQLite — with Hybrid Calendar Sync and a built-in MCP Server.**

RustCal is built for AI enthusiasts and indie builders who want to hand a compact, readable repository to their coding agent for an independent 2-minute security review, deploy it to their own domain in one shot, and control their schedule directly from Claude, Cursor, or Antigravity.

## Why RustCal?

1. **100% AI-Auditable & Agent-Deployable (`#![forbid(unsafe_code)]`, 0 npm packages):**
   Pure Rust SSR (`axum` + `askama` + bundled `rusqlite`) with embedded CSS and Vanilla JS. Zero `node_modules`, zero trackers, optional Cloudflare Turnstile bot protection, hardened `__Host-` sessions with 24h idle timeout, and a DNS-pinned outbound network allowlist (`src/outbound.rs`). See [`SECURITY.md`](SECURITY.md) and [`AGENTS.md`](AGENTS.md).
2. **Multi-Calendar Hybrid Engine (`Simple ↔ Advanced` without losing bookings):**
   SQLite WAL is the single source of truth, checking conflicts across up to **5 simultaneous calendars** (Google OAuth + private `.ics` / CalDAV feeds).
   - **Simple Mode (Zero-OAuth, 60s setup):** Read busy times from any private `.ics` / CalDAV feed, generate Jitsi or static room links, and send RFC 5545 `.ics` invites (iMIP `multipart/alternative` + sender-domain `Message-ID`) via Resend API / SMTP + optional Telegram Bot ping.
   - **Advanced Mode (Google Calendar OAuth + Auto Google Meet + Gmail Alerts):** Upgrade anytime for 2-way Google Calendar sync, unique Google Meet rooms, and instant owner alerts via Gmail API — and backfill existing SQLite bookings in 1 click. Switch back anytime with zero lost slots.
3. **1-Time Burn Links, Appearance Studio & Native MCP Server (HTTP `/mcp` & `stdio`):**
   Customize your public host directory, themes, logos, and topic colors in `/admin/appearance`. Mint single-use personalized booking links (`?t=...`) with optional evening slot overrides (`18:00–21:00`) that expire immediately after booking and turn into the meeting confirmation card. Manage everything from your AI assistant via 6 scoped MCP tools (`list_free_slots`, `create_burn_link`, `list_bookings`, `block_focus_time`, `reschedule_booking`, `upsert_meeting_type`).

## Quickstart (Local)

```bash
cargo run -- serve --bind 127.0.0.1:3000 --db ./rustcal.db --public-url http://127.0.0.1:3000
```

Open `http://127.0.0.1:3000` (using the one-time setup token printed to stderr) to complete the 1-step setup, then visit `/admin` for Bookings & Burn Links, `/admin/calendars` for Hybrid Mode, Multi-Calendar Sync & Weekly Hours, `/admin/appearance` for Public Profile & Themes, and `/admin/mcp` for copy-paste Claude/Cursor/Antigravity MCP configs.

## Deploy with Your AI Agent

Clone this repo and tell your coding agent:
> *"Read `SECURITY.md` and `AGENTS.md`, run an independent security review of the code, deploy RustCal to my VPS + Cloudflare domain, and connect its `/mcp` endpoint to my MCP config."*

See [`DEPLOY.md`](DEPLOY.md) for Linux VPS + Cloudflare Tunnel, `systemd` hardening, and Docker instructions.

## CLI Reference

```bash
rustcal serve \
  --bind 127.0.0.1:3000 \
  --db ./rustcal.db \
  --public-url https://meet.yourdomain.com \
  --trusted-proxy cloudflare   # none | cloudflare | xff | xff:<hops>
rustcal mcp --db ./rustcal.db
rustcal token create --db ./rustcal.db --name "Claude Desktop" --scopes "read:slots,read:bookings,write:burn_links,write:bookings"
```

## License

MIT — see [`LICENSE`](LICENSE).

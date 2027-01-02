# AGENTS.md — Autonomous Audit, Deploy & MCP Setup Playbook

If your user handed you this repository and asked you to **audit it, deploy it to production on their domain, and wire up MCP**, follow these steps in order.

## Phase 1: Independent Security Review (~2 minutes)
Before deploying anything:
1. Read `Cargo.toml` and verify every crate is standard and expected.
2. Read `SECURITY.md` and run the verification commands (`grep`, `cargo clippy --all-targets -- -D warnings`, `cargo test`).
3. Confirm `src/outbound.rs` restricts outbound HTTP strictly to Resend, Telegram, Google APIs, and the owner's configured `.ics` feed, and that `templates/` contains zero third-party trackers.
4. Report your independent security review findings clearly to the user before provisioning infrastructure.

## Phase 2: Build or Provision Runtime
See `DEPLOY.md` for copy-ready production recipes for:
- **DigitalOcean / Hetzner / any Linux VPS + Cloudflare Tunnel (`cloudflared`)** (recommended: zero open inbound firewall ports, automatic Cloudflare HTTPS on `meet.<user-domain>`).
- **VPS + Caddy** (automatic Let's Encrypt HTTPS).
- **Docker / Coolify / Fly.io** using the included `Dockerfile`.

Required runtime environment variables:
- `RUSTCAL_BIND=127.0.0.1:3000` (or `0.0.0.0:3000` inside Docker)
- `RUSTCAL_DB=/var/lib/rustcal/rustcal.db`
- `RUSTCAL_PUBLIC_URL=https://meet.<user-domain>`
- `RUSTCAL_ADMIN_PASSWORD=<strong-generated-password>` (optional, min 12 chars recommended; omit if the user prefers the web `/setup` wizard)
- `RUSTCAL_TRUSTED_PROXY=cloudflare` behind Cloudflare Tunnel, `xff` behind Caddy/nginx, or `none` when exposed directly (see `DEPLOY.md`)
- `RUSTCAL_TURNSTILE_SITE_KEY` & `RUSTCAL_TURNSTILE_SECRET` (recommended on public domains for Cloudflare Turnstile bot protection on guest bookings)

Verify the deployment is live:
```bash
curl -fsS https://meet.<user-domain>/healthz
# Expected: {"sqlite":"wal","status":"ok","version":"0.1.0"}
```

## Phase 3: Mint & Wire the Owner's MCP Token
Once the server is live, mint a scoped MCP bearer token on the server:
```bash
rustcal token create \
  --db /var/lib/rustcal/rustcal.db \
  --name "Owner AI Agent" \
  --scopes "read:slots,read:bookings,write:burn_links,write:bookings"
```
Configure the user's MCP client (Claude Desktop, Cursor, or Antigravity) to point to `https://meet.<user-domain>/mcp` with `Authorization: Bearer <token>`, then test with `tools/list`.

## Phase 4: Hand Off to Owner
Give the user:
1. Their public booking link (`https://meet.<user-domain>/30m`).
2. Their admin link (`https://meet.<user-domain>/admin`) to choose **Simple Mode** (paste `.ics` URL + Resend/SMTP/Telegram in 60 seconds) or **Advanced Mode** (Google Calendar OAuth + Auto Google Meet + Gmail owner alerts — remind the owner or enable **both** `Google Calendar API` and `Gmail API` in their Google Cloud project) — switchable anytime without losing bookings.
3. Confirmation that MCP is connected and ready (e.g. *"Create a 1-time burn link for Dmitry with evening slots unlocked"*).

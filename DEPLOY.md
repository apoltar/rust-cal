# Production Deployment Guide

RustCal compiles to a single native binary with an embedded SQLite WAL database. A `$4/mo` VPS (512 MB RAM) runs it effortlessly at ~14 MB RAM.

## Option A: Linux VPS (DigitalOcean / Hetzner) + Cloudflare Tunnel (Recommended)

Zero open inbound ports, zero Nginx/certbot maintenance, automatic Cloudflare HTTPS.

### 1. Build or install the binary
On the server (Ubuntu/Debian):
```bash
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y
source "$HOME/.cargo/env"
git clone https://github.com/apoltar/rust-cal.git /opt/rust-cal
cd /opt/rust-cal
cargo build --release
sudo install -m 0755 target/release/rustcal /usr/local/bin/rustcal
```

### 2. Create a hardened `systemd` unit
```bash
sudo useradd --system --home /var/lib/rustcal --shell /usr/sbin/nologin rustcal
sudo mkdir -p /var/lib/rustcal
sudo chown rustcal:rustcal /var/lib/rustcal
```

Create `/etc/systemd/system/rustcal.service`:
```ini
[Unit]
Description=RustCal Self-Hosted Scheduler
After=network-online.target
Wants=network-online.target

[Service]
User=rustcal
Group=rustcal
WorkingDirectory=/var/lib/rustcal
Environment="RUSTCAL_BIND=127.0.0.1:3000"
Environment="RUSTCAL_DB=/var/lib/rustcal/rustcal.db"
Environment="RUSTCAL_PUBLIC_URL=https://meet.yourdomain.com"
# Trust CF-Connecting-IP from the local cloudflared tunnel for per-client rate limits
Environment="RUSTCAL_TRUSTED_PROXY=cloudflare"
# Optional: enable Cloudflare Turnstile bot protection for guest slot bookings
# Environment="RUSTCAL_TURNSTILE_SITE_KEY=0x4AAAAAAA..."
# Environment="RUSTCAL_TURNSTILE_SECRET=0x4AAAAAAA..."
ExecStart=/usr/local/bin/rustcal serve
Restart=always
RestartSec=3

# Hardening
NoNewPrivileges=true
PrivateTmp=true
ProtectSystem=strict
ProtectHome=true
ReadWritePaths=/var/lib/rustcal

[Install]
WantedBy=multi-user.target
```

Enable and start:
```bash
sudo systemctl daemon-reload
sudo systemctl enable --now rustcal
curl -fsS http://127.0.0.1:3000/healthz
```

### 3. Bind your domain with Cloudflare Tunnel
Install `cloudflared`, authenticate, and route `meet.yourdomain.com` to `http://127.0.0.1:3000`:
```bash
cloudflared tunnel login
cloudflared tunnel create rustcal
cloudflared tunnel route dns rustcal meet.yourdomain.com
cloudflared tunnel run --url http://127.0.0.1:3000 rustcal
```

## Option B: Docker / Coolify

```bash
docker build -t rustcal .
docker run -d --name rustcal \
  -p 127.0.0.1:3000:3000 \
  -v rustcal_data:/data \
  -e RUSTCAL_PUBLIC_URL=https://meet.yourdomain.com \
  -e RUSTCAL_TRUSTED_PROXY=cloudflare \
  rustcal
```

Publish the port on `127.0.0.1` only and put cloudflared / Caddy / nginx in front. Set `RUSTCAL_TRUSTED_PROXY` to match that proxy (see below).

## Client IP & Reverse Proxies (`RUSTCAL_TRUSTED_PROXY`)

Login lockout and all anti-abuse rate limits are keyed by client IP. Forwarding headers can be forged by clients, so RustCal ignores them unless you opt in. Headers are only read when the direct TCP peer is loopback or a private address.

| Value | Use when | Client IP source |
|-------|----------|------------------|
| `none` (default) | RustCal is exposed directly | TCP peer address |
| `cloudflare` | Cloudflare Tunnel (`cloudflared`) or Cloudflare-proxied origin that accepts **only** Cloudflare traffic | `CF-Connecting-IP` |
| `xff` | Caddy (`reverse_proxy`) or nginx with `proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for` | Rightmost `X-Forwarded-For` entry |
| `xff:N` | N proxies in a chain (e.g. CDN -> nginx -> RustCal) | N-th entry from the right |

> Do **not** use `cloudflare` behind Caddy/nginx without Cloudflare: clients could then set `CF-Connecting-IP` themselves.
> With `none` behind a proxy, all clients share one IP bucket and a failed-login burst slows logins for everyone.

Even with IP spoofing, RustCal adds a global brake: after 10 failed admin logins in 15 minutes from any IPs, login attempts are limited to one every 5 seconds.

## Environment Variables Reference

| Variable | Default | Purpose |
|----------|---------|---------|
| `RUSTCAL_BIND` | `127.0.0.1:3000` | Listen address (`0.0.0.0:3000` inside Docker) |
| `RUSTCAL_DB` | `./rustcal.db` | Path to SQLite WAL database (auto-migrates on startup, mode `0600`) |
| `RUSTCAL_PUBLIC_URL` | `http://127.0.0.1:3000` | Canonical public URL for booking links, OAuth callbacks, and `.ics` `UID` domain |
| `RUSTCAL_TRUSTED_PROXY` | `none` | Client IP trust mode: `none`, `cloudflare`, `xff`, or `xff:<1-10>` |
| `RUSTCAL_ADMIN_PASSWORD` | *(unset)* | Headless bootstrap password (min 12 chars recommended; omit to use one-time `/setup` token) |
| `RUSTCAL_HOST_NAME` | *(unset)* | Optional host display name for headless bootstrap |
| `RUSTCAL_HOST_EMAIL` | *(unset)* | Optional owner notification email for headless bootstrap |
| `RUSTCAL_TURNSTILE_SITE_KEY` | *(unset)* | Cloudflare Turnstile site key (fallback env: `TURNSTILE_SITE_KEY`) |
| `RUSTCAL_TURNSTILE_SECRET` | *(unset)* | Cloudflare Turnstile secret key (fallback env: `TURNSTILE_SECRET`) |
| `RUSTCAL_TURNSTILE_HOSTNAMES` | *(derived from public URL)* | Comma-separated allowed hostnames for Turnstile Siteverify (fallback: `TURNSTILE_HOSTNAMES`) |

## Google Calendar + Gmail OAuth & Email Deliverability

### 1. Google Cloud Console Setup (Advanced Mode)
When creating an OAuth 2.0 Web Client for Google Calendar sync:
1. Enable **both** **Google Calendar API** (`calendar-json.googleapis.com`) **and** **Gmail API** (`gmail.googleapis.com`) in the same Google Cloud project.
   - *Why both?* Google Calendar (`sendUpdates=all`) emails external guests, but silently skips emailing the calendar organizer themselves. RustCal uses `gmail.send` to send instant booking alerts directly to your inbox without needing Resend or SMTP.
2. Add Authorized Redirect URI: `https://meet.yourdomain.com/admin/google/callback`.
3. Requested scopes: `calendar.events`, `calendar.readonly`, `gmail.send`, `userinfo.email`.
4. Save the Client ID & Secret in `/admin/calendars?stage=sync-google`, connect your Google account, and verify delivery with **Send Test Email** under `/admin/calendars?stage=delivery`.

### 2. Built-in Email Deliverability & Anti-Spam Hardening
For all emails sent directly by RustCal (Gmail API, SMTP, Resend):
- **Sender-domain `Message-ID`:** Generated explicitly as `<timestamp.rand@<sender-domain>>` so Docker container hostnames or `@localhost` never trigger spam filters.
- **Standards-compliant iMIP MIME:** Calendar invites are formatted as `multipart/mixed` → `multipart/alternative` (`text/plain` + clean zero-tracker `text/html` + inline `text/calendar; method=REQUEST|CANCEL; charset=utf-8`) plus a downloadable `invite.ics` (`application/ics`).
- **Domain-qualified RFC 5545 `UID`:** Booking `.ics` files use `UID:RC-...@<public-domain>` instead of an invalid TLD.
- **Zero duplicate invites & proper `Reply-To`:** When Google Calendar (`sendUpdates=all`) already emailed the guest, Resend/SMTP do not send a conflicting second `.ics` invite to the guest (and owner alerts on the write-target calendar omit a conflicting duplicate `.ics`). Owner alerts set `Reply-To` to the guest; guest emails set `Reply-To` to the owner.

## Bot Protection (Cloudflare Turnstile)

Guest slot booking (`POST /:slug/book`) includes built-in rate limiting, a honeypot, and HMAC form guards by default. To add **Cloudflare Turnstile** verification:

1. Create a Managed Turnstile widget in Cloudflare Dashboard for your booking hostname (`meet.yourdomain.com`).
2. Either set `RUSTCAL_TURNSTILE_SITE_KEY` and `RUSTCAL_TURNSTILE_SECRET` (or `TURNSTILE_SITE_KEY` / `TURNSTILE_SECRET`) in your server environment, **or** configure them directly in `/admin/calendars` under **Bot Protection (Cloudflare Turnstile)**.
3. First-run `/setup` without `RUSTCAL_ADMIN_PASSWORD` prints a one-time setup token to stderr (`journalctl -u rustcal` or `docker logs rustcal`) to prevent unauthorized initialization.

## Backups
SQLite runs in WAL mode. Back up safely with:
```bash
sqlite3 /var/lib/rustcal/rustcal.db ".backup '/var/backups/rustcal-$(date +%F).db'"
chmod 600 "/var/backups/rustcal-$(date +%F).db"
```

> **Security note (secrets at rest):** `rustcal.db` stores admin passwords as Argon2id hashes and sessions/MCP tokens as SHA-256 hashes, but outbound provider credentials (Google OAuth refresh tokens, Resend/SMTP/Telegram/Turnstile secrets) are stored unencrypted in SQLite so the server can call those APIs. Keep backups at mode `0600` and encrypt them before uploading to off-host storage.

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
  -p 3000:3000 \
  -v rustcal_data:/data \
  -e RUSTCAL_PUBLIC_URL=https://meet.yourdomain.com \
  rustcal
```

## Bot Protection (Cloudflare Turnstile)

Guest slot booking (`POST /:slug/book`) includes built-in rate limiting, a honeypot, and HMAC form guards by default. To add **Cloudflare Turnstile** verification:

1. Create a Managed Turnstile widget in Cloudflare Dashboard for your booking hostname (`meet.yourdomain.com`).
2. Either set `RUSTCAL_TURNSTILE_SITE_KEY` and `RUSTCAL_TURNSTILE_SECRET` (or `TURNSTILE_SITE_KEY` / `TURNSTILE_SECRET`) in your server environment, **or** configure them directly in `/admin/calendars` under **Bot Protection (Cloudflare Turnstile)**.
3. First-run `/setup` without `RUSTCAL_ADMIN_PASSWORD` prints a one-time setup token to stderr (`journalctl -u rustcal` or `docker logs rustcal`) to prevent unauthorized initialization.

## Backups
SQLite runs in WAL mode. Back up safely with:
```bash
sqlite3 /var/lib/rustcal/rustcal.db ".backup '/var/backups/rustcal-$(date +%F).db'"
```

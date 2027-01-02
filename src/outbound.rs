use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

use reqwest::Url;

use crate::db::{Database, Settings};

pub const STATIC_ALLOWED_HOSTS: &[&str] = &[
    "api.resend.com",
    "api.telegram.org",
    "oauth2.googleapis.com",
    "www.googleapis.com",
    "gmail.googleapis.com",
    "challenges.cloudflare.com",
];

pub const MAX_OUTBOUND_BODY_BYTES: usize = 2 * 1024 * 1024;
const MAX_ICS_REDIRECTS: usize = 3;

#[derive(Clone)]
pub struct OutboundClient {
    client: reqwest::Client,
}

#[derive(Debug)]
pub enum OutboundError {
    InvalidUrl(String),
    HostDenied(String),
    Http(String),
}

impl std::fmt::Display for OutboundError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidUrl(u) => write!(f, "Invalid outbound URL: {u}"),
            Self::HostDenied(h) => write!(f, "Outbound host denied by security policy: {h}"),
            Self::Http(e) => write!(f, "Outbound HTTP error: {e}"),
        }
    }
}

impl Default for OutboundClient {
    fn default() -> Self {
        Self::new()
    }
}

impl OutboundClient {
    pub fn new() -> Self {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(12))
            .redirect(reqwest::redirect::Policy::none())
            .user_agent(concat!("RustCal/", env!("CARGO_PKG_VERSION")))
            .build()
            .expect("failed to build reqwest client");
        Self { client }
    }

    pub fn permitted_hosts(settings: &Settings) -> Vec<String> {
        let mut hosts: Vec<String> = Vec::new();
        if !settings.resend_api_key.is_empty() {
            hosts.push("api.resend.com".to_string());
        }
        if settings.telegram_enabled && !settings.telegram_bot_token.is_empty() {
            hosts.push("api.telegram.org".to_string());
        }
        if !settings.google_client_id.is_empty()
            || settings.calendar_mode == "advanced"
            || !settings.google_refresh_token.is_empty()
        {
            hosts.push("oauth2.googleapis.com".to_string());
            hosts.push("www.googleapis.com".to_string());
            hosts.push("gmail.googleapis.com".to_string());
        }
        if settings.turnstile_active() {
            hosts.push("challenges.cloudflare.com".to_string());
        }
        let mut ics_candidates: Vec<&str> = Vec::new();
        if !settings.ics_busy_url.is_empty() {
            ics_candidates.push(settings.ics_busy_url.as_str());
        }
        for u in &settings.allowed_ics_urls {
            if !u.is_empty() {
                ics_candidates.push(u.as_str());
            }
        }
        for raw_url in ics_candidates {
            if let Ok(parsed) = Url::parse(raw_url) {
                if let Some(host) = parsed.host_str() {
                    if !is_private_or_loopback(host) {
                        let h = host.to_lowercase();
                        if !hosts.contains(&h) {
                            hosts.push(h);
                        }
                    }
                }
            }
        }
        if hosts.is_empty() {
            hosts.push("none (offline local mode)".to_string());
        }
        hosts
    }

    pub fn check_url_allowed(
        &self,
        url_str: &str,
        settings: &Settings,
        db: Option<&Database>,
        purpose: &str,
    ) -> Result<Url, OutboundError> {
        let parsed =
            Url::parse(url_str).map_err(|_| OutboundError::InvalidUrl(url_str.to_string()))?;
        if parsed.scheme() != "https" {
            let host = parsed.host_str().unwrap_or("unknown");
            if let Some(d) = db {
                let _ = d.record_outbound_audit(host, purpose, false, 0);
            }
            return Err(OutboundError::HostDenied(format!(
                "non-https scheme on {host}"
            )));
        }
        let host = parsed
            .host_str()
            .ok_or_else(|| OutboundError::InvalidUrl(url_str.to_string()))?
            .to_lowercase();

        if is_private_or_loopback(&host) {
            if let Some(d) = db {
                let _ = d.record_outbound_audit(&host, purpose, false, 0);
            }
            return Err(OutboundError::HostDenied(host));
        }

        let mut allowed = STATIC_ALLOWED_HOSTS.contains(&host.as_str());
        if !allowed && !settings.ics_busy_url.is_empty() {
            if let Ok(ics_url) = Url::parse(&settings.ics_busy_url) {
                if let Some(ics_host) = ics_url.host_str() {
                    if ics_host.eq_ignore_ascii_case(&host) {
                        allowed = true;
                    }
                }
            }
        }
        if !allowed {
            for candidate in &settings.allowed_ics_urls {
                if let Ok(ics_url) = Url::parse(candidate) {
                    if let Some(ics_host) = ics_url.host_str() {
                        if ics_host.eq_ignore_ascii_case(&host) {
                            allowed = true;
                            break;
                        }
                    }
                }
            }
        }

        if !allowed {
            if let Some(d) = db {
                let _ = d.record_outbound_audit(&host, purpose, false, 0);
            }
            return Err(OutboundError::HostDenied(host));
        }

        Ok(parsed)
    }

    pub async fn get_text(
        &self,
        url_str: &str,
        settings: &Settings,
        purpose: &str,
    ) -> Result<(u16, String, String), OutboundError> {
        let mut current = self.check_url_allowed(url_str, settings, None, purpose)?;

        for hop in 0..=MAX_ICS_REDIRECTS {
            let host = current.host_str().unwrap_or("unknown").to_lowercase();
            let port = current.port_or_known_default().unwrap_or(443);

            let resp = if STATIC_ALLOWED_HOSTS.contains(&host.as_str()) {
                self.client
                    .get(current.clone())
                    .send()
                    .await
                    .map_err(|e| OutboundError::Http(e.to_string()))?
            } else {
                let verified_addrs = resolve_and_verify_public_host(&host, port).await?;
                let pinned = reqwest::Client::builder()
                    .timeout(Duration::from_secs(12))
                    .redirect(reqwest::redirect::Policy::none())
                    .user_agent(concat!("RustCal/", env!("CARGO_PKG_VERSION")))
                    .resolve_to_addrs(&host, &verified_addrs)
                    .build()
                    .map_err(|e| OutboundError::Http(e.to_string()))?;
                pinned
                    .get(current.clone())
                    .send()
                    .await
                    .map_err(|e| OutboundError::Http(e.to_string()))?
            };

            let status = resp.status().as_u16();
            if matches!(status, 301 | 302 | 303 | 307 | 308) {
                if hop == MAX_ICS_REDIRECTS {
                    return Err(OutboundError::Http("Too many redirects".to_string()));
                }
                let loc = resp
                    .headers()
                    .get(reqwest::header::LOCATION)
                    .and_then(|v| v.to_str().ok())
                    .ok_or_else(|| OutboundError::Http("Redirect missing Location".to_string()))?;
                let next_url = current
                    .join(loc)
                    .map_err(|_| OutboundError::InvalidUrl(loc.to_string()))?;
                current = self.check_url_allowed(next_url.as_str(), settings, None, purpose)?;
                continue;
            }

            let body = read_body_limited(resp, MAX_OUTBOUND_BODY_BYTES).await?;
            return Ok((status, body, host));
        }

        Err(OutboundError::Http("Too many redirects".to_string()))
    }

    pub async fn post_json(
        &self,
        url_str: &str,
        settings: &Settings,
        bearer: Option<&str>,
        payload: &serde_json::Value,
        purpose: &str,
    ) -> Result<(u16, String, String), OutboundError> {
        let parsed = self.check_url_allowed(url_str, settings, None, purpose)?;
        let host = parsed.host_str().unwrap_or("unknown").to_lowercase();
        let mut req = self.client.post(parsed).json(payload);
        if let Some(tok) = bearer {
            req = req.bearer_auth(tok);
        }
        let resp = req
            .send()
            .await
            .map_err(|e| OutboundError::Http(e.to_string()))?;
        let status = resp.status().as_u16();
        let body = read_body_limited(resp, MAX_OUTBOUND_BODY_BYTES).await?;
        Ok((status, body, host))
    }

    pub async fn post_form(
        &self,
        url_str: &str,
        settings: &Settings,
        form: &[(&str, &str)],
        purpose: &str,
    ) -> Result<(u16, String, String), OutboundError> {
        let parsed = self.check_url_allowed(url_str, settings, None, purpose)?;
        let host = parsed.host_str().unwrap_or("unknown").to_lowercase();
        let resp = self
            .client
            .post(parsed)
            .form(form)
            .send()
            .await
            .map_err(|e| OutboundError::Http(e.to_string()))?;
        let status = resp.status().as_u16();
        let body = read_body_limited(resp, MAX_OUTBOUND_BODY_BYTES).await?;
        Ok((status, body, host))
    }

    pub async fn get_json_bearer(
        &self,
        url_str: &str,
        settings: &Settings,
        bearer: &str,
        purpose: &str,
    ) -> Result<(u16, String, String), OutboundError> {
        let parsed = self.check_url_allowed(url_str, settings, None, purpose)?;
        let host = parsed.host_str().unwrap_or("unknown").to_lowercase();
        let resp = self
            .client
            .get(parsed)
            .bearer_auth(bearer)
            .send()
            .await
            .map_err(|e| OutboundError::Http(e.to_string()))?;
        let status = resp.status().as_u16();
        let body = read_body_limited(resp, MAX_OUTBOUND_BODY_BYTES).await?;
        Ok((status, body, host))
    }

    pub async fn patch_json(
        &self,
        url_str: &str,
        settings: &Settings,
        bearer: &str,
        payload: &serde_json::Value,
        purpose: &str,
    ) -> Result<(u16, String, String), OutboundError> {
        let parsed = self.check_url_allowed(url_str, settings, None, purpose)?;
        let host = parsed.host_str().unwrap_or("unknown").to_lowercase();
        let resp = self
            .client
            .patch(parsed)
            .bearer_auth(bearer)
            .json(payload)
            .send()
            .await
            .map_err(|e| OutboundError::Http(e.to_string()))?;
        let status = resp.status().as_u16();
        let body = read_body_limited(resp, MAX_OUTBOUND_BODY_BYTES).await?;
        Ok((status, body, host))
    }

    pub async fn delete_bearer(
        &self,
        url_str: &str,
        settings: &Settings,
        bearer: &str,
        purpose: &str,
    ) -> Result<(u16, String, String), OutboundError> {
        let parsed = self.check_url_allowed(url_str, settings, None, purpose)?;
        let host = parsed.host_str().unwrap_or("unknown").to_lowercase();
        let resp = self
            .client
            .delete(parsed)
            .bearer_auth(bearer)
            .send()
            .await
            .map_err(|e| OutboundError::Http(e.to_string()))?;
        let status = resp.status().as_u16();
        let body = read_body_limited(resp, MAX_OUTBOUND_BODY_BYTES).await?;
        Ok((status, body, host))
    }
}

async fn read_body_limited(
    mut resp: reqwest::Response,
    max_bytes: usize,
) -> Result<String, OutboundError> {
    if let Some(len) = resp.content_length() {
        if len > max_bytes as u64 {
            return Err(OutboundError::Http(format!(
                "Response body exceeded {} MB security limit",
                max_bytes / (1024 * 1024)
            )));
        }
    }
    let mut buf = Vec::new();
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| OutboundError::Http(e.to_string()))?
    {
        if buf.len().saturating_add(chunk.len()) > max_bytes {
            return Err(OutboundError::Http(format!(
                "Response body exceeded {} MB security limit",
                max_bytes / (1024 * 1024)
            )));
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

pub async fn resolve_and_verify_public_host(
    host: &str,
    port: u16,
) -> Result<Vec<SocketAddr>, OutboundError> {
    let lower = host.trim().to_ascii_lowercase();
    if is_private_or_loopback(&lower) {
        return Err(OutboundError::HostDenied(lower));
    }
    let bare = lower.trim_start_matches('[').trim_end_matches(']');
    if let Ok(ip) = bare.parse::<IpAddr>() {
        if is_non_global_ip(ip) {
            return Err(OutboundError::HostDenied(lower));
        }
        return Ok(vec![SocketAddr::new(ip, port)]);
    }
    let addrs: Vec<SocketAddr> = tokio::net::lookup_host((bare, port))
        .await
        .map_err(|e| OutboundError::Http(format!("DNS lookup failed for {bare}: {e}")))?
        .collect();
    if addrs.is_empty() {
        return Err(OutboundError::HostDenied(format!(
            "No DNS addresses for {bare}"
        )));
    }
    for addr in &addrs {
        if is_non_global_ip(addr.ip()) {
            return Err(OutboundError::HostDenied(format!(
                "{bare} resolved to non-public IP {}",
                addr.ip()
            )));
        }
    }
    Ok(addrs)
}

pub fn is_non_global_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let oct = v4.octets();
            let is_cgnat = oct[0] == 100 && (oct[1] & 0xC0) == 64;
            let is_zero_net = oct[0] == 0;
            let is_benchmark = oct[0] == 198 && (oct[1] == 18 || oct[1] == 19);
            let is_reserved = oct[0] >= 240;
            let is_ietf_protocol = oct[0] == 192 && oct[1] == 0 && oct[2] == 0;
            v4.is_loopback()
                || v4.is_private()
                || v4.is_link_local()
                || v4.is_unspecified()
                || v4.is_broadcast()
                || v4.is_documentation()
                || v4.is_multicast()
                || is_cgnat
                || is_zero_net
                || is_benchmark
                || is_reserved
                || is_ietf_protocol
        }
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return is_non_global_ip(IpAddr::V4(v4));
            }
            let seg = v6.segments();
            let embedded_v4 = |hi: u16, lo: u16| {
                std::net::Ipv4Addr::new((hi >> 8) as u8, (hi & 0xff) as u8, (lo >> 8) as u8, (lo & 0xff) as u8)
            };
            // NAT64 well-known prefix 64:ff9b::/96 embeds the target IPv4 in the last 32 bits
            if seg[0] == 0x0064 && seg[1] == 0xff9b && seg[2..6] == [0, 0, 0, 0] {
                return is_non_global_ip(IpAddr::V4(embedded_v4(seg[6], seg[7])));
            }
            // 6to4 2002::/16 embeds the IPv4 relay address in bits 16..48
            if seg[0] == 0x2002 {
                return is_non_global_ip(IpAddr::V4(embedded_v4(seg[1], seg[2])));
            }
            // Teredo 2001:0::/32 tunnels to obfuscated IPv4 endpoints: never a legit .ics host
            if seg[0] == 0x2001 && seg[1] == 0 {
                return true;
            }
            if seg[0..6] == [0, 0, 0, 0, 0, 0] && !(seg[6] == 0 && (seg[7] == 0 || seg[7] == 1)) {
                let v4 = std::net::Ipv4Addr::new(
                    (seg[6] >> 8) as u8,
                    (seg[6] & 0xff) as u8,
                    (seg[7] >> 8) as u8,
                    (seg[7] & 0xff) as u8,
                );
                return is_non_global_ip(IpAddr::V4(v4));
            }
            let is_ula = (seg[0] & 0xfe00) == 0xfc00;
            let is_link_local = (seg[0] & 0xffc0) == 0xfe80;
            let is_doc = seg[0] == 0x2001 && seg[1] == 0x0db8;
            v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                || is_ula
                || is_link_local
                || is_doc
        }
    }
}

pub fn is_private_or_loopback_host(host: &str) -> bool {
    is_private_or_loopback(&host.trim().to_ascii_lowercase())
}

fn is_private_or_loopback(host: &str) -> bool {
    let bare = host.trim().trim_start_matches('[').trim_end_matches(']');
    if bare.is_empty()
        || bare == "localhost"
        || bare.ends_with(".localhost")
        || bare.ends_with(".local")
        || bare.ends_with(".internal")
        || bare.ends_with(".home.arpa")
    {
        return true;
    }
    if let Ok(ip) = bare.parse::<IpAddr>() {
        return is_non_global_ip(ip);
    }
    // Reject single-label hostnames (e.g. "metadata", "redis", "postgres")
    !bare.contains('.')
}

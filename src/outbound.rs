use std::net::IpAddr;
use std::time::Duration;

use reqwest::Url;

use crate::db::{Database, Settings};

pub const STATIC_ALLOWED_HOSTS: &[&str] = &[
    "api.resend.com",
    "api.telegram.org",
    "oauth2.googleapis.com",
    "www.googleapis.com",
    "gmail.googleapis.com",
];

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
        let parsed = self.check_url_allowed(url_str, settings, None, purpose)?;
        let host = parsed.host_str().unwrap_or("unknown").to_lowercase();
        let resp = self
            .client
            .get(parsed)
            .send()
            .await
            .map_err(|e| OutboundError::Http(e.to_string()))?;
        let status = resp.status().as_u16();
        let body = resp
            .text()
            .await
            .map_err(|e| OutboundError::Http(e.to_string()))?;
        Ok((status, body, host))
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
        let body = resp
            .text()
            .await
            .map_err(|e| OutboundError::Http(e.to_string()))?;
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
        let body = resp
            .text()
            .await
            .map_err(|e| OutboundError::Http(e.to_string()))?;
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
        let body = resp
            .text()
            .await
            .map_err(|e| OutboundError::Http(e.to_string()))?;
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
        let body = resp
            .text()
            .await
            .map_err(|e| OutboundError::Http(e.to_string()))?;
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
        let body = resp
            .text()
            .await
            .map_err(|e| OutboundError::Http(e.to_string()))?;
        Ok((status, body, host))
    }
}

pub fn is_private_or_loopback_host(host: &str) -> bool {
    is_private_or_loopback(&host.to_lowercase())
}

fn is_private_or_loopback(host: &str) -> bool {
    if host == "localhost" || host.ends_with(".local") || host.ends_with(".internal") {
        return true;
    }
    if let Ok(ip) = host.parse::<IpAddr>() {
        return match ip {
            IpAddr::V4(v4) => {
                v4.is_loopback()
                    || v4.is_private()
                    || v4.is_link_local()
                    || v4.is_unspecified()
                    || v4.is_broadcast()
            }
            IpAddr::V6(v6) => v6.is_loopback() || v6.is_unspecified(),
        };
    }
    false
}

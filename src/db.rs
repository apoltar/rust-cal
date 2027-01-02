use std::path::Path;

use argon2::password_hash::rand_core::OsRng;
use argon2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use argon2::Argon2;
use chrono::{DateTime, Duration, TimeZone, Utc};
use rand::Rng;
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub const MAX_CALENDAR_SOURCES: usize = 5;

pub const TOPIC_COLOR_PRESETS: &[(&str, &str)] = &[
    ("#F97316", "Coral"),
    ("#10B981", "Emerald"),
    ("#7C3AED", "Violet"),
    ("#EC4899", "Rose"),
    ("#06B6D4", "Cyan"),
    ("#3730A3", "Indigo"),
];

pub const DEFAULT_WELCOME_MESSAGE: &str =
    "Welcome to my scheduling page. Choose a session topic below to pick a time that works for you.";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Settings {
    pub initialized: bool,
    pub host_name: String,
    pub host_email: String,
    pub host_timezone: String,
    pub public_base_url: String,
    pub admin_password_hash: String,
    pub calendar_mode: String, // "simple" | "advanced"
    pub ics_busy_url: String,
    pub simple_video_mode: String, // "jitsi" | "static"
    pub static_video_url: String,
    pub resend_api_key: String,
    pub smtp_url: String,
    pub smtp_from: String,
    pub telegram_bot_token: String,
    pub telegram_chat_id: String,
    pub telegram_enabled: bool,
    pub google_client_id: String,
    pub google_client_secret: String,
    pub google_refresh_token: String,
    pub google_account_email: String,
    pub google_calendar_id: String,
    pub google_write_sync: bool,
    pub google_auto_meet: bool,
    pub buffer_minutes: i64,
    pub daily_cap: i64,
    pub layout_theme: String,
    pub brand_name: String,
    pub accent_color: String,
    pub secondary_color: String,
    pub secondary_auto: bool,
    pub bg_pattern: String,
    pub bg_opacity: i64,
    pub bg_image_hash: String,
    pub bg_image_filename: String,
    pub surface_tone: String,
    pub corner_style: String,
    pub hide_powered_by: bool,
    pub monogram_fallback: bool,
    pub logo_data_uri: String,
    pub logo_filename: String,
    pub root_mode: String, // "directory" | "redirect"
    pub host_headline: String,
    pub welcome_message: String,
    pub avatar_hash: String,
    pub avatar_filename: String,
    pub csrf_secret: String,
    pub turnstile_enabled: bool,
    pub turnstile_site_key: String,
    pub turnstile_secret_key: String,
    pub turnstile_hostnames: String,
    pub allowed_ics_urls: Vec<String>,
}

impl Settings {
    pub fn turnstile_active(&self) -> bool {
        self.turnstile_enabled
            && !self.turnstile_site_key.trim().is_empty()
            && !self.turnstile_secret_key.trim().is_empty()
    }

    pub fn expected_turnstile_hostnames(&self) -> Vec<String> {
        let base_host = reqwest::Url::parse(self.public_base_url.trim())
            .ok()
            .and_then(|u| u.host_str().map(|h| h.to_ascii_lowercase()));

        let is_prod_https = self.public_base_url.trim().starts_with("https://")
            && !matches!(
                base_host.as_deref(),
                Some("localhost" | "127.0.0.1" | "::1" | "[::1]")
            );

        let mut hosts: Vec<String> = self
            .turnstile_hostnames
            .split(',')
            .map(|h| h.trim().to_ascii_lowercase())
            .filter(|h| !h.is_empty())
            .collect();

        if hosts.is_empty() {
            if let Some(h) = base_host {
                hosts.push(h);
            }
        }

        if is_prod_https {
            hosts.retain(|h| !matches!(h.as_str(), "localhost" | "127.0.0.1" | "::1" | "[::1]"));
        }

        hosts.sort();
        hosts.dedup();
        hosts
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CalendarSource {
    pub id: i64,
    pub kind: String, // "google_oauth" | "ics"
    pub label: String,
    pub account_email: String,
    pub google_calendar_id: String,
    pub google_refresh_token: String,
    pub ics_url: String,
    pub check_conflicts: bool,
    pub is_write_target: bool,
    pub cached_count: i64,
    pub last_error: String,
    pub created_at: String,
    pub oauth_scopes: String,
}

impl CalendarSource {
    pub fn has_gmail_send(&self) -> bool {
        self.oauth_scopes.contains("gmail.send")
    }
}

#[derive(Debug, Clone)]
pub struct AppearanceV2Update<'a> {
    pub layout_theme: &'a str,
    pub brand_name: &'a str,
    pub accent_color: &'a str,
    pub secondary_color: &'a str,
    pub secondary_auto: bool,
    pub bg_pattern: &'a str,
    pub bg_opacity: i64,
    pub surface_tone: &'a str,
    pub corner_style: &'a str,
    pub hide_powered_by: bool,
    pub monogram_fallback: bool,
    pub logo_data_uri: &'a str,
    pub logo_filename: &'a str,
    pub clear_logo: bool,
    pub bg_image_data_uri: &'a str,
    pub bg_image_filename: &'a str,
    pub clear_bg_image: bool,
}

#[derive(Debug, Clone)]
pub struct PublicProfileUpdate<'a> {
    pub host_name: &'a str,
    pub root_mode: &'a str,
    pub host_headline: &'a str,
    pub welcome_message: &'a str,
    pub avatar_data_uri: &'a str,
    pub avatar_filename: &'a str,
    pub clear_avatar: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MeetingType {
    pub id: i64,
    pub slug: String,
    pub title: String,
    pub duration_minutes: i64,
    pub description: String,
    pub location_label: String,
    pub active: bool,
    pub topic_color: String,
    pub show_on_directory: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AvailabilityRule {
    pub weekday: u8, // 0 = Mon .. 6 = Sun
    pub enabled: bool,
    pub start_time: String, // HH:MM
    pub end_time: String,   // HH:MM
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BusyBlock {
    pub id: i64,
    pub source: String,
    pub title: String,
    pub start_utc: DateTime<Utc>,
    pub end_utc: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BurnLink {
    pub id: i64,
    pub token: String,
    pub meeting_slug: String,
    pub guest_name: String,
    pub evening_override: bool,
    pub status: String, // "waiting" | "burned" | "revoked"
    pub booking_id: Option<i64>,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Booking {
    pub id: i64,
    pub reference: String,
    pub manage_token: String,
    pub meeting_slug: String,
    pub guest_name: String,
    pub guest_email: String,
    pub guest_timezone: String,
    pub topic: String,
    pub start_utc: DateTime<Utc>,
    pub end_utc: DateTime<Utc>,
    pub video_url: String,
    pub sync_adapter: String,
    pub google_event_id: Option<String>,
    pub status: String, // "confirmed" | "cancelled"
    pub burn_link_token: Option<String>,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpToken {
    pub id: i64,
    pub name: String,
    pub token_prefix: String,
    pub scopes: String,
    pub last_used_at: Option<String>,
    pub created_at: String,
}

#[derive(Debug, Clone)]
pub struct CreatedMcpToken {
    pub id: i64,
    pub name: String,
    pub token_prefix: String,
    pub raw_token: String,
    pub scopes: String,
}

#[derive(Debug, Clone)]
pub struct NewBookingRequest {
    pub meeting_slug: String,
    pub guest_name: String,
    pub guest_email: String,
    pub guest_timezone: String,
    pub topic: String,
    pub start_utc: DateTime<Utc>,
    pub end_utc: DateTime<Utc>,
    pub video_url: String,
    pub sync_adapter: String,
    pub google_event_id: Option<String>,
    pub burn_link_token: Option<String>,
}

#[derive(Debug)]
pub enum BookingError {
    SlotUnavailable(String),
    BurnLinkAlreadyUsed(String), // returns existing manage_token
    BurnLinkInvalid,
    DailyCapReached,
    NotFound,
    Db(rusqlite::Error),
}

impl std::fmt::Display for BookingError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::SlotUnavailable(m) => write!(f, "Slot unavailable: {m}"),
            Self::BurnLinkAlreadyUsed(_) => write!(f, "One-time invite link already used"),
            Self::BurnLinkInvalid => write!(f, "Invalid or revoked invite link"),
            Self::DailyCapReached => write!(f, "Daily booking cap reached for this date"),
            Self::NotFound => write!(f, "Booking not found"),
            Self::Db(e) => write!(f, "Database error: {e}"),
        }
    }
}

impl From<rusqlite::Error> for BookingError {
    fn from(value: rusqlite::Error) -> Self {
        Self::Db(value)
    }
}

pub struct Database {
    conn: Connection,
}

impl Database {
    pub fn open(path: &Path) -> rusqlite::Result<Self> {
        let conn = Connection::open(path)?;
        let db = Self { conn };
        db.init()?;
        restrict_db_file_permissions(path);
        Ok(db)
    }

    pub fn open_in_memory() -> rusqlite::Result<Self> {
        let conn = Connection::open_in_memory()?;
        let db = Self { conn };
        db.init()?;
        Ok(db)
    }

    fn init(&self) -> rusqlite::Result<()> {
        self.conn.execute_batch(
            "
            PRAGMA journal_mode = WAL;
            PRAGMA foreign_keys = ON;
            PRAGMA busy_timeout = 5000;

            CREATE TABLE IF NOT EXISTS settings (
                id INTEGER PRIMARY KEY CHECK (id = 1),
                initialized INTEGER NOT NULL DEFAULT 0,
                host_name TEXT NOT NULL DEFAULT 'Alex Carter',
                host_email TEXT NOT NULL DEFAULT '',
                host_timezone TEXT NOT NULL DEFAULT 'Europe/Berlin',
                public_base_url TEXT NOT NULL DEFAULT 'http://127.0.0.1:3000',
                admin_password_hash TEXT NOT NULL DEFAULT '',
                calendar_mode TEXT NOT NULL DEFAULT 'simple',
                ics_busy_url TEXT NOT NULL DEFAULT '',
                simple_video_mode TEXT NOT NULL DEFAULT 'jitsi',
                static_video_url TEXT NOT NULL DEFAULT '',
                resend_api_key TEXT NOT NULL DEFAULT '',
                smtp_url TEXT NOT NULL DEFAULT '',
                smtp_from TEXT NOT NULL DEFAULT '',
                telegram_bot_token TEXT NOT NULL DEFAULT '',
                telegram_chat_id TEXT NOT NULL DEFAULT '',
                telegram_enabled INTEGER NOT NULL DEFAULT 0,
                google_client_id TEXT NOT NULL DEFAULT '',
                google_client_secret TEXT NOT NULL DEFAULT '',
                google_refresh_token TEXT NOT NULL DEFAULT '',
                google_account_email TEXT NOT NULL DEFAULT '',
                google_calendar_id TEXT NOT NULL DEFAULT 'primary',
                google_write_sync INTEGER NOT NULL DEFAULT 1,
                google_auto_meet INTEGER NOT NULL DEFAULT 1,
                buffer_minutes INTEGER NOT NULL DEFAULT 10,
                daily_cap INTEGER NOT NULL DEFAULT 4,
                layout_theme TEXT NOT NULL DEFAULT 'editorial',
                brand_name TEXT NOT NULL DEFAULT '',
                accent_color TEXT NOT NULL DEFAULT '#903F00',
                secondary_color TEXT NOT NULL DEFAULT '#FFF1EB',
                secondary_auto INTEGER NOT NULL DEFAULT 1,
                bg_pattern TEXT NOT NULL DEFAULT 'none',
                bg_opacity INTEGER NOT NULL DEFAULT 15,
                bg_image_data_uri TEXT NOT NULL DEFAULT '',
                bg_image_hash TEXT NOT NULL DEFAULT '',
                bg_image_filename TEXT NOT NULL DEFAULT '',
                surface_tone TEXT NOT NULL DEFAULT 'warm',
                corner_style TEXT NOT NULL DEFAULT 'rounded',
                hide_powered_by INTEGER NOT NULL DEFAULT 0,
                monogram_fallback INTEGER NOT NULL DEFAULT 1,
                logo_data_uri TEXT NOT NULL DEFAULT '',
                logo_filename TEXT NOT NULL DEFAULT '',
                root_mode TEXT NOT NULL DEFAULT 'directory',
                host_headline TEXT NOT NULL DEFAULT '',
                welcome_message TEXT NOT NULL DEFAULT 'Welcome to my scheduling page. Choose a session topic below to pick a time that works for you.',
                avatar_data_uri TEXT NOT NULL DEFAULT '',
                avatar_hash TEXT NOT NULL DEFAULT '',
                avatar_filename TEXT NOT NULL DEFAULT '',
                csrf_secret TEXT NOT NULL DEFAULT '',
                turnstile_enabled INTEGER NOT NULL DEFAULT 0,
                turnstile_site_key TEXT NOT NULL DEFAULT '',
                turnstile_secret_key TEXT NOT NULL DEFAULT '',
                turnstile_hostnames TEXT NOT NULL DEFAULT ''
            );

            CREATE TABLE IF NOT EXISTS calendar_sources (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                kind TEXT NOT NULL,
                label TEXT NOT NULL,
                account_email TEXT NOT NULL DEFAULT '',
                google_calendar_id TEXT NOT NULL DEFAULT 'primary',
                google_refresh_token TEXT NOT NULL DEFAULT '',
                ics_url TEXT NOT NULL DEFAULT '',
                check_conflicts INTEGER NOT NULL DEFAULT 1,
                is_write_target INTEGER NOT NULL DEFAULT 0,
                cached_count INTEGER NOT NULL DEFAULT 0,
                last_error TEXT NOT NULL DEFAULT '',
                created_at TEXT NOT NULL,
                oauth_scopes TEXT NOT NULL DEFAULT ''
            );

            CREATE TABLE IF NOT EXISTS meeting_types (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                slug TEXT NOT NULL UNIQUE,
                title TEXT NOT NULL,
                duration_minutes INTEGER NOT NULL,
                description TEXT NOT NULL DEFAULT '',
                location_label TEXT NOT NULL DEFAULT 'Google Meet / Auto-Jitsi',
                active INTEGER NOT NULL DEFAULT 1,
                topic_color TEXT NOT NULL DEFAULT '#F97316',
                show_on_directory INTEGER NOT NULL DEFAULT 1
            );

            CREATE TABLE IF NOT EXISTS availability_rules (
                weekday INTEGER PRIMARY KEY CHECK (weekday >= 0 AND weekday <= 6),
                enabled INTEGER NOT NULL DEFAULT 1,
                start_time TEXT NOT NULL DEFAULT '09:30',
                end_time TEXT NOT NULL DEFAULT '18:00'
            );

            CREATE TABLE IF NOT EXISTS busy_blocks (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                source TEXT NOT NULL DEFAULT 'focus',
                title TEXT NOT NULL DEFAULT 'Busy',
                start_utc TEXT NOT NULL,
                end_utc TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS burn_links (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                token TEXT NOT NULL UNIQUE,
                meeting_slug TEXT NOT NULL,
                guest_name TEXT NOT NULL,
                evening_override INTEGER NOT NULL DEFAULT 0,
                status TEXT NOT NULL DEFAULT 'waiting',
                booking_id INTEGER,
                created_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS bookings (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                reference TEXT NOT NULL UNIQUE,
                manage_token TEXT NOT NULL UNIQUE,
                meeting_slug TEXT NOT NULL,
                guest_name TEXT NOT NULL,
                guest_email TEXT NOT NULL,
                guest_timezone TEXT NOT NULL,
                topic TEXT NOT NULL DEFAULT '',
                start_utc TEXT NOT NULL,
                end_utc TEXT NOT NULL,
                video_url TEXT NOT NULL DEFAULT '',
                sync_adapter TEXT NOT NULL DEFAULT 'ics_jitsi',
                google_event_id TEXT,
                status TEXT NOT NULL DEFAULT 'confirmed',
                burn_link_token TEXT,
                created_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS mcp_tokens (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                name TEXT NOT NULL,
                token_prefix TEXT NOT NULL,
                token_hash TEXT NOT NULL UNIQUE,
                scopes TEXT NOT NULL,
                last_used_at TEXT,
                created_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS admin_sessions (
                token_hash TEXT PRIMARY KEY,
                expires_at TEXT NOT NULL,
                last_active_at TEXT NOT NULL DEFAULT ''
            );

            CREATE TABLE IF NOT EXISTS outbound_audit (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                host TEXT NOT NULL,
                purpose TEXT NOT NULL,
                allowed INTEGER NOT NULL,
                status_code INTEGER NOT NULL DEFAULT 0,
                created_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS security_audit (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                event_type TEXT NOT NULL,
                actor_ip TEXT NOT NULL DEFAULT '',
                detail TEXT NOT NULL DEFAULT '',
                created_at TEXT NOT NULL
            );
            ",
        )?;

        self.conn
            .execute("INSERT OR IGNORE INTO settings (id) VALUES (1)", [])?;

        // Idempotent migrations for existing databases created before Appearance v1/v2 support
        for ddl in [
            "ALTER TABLE settings ADD COLUMN layout_theme TEXT NOT NULL DEFAULT 'editorial'",
            "ALTER TABLE settings ADD COLUMN brand_name TEXT NOT NULL DEFAULT ''",
            "ALTER TABLE settings ADD COLUMN accent_color TEXT NOT NULL DEFAULT '#903F00'",
            "ALTER TABLE settings ADD COLUMN secondary_color TEXT NOT NULL DEFAULT '#FFF1EB'",
            "ALTER TABLE settings ADD COLUMN secondary_auto INTEGER NOT NULL DEFAULT 1",
            "ALTER TABLE settings ADD COLUMN bg_pattern TEXT NOT NULL DEFAULT 'none'",
            "ALTER TABLE settings ADD COLUMN bg_opacity INTEGER NOT NULL DEFAULT 15",
            "ALTER TABLE settings ADD COLUMN bg_image_data_uri TEXT NOT NULL DEFAULT ''",
            "ALTER TABLE settings ADD COLUMN bg_image_hash TEXT NOT NULL DEFAULT ''",
            "ALTER TABLE settings ADD COLUMN bg_image_filename TEXT NOT NULL DEFAULT ''",
            "ALTER TABLE settings ADD COLUMN surface_tone TEXT NOT NULL DEFAULT 'warm'",
            "ALTER TABLE settings ADD COLUMN corner_style TEXT NOT NULL DEFAULT 'rounded'",
            "ALTER TABLE settings ADD COLUMN hide_powered_by INTEGER NOT NULL DEFAULT 0",
            "ALTER TABLE settings ADD COLUMN monogram_fallback INTEGER NOT NULL DEFAULT 1",
            "ALTER TABLE settings ADD COLUMN logo_data_uri TEXT NOT NULL DEFAULT ''",
            "ALTER TABLE settings ADD COLUMN logo_filename TEXT NOT NULL DEFAULT ''",
            "ALTER TABLE settings ADD COLUMN root_mode TEXT NOT NULL DEFAULT 'directory'",
            "ALTER TABLE settings ADD COLUMN host_headline TEXT NOT NULL DEFAULT ''",
            "ALTER TABLE settings ADD COLUMN welcome_message TEXT NOT NULL DEFAULT 'Welcome to my scheduling page. Choose a session topic below to pick a time that works for you.'",
            "ALTER TABLE settings ADD COLUMN avatar_data_uri TEXT NOT NULL DEFAULT ''",
            "ALTER TABLE settings ADD COLUMN avatar_hash TEXT NOT NULL DEFAULT ''",
            "ALTER TABLE settings ADD COLUMN avatar_filename TEXT NOT NULL DEFAULT ''",
            "ALTER TABLE settings ADD COLUMN csrf_secret TEXT NOT NULL DEFAULT ''",
            "ALTER TABLE settings ADD COLUMN turnstile_enabled INTEGER NOT NULL DEFAULT 0",
            "ALTER TABLE settings ADD COLUMN turnstile_site_key TEXT NOT NULL DEFAULT ''",
            "ALTER TABLE settings ADD COLUMN turnstile_secret_key TEXT NOT NULL DEFAULT ''",
            "ALTER TABLE settings ADD COLUMN turnstile_hostnames TEXT NOT NULL DEFAULT ''",
            "ALTER TABLE meeting_types ADD COLUMN topic_color TEXT NOT NULL DEFAULT '#F97316'",
            "ALTER TABLE meeting_types ADD COLUMN show_on_directory INTEGER NOT NULL DEFAULT 1",
            "ALTER TABLE calendar_sources ADD COLUMN oauth_scopes TEXT NOT NULL DEFAULT ''",
            "ALTER TABLE admin_sessions ADD COLUMN last_active_at TEXT NOT NULL DEFAULT ''",
        ] {
            let _ = self.conn.execute(ddl, []);
        }

        // Backfill sliding idle timestamp for any pre-existing sessions
        let backfill_now = Utc::now().to_rfc3339();
        let _ = self.conn.execute(
            "UPDATE admin_sessions SET last_active_at = ?1 WHERE last_active_at = ''",
            params![backfill_now],
        );

        // Ensure persistent per-instance HMAC secret for CSRF & OAuth state tokens
        let current_csrf_secret: String = self
            .conn
            .query_row("SELECT csrf_secret FROM settings WHERE id = 1", [], |r| {
                r.get(0)
            })
            .unwrap_or_default();
        if current_csrf_secret.trim().is_empty() {
            let new_secret = random_hex(32);
            let _ = self.conn.execute(
                "UPDATE settings SET csrf_secret = ?1 WHERE id = 1",
                params![new_secret],
            );
        }

        // Backfill 16-char avatar_hash once for databases that already have a saved host photo
        let needs_avatar_hash: Option<String> = self
            .conn
            .query_row(
                "SELECT avatar_data_uri FROM settings WHERE id = 1 AND avatar_data_uri != '' AND avatar_hash = ''",
                [],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(uri) = needs_avatar_hash {
            let trimmed = uri.trim();
            if !trimmed.is_empty() && validate_avatar_data_uri(trimmed).is_ok() {
                let h = sha256_hex(trimmed);
                let _ = self.conn.execute(
                    "UPDATE settings SET avatar_hash = ?1 WHERE id = 1",
                    params![&h[..16]],
                );
            }
        }

        // Backfill 16-char bg_image_hash once for databases that already have a saved wallpaper
        let needs_bg_hash: Option<String> = self
            .conn
            .query_row(
                "SELECT bg_image_data_uri FROM settings WHERE id = 1 AND bg_image_data_uri != '' AND bg_image_hash = ''",
                [],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(uri) = needs_bg_hash {
            let trimmed = uri.trim();
            if !trimmed.is_empty() && validate_wallpaper_data_uri(trimmed).is_ok() {
                let h = sha256_hex(trimmed);
                let _ = self.conn.execute(
                    "UPDATE settings SET bg_image_hash = ?1 WHERE id = 1",
                    params![&h[..16]],
                );
            }
        }

        // Seamless migration from single-calendar settings to multi-calendar calendar_sources
        let cal_src_count: i64 =
            self.conn
                .query_row("SELECT COUNT(*) FROM calendar_sources", [], |r| r.get(0))?;
        if cal_src_count == 0 {
            let legacy: Option<(String, String, String, String)> = self
                .conn
                .query_row(
                    "SELECT google_refresh_token, google_account_email, google_calendar_id, ics_busy_url
                     FROM settings WHERE id = 1",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )
                .optional()?;
            if let Some((g_tok, g_email, g_cal_id, ics_url)) = legacy {
                let now = Utc::now().to_rfc3339();
                if !g_tok.trim().is_empty() {
                    let cal_id = if g_cal_id.trim().is_empty() {
                        "primary"
                    } else {
                        g_cal_id.trim()
                    };
                    let g_cached: i64 = self
                        .conn
                        .query_row(
                            "SELECT COUNT(*) FROM busy_blocks WHERE source = 'google_cache'",
                            [],
                            |r| r.get(0),
                        )
                        .unwrap_or(0);
                    self.conn.execute(
                        "INSERT INTO calendar_sources
                         (kind, label, account_email, google_calendar_id, google_refresh_token, ics_url, check_conflicts, is_write_target, cached_count, last_error, created_at)
                         VALUES ('google_oauth', 'Personal Google', ?1, ?2, ?3, '', 1, 1, ?4, '', ?5)",
                        params![g_email.trim(), cal_id, g_tok.trim(), g_cached, now],
                    )?;
                    let new_id = self.conn.last_insert_rowid();
                    let _ = self.conn.execute(
                        "UPDATE busy_blocks SET source = ?1 WHERE source = 'google_cache'",
                        params![format!("cal:{new_id}")],
                    );
                }
                if !ics_url.trim().is_empty() {
                    let ics_cached: i64 = self
                        .conn
                        .query_row(
                            "SELECT COUNT(*) FROM busy_blocks WHERE source = 'ics_cache'",
                            [],
                            |r| r.get(0),
                        )
                        .unwrap_or(0);
                    let lbl = derive_ics_label(&ics_url);
                    self.conn.execute(
                        "INSERT INTO calendar_sources
                         (kind, label, account_email, google_calendar_id, google_refresh_token, ics_url, check_conflicts, is_write_target, cached_count, last_error, created_at)
                         VALUES ('ics', ?1, '', '', '', ?2, 1, 0, ?3, '', ?4)",
                        params![lbl, ics_url.trim(), ics_cached, now],
                    )?;
                    let new_id = self.conn.last_insert_rowid();
                    let _ = self.conn.execute(
                        "UPDATE busy_blocks SET source = ?1 WHERE source = 'ics_cache'",
                        params![format!("cal:{new_id}")],
                    );
                }
            }
        }

        let meeting_count: i64 =
            self.conn
                .query_row("SELECT COUNT(*) FROM meeting_types", [], |r| r.get(0))?;
        if meeting_count == 0 {
            self.conn.execute(
                "INSERT INTO meeting_types (slug, title, duration_minutes, description, location_label, active)
                 VALUES (?1, ?2, ?3, ?4, ?5, 1)",
                params![
                    "30m",
                    "Product & Architecture Chat",
                    30_i64,
                    "Focused 30-minute product and architecture session.",
                    "Google Meet / Auto-Jitsi"
                ],
            )?;
        }

        let rule_count: i64 =
            self.conn
                .query_row("SELECT COUNT(*) FROM availability_rules", [], |r| r.get(0))?;
        if rule_count == 0 {
            let defaults = [
                (0_u8, 1_i64, "09:30", "18:00"),
                (1, 1, "09:30", "18:00"),
                (2, 1, "09:30", "18:00"),
                (3, 1, "09:30", "18:00"),
                (4, 1, "09:30", "16:30"),
                (5, 0, "09:30", "18:00"),
                (6, 0, "09:30", "18:00"),
            ];
            for (day, enabled, start, end) in defaults {
                self.conn.execute(
                    "INSERT INTO availability_rules (weekday, enabled, start_time, end_time)
                     VALUES (?1, ?2, ?3, ?4)",
                    params![day, enabled, start, end],
                )?;
            }
        }

        Ok(())
    }

    pub fn ensure_public_url(&self, public_url: &str) -> rusqlite::Result<()> {
        let Ok(clean_url) = validate_public_base_url(public_url) else {
            return Ok(());
        };
        let current: String = self.conn.query_row(
            "SELECT public_base_url FROM settings WHERE id = 1",
            [],
            |r| r.get(0),
        )?;
        if current == "http://127.0.0.1:3000" && clean_url != current {
            self.conn.execute(
                "UPDATE settings SET public_base_url = ?1 WHERE id = 1",
                params![clean_url],
            )?;
        }
        Ok(())
    }

    pub fn bootstrap_admin_password(&self, password: &str) -> rusqlite::Result<()> {
        let (initialized, current_hash): (i64, String) = self.conn.query_row(
            "SELECT initialized, admin_password_hash FROM settings WHERE id = 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        if initialized != 0 && !current_hash.is_empty() && verify_password(password, &current_hash) {
            if needs_password_rehash(&current_hash) {
                let upgraded = hash_password(password);
                self.conn.execute(
                    "UPDATE settings SET admin_password_hash = ?1 WHERE id = 1",
                    params![upgraded],
                )?;
            }
            return Ok(());
        }

        let hash = hash_password(password);
        self.conn.execute(
            "UPDATE settings SET admin_password_hash = ?1, initialized = 1 WHERE id = 1",
            params![hash],
        )?;
        self.conn.execute("DELETE FROM admin_sessions", [])?;
        Ok(())
    }

    pub fn upgrade_admin_password_hash(&self, new_hash: &str) -> rusqlite::Result<()> {
        self.conn.execute(
            "UPDATE settings SET admin_password_hash = ?1 WHERE id = 1",
            params![new_hash],
        )?;
        Ok(())
    }

    pub fn ensure_turnstile_from_env(
        &self,
        site_key: Option<&str>,
        secret_key: Option<&str>,
        hostnames: Option<&str>,
    ) -> rusqlite::Result<()> {
        let sk = site_key.map(str::trim).filter(|s| !s.is_empty());
        let sec = secret_key.map(str::trim).filter(|s| !s.is_empty());
        if let (Some(sk), Some(sec)) = (sk, sec) {
            let hn = hostnames.map(str::trim).unwrap_or("");
            self.conn.execute(
                "UPDATE settings
                 SET turnstile_enabled = 1,
                     turnstile_site_key = ?1,
                     turnstile_secret_key = ?2,
                     turnstile_hostnames = CASE WHEN ?3 != '' THEN ?3 ELSE turnstile_hostnames END
                 WHERE id = 1",
                params![sk, sec, hn],
            )?;
        }
        Ok(())
    }

    pub fn update_turnstile_settings(
        &self,
        enabled: bool,
        site_key: &str,
        secret_key: &str,
        hostnames: &str,
    ) -> Result<(), String> {
        let clean_site_key = site_key.trim();
        if clean_site_key.len() > 128 || !clean_site_key.bytes().all(|b| b.is_ascii_graphic()) {
            return Err("Invalid Cloudflare Turnstile Site Key.".to_string());
        }
        let clean_secret = secret_key.trim();
        if clean_secret.len() > 256 || !clean_secret.bytes().all(|b| b.is_ascii_graphic()) {
            return Err("Invalid Cloudflare Turnstile Secret Key.".to_string());
        }
        let clean_hostnames: Vec<String> = hostnames
            .split(',')
            .map(|h| h.trim().to_ascii_lowercase())
            .filter(|h| !h.is_empty())
            .collect();
        for h in &clean_hostnames {
            if h.len() > 253
                || !h
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == ':')
            {
                return Err(format!("Invalid Turnstile hostname '{h}'."));
            }
        }
        let joined_hostnames = clean_hostnames.join(",");

        let existing_secret: String = self
            .conn
            .query_row(
                "SELECT turnstile_secret_key FROM settings WHERE id = 1",
                [],
                |r| r.get(0),
            )
            .map_err(|e| e.to_string())?;
        let effective_secret = if !clean_secret.is_empty() {
            clean_secret.to_string()
        } else if !enabled && clean_site_key.is_empty() {
            String::new()
        } else {
            existing_secret
        };

        if enabled && (clean_site_key.is_empty() || effective_secret.is_empty()) {
            return Err(
                "Both Cloudflare Turnstile Site Key and Secret Key are required to enable Turnstile."
                    .to_string(),
            );
        }

        self.conn
            .execute(
                "UPDATE settings
                 SET turnstile_enabled = ?1,
                     turnstile_site_key = ?2,
                     turnstile_secret_key = ?3,
                     turnstile_hostnames = ?4
                 WHERE id = 1",
                params![
                    if enabled { 1 } else { 0 },
                    clean_site_key,
                    effective_secret,
                    joined_hostnames
                ],
            )
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn ensure_host_identity(
        &self,
        host_name: Option<&str>,
        host_email: Option<&str>,
    ) -> rusqlite::Result<()> {
        if let Some(name) = host_name.map(str::trim).filter(|s| !s.is_empty()) {
            self.conn.execute(
                "UPDATE settings SET host_name = ?1 WHERE id = 1",
                params![name],
            )?;
        }
        if let Some(email) = host_email.map(str::trim).filter(|s| !s.is_empty()) {
            self.conn.execute(
                "UPDATE settings SET host_email = ?1 WHERE id = 1",
                params![email],
            )?;
        }
        Ok(())
    }

    pub fn complete_setup_with_hash(
        &self,
        host_name: &str,
        host_email: &str,
        host_timezone: &str,
        public_base_url: &str,
        password_hash: &str,
    ) -> Result<(), String> {
        let clean_url = validate_public_base_url(public_base_url)?;
        let clean_name = sanitize_guest_text(host_name, 80, true);
        if clean_name.is_empty() {
            return Err("Host name is required.".to_string());
        }
        let clean_email = validate_guest_email(host_email)?;
        let clean_tz = host_timezone.trim();
        if clean_tz.parse::<chrono_tz::Tz>().is_err() {
            return Err("Invalid IANA timezone.".to_string());
        }
        self.conn
            .execute(
                "UPDATE settings
                 SET initialized = 1,
                     host_name = ?1,
                     host_email = ?2,
                     host_timezone = ?3,
                     public_base_url = ?4,
                     admin_password_hash = ?5
                 WHERE id = 1",
                params![clean_name, clean_email, clean_tz, clean_url, password_hash],
            )
            .map_err(|e| e.to_string())?;
        let _ = self.conn.execute("DELETE FROM admin_sessions", []);
        Ok(())
    }

    pub fn complete_setup(
        &self,
        host_name: &str,
        host_email: &str,
        host_timezone: &str,
        public_base_url: &str,
        password: &str,
    ) -> Result<(), String> {
        let hash = hash_password(password);
        self.complete_setup_with_hash(host_name, host_email, host_timezone, public_base_url, &hash)
    }

    pub fn get_settings(&self) -> rusqlite::Result<Settings> {
        let mut settings = self.conn.query_row(
            "SELECT initialized, host_name, host_email, host_timezone, public_base_url,
                    admin_password_hash, calendar_mode, ics_busy_url, simple_video_mode,
                    static_video_url, resend_api_key, smtp_url, smtp_from,
                    telegram_bot_token, telegram_chat_id, telegram_enabled,
                    google_client_id, google_client_secret, google_refresh_token,
                    google_account_email, google_calendar_id, google_write_sync,
                    google_auto_meet, buffer_minutes, daily_cap,
                    layout_theme, brand_name, accent_color, surface_tone, corner_style,
                    hide_powered_by, monogram_fallback, logo_data_uri, logo_filename,
                    secondary_color, secondary_auto, bg_pattern, bg_opacity,
                    bg_image_hash, bg_image_filename,
                    root_mode, host_headline, welcome_message, avatar_hash, avatar_filename,
                    csrf_secret, turnstile_enabled, turnstile_site_key, turnstile_secret_key,
                    turnstile_hostnames
             FROM settings WHERE id = 1",
            [],
            |r| {
                Ok(Settings {
                    initialized: r.get::<_, i64>(0)? != 0,
                    host_name: r.get(1)?,
                    host_email: r.get(2)?,
                    host_timezone: r.get(3)?,
                    public_base_url: r.get(4)?,
                    admin_password_hash: r.get(5)?,
                    calendar_mode: r.get(6)?,
                    ics_busy_url: r.get(7)?,
                    simple_video_mode: r.get(8)?,
                    static_video_url: r.get(9)?,
                    resend_api_key: r.get(10)?,
                    smtp_url: r.get(11)?,
                    smtp_from: r.get(12)?,
                    telegram_bot_token: r.get(13)?,
                    telegram_chat_id: r.get(14)?,
                    telegram_enabled: r.get::<_, i64>(15)? != 0,
                    google_client_id: r.get(16)?,
                    google_client_secret: r.get(17)?,
                    google_refresh_token: r.get(18)?,
                    google_account_email: r.get(19)?,
                    google_calendar_id: r.get(20)?,
                    google_write_sync: r.get::<_, i64>(21)? != 0,
                    google_auto_meet: r.get::<_, i64>(22)? != 0,
                    buffer_minutes: r.get(23)?,
                    daily_cap: r.get(24)?,
                    layout_theme: r.get(25)?,
                    brand_name: r.get(26)?,
                    accent_color: r.get(27)?,
                    surface_tone: r.get(28)?,
                    corner_style: r.get(29)?,
                    hide_powered_by: r.get::<_, i64>(30)? != 0,
                    monogram_fallback: r.get::<_, i64>(31)? != 0,
                    logo_data_uri: r.get(32)?,
                    logo_filename: r.get(33)?,
                    secondary_color: r.get(34)?,
                    secondary_auto: r.get::<_, i64>(35)? != 0,
                    bg_pattern: r.get(36)?,
                    bg_opacity: r.get(37)?,
                    bg_image_hash: r.get(38)?,
                    bg_image_filename: r.get(39)?,
                    root_mode: r.get(40)?,
                    host_headline: r.get(41)?,
                    welcome_message: r.get(42)?,
                    avatar_hash: r.get(43)?,
                    avatar_filename: r.get(44)?,
                    csrf_secret: r.get(45)?,
                    turnstile_enabled: r.get::<_, i64>(46)? != 0,
                    turnstile_site_key: r.get(47)?,
                    turnstile_secret_key: r.get(48)?,
                    turnstile_hostnames: r.get(49)?,
                    allowed_ics_urls: Vec::new(),
                })
            },
        )?;

        if let Ok(mut stmt) = self
            .conn
            .prepare("SELECT ics_url FROM calendar_sources WHERE kind = 'ics' AND ics_url != ''")
        {
            if let Ok(rows) = stmt.query_map([], |r| r.get::<_, String>(0)) {
                for url in rows.flatten() {
                    if !url.trim().is_empty() && !settings.allowed_ics_urls.contains(&url) {
                        settings.allowed_ics_urls.push(url);
                    }
                }
            }
        }
        Ok(settings)
    }

    pub fn update_appearance_v2(&self, upd: AppearanceV2Update<'_>) -> Result<(), String> {
        self.update_appearance(
            upd.layout_theme,
            upd.brand_name,
            upd.accent_color,
            upd.surface_tone,
            upd.corner_style,
            upd.hide_powered_by,
            upd.monogram_fallback,
            upd.logo_data_uri,
            upd.logo_filename,
            upd.clear_logo,
        )?;

        let secondary = sanitize_hex_color_or(upd.secondary_color, "#FFF1EB");
        let opacity = upd.bg_opacity.clamp(0, 40);
        let mut pattern = match upd.bg_pattern.trim() {
            "dots" => "dots",
            "grid" => "grid",
            "topo" => "topo",
            "mesh" => "mesh",
            "custom" => "custom",
            _ => "none",
        };
        let clean_bg_fname: String = upd.bg_image_filename.trim().chars().take(96).collect();

        if upd.clear_bg_image {
            if pattern == "custom" {
                pattern = "none";
            }
            self.conn
                .execute(
                    "UPDATE settings
                     SET secondary_color = ?1, secondary_auto = ?2, bg_pattern = ?3,
                         bg_opacity = ?4, bg_image_data_uri = '', bg_image_hash = '', bg_image_filename = ''
                     WHERE id = 1",
                    params![
                        secondary,
                        if upd.secondary_auto { 1 } else { 0 },
                        pattern,
                        opacity
                    ],
                )
                .map_err(|e| e.to_string())?;
        } else if !upd.bg_image_data_uri.trim().is_empty() {
            let valid_bg = validate_wallpaper_data_uri(upd.bg_image_data_uri)?;
            let bg_hash = sha256_hex(&valid_bg)[..16].to_string();
            if pattern == "none" {
                pattern = "custom";
            }
            self.conn
                .execute(
                    "UPDATE settings
                     SET secondary_color = ?1, secondary_auto = ?2, bg_pattern = ?3,
                         bg_opacity = ?4, bg_image_data_uri = ?5, bg_image_hash = ?6, bg_image_filename = ?7
                     WHERE id = 1",
                    params![
                        secondary,
                        if upd.secondary_auto { 1 } else { 0 },
                        pattern,
                        opacity,
                        valid_bg,
                        bg_hash,
                        clean_bg_fname
                    ],
                )
                .map_err(|e| e.to_string())?;
        } else {
            self.conn
                .execute(
                    "UPDATE settings
                     SET secondary_color = ?1, secondary_auto = ?2, bg_pattern = ?3,
                         bg_opacity = ?4
                     WHERE id = 1",
                    params![
                        secondary,
                        if upd.secondary_auto { 1 } else { 0 },
                        pattern,
                        opacity
                    ],
                )
                .map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn update_appearance(
        &self,
        layout_theme: &str,
        brand_name: &str,
        accent_color: &str,
        surface_tone: &str,
        corner_style: &str,
        hide_powered_by: bool,
        monogram_fallback: bool,
        logo_data_uri: &str,
        logo_filename: &str,
        clear_logo: bool,
    ) -> Result<(), String> {
        let theme = match layout_theme.trim() {
            "centered" => "centered",
            "sidebar" => "sidebar",
            _ => "editorial",
        };
        let tone = match surface_tone.trim() {
            "crisp" => "crisp",
            "slate" => "slate",
            "carbon" => "carbon",
            _ => "warm",
        };
        let corners = match corner_style.trim() {
            "sharp" => "sharp",
            "pill" => "pill",
            _ => "rounded",
        };
        let accent = sanitize_hex_color(accent_color);
        let clean_brand: String = brand_name.trim().chars().take(64).collect();
        let clean_fname: String = logo_filename.trim().chars().take(96).collect();

        if clear_logo {
            self.conn
                .execute(
                    "UPDATE settings
                     SET layout_theme = ?1, brand_name = ?2, accent_color = ?3,
                         surface_tone = ?4, corner_style = ?5, hide_powered_by = ?6,
                         monogram_fallback = ?7, logo_data_uri = '', logo_filename = ''
                     WHERE id = 1",
                    params![
                        theme,
                        clean_brand,
                        accent,
                        tone,
                        corners,
                        if hide_powered_by { 1 } else { 0 },
                        if monogram_fallback { 1 } else { 0 }
                    ],
                )
                .map_err(|e| e.to_string())?;
        } else if !logo_data_uri.trim().is_empty() {
            let valid_uri = validate_logo_data_uri(logo_data_uri)?;
            self.conn
                .execute(
                    "UPDATE settings
                     SET layout_theme = ?1, brand_name = ?2, accent_color = ?3,
                         surface_tone = ?4, corner_style = ?5, hide_powered_by = ?6,
                         monogram_fallback = ?7, logo_data_uri = ?8, logo_filename = ?9
                     WHERE id = 1",
                    params![
                        theme,
                        clean_brand,
                        accent,
                        tone,
                        corners,
                        if hide_powered_by { 1 } else { 0 },
                        if monogram_fallback { 1 } else { 0 },
                        valid_uri,
                        clean_fname
                    ],
                )
                .map_err(|e| e.to_string())?;
        } else {
            self.conn
                .execute(
                    "UPDATE settings
                     SET layout_theme = ?1, brand_name = ?2, accent_color = ?3,
                         surface_tone = ?4, corner_style = ?5, hide_powered_by = ?6,
                         monogram_fallback = ?7
                     WHERE id = 1",
                    params![
                        theme,
                        clean_brand,
                        accent,
                        tone,
                        corners,
                        if hide_powered_by { 1 } else { 0 },
                        if monogram_fallback { 1 } else { 0 }
                    ],
                )
                .map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    pub fn get_wallpaper_data_uri(&self) -> rusqlite::Result<String> {
        self.conn.query_row(
            "SELECT bg_image_data_uri FROM settings WHERE id = 1",
            [],
            |r| r.get(0),
        )
    }

    pub fn get_avatar_data_uri(&self) -> rusqlite::Result<String> {
        self.conn.query_row(
            "SELECT avatar_data_uri FROM settings WHERE id = 1",
            [],
            |r| r.get(0),
        )
    }

    pub fn update_public_profile(&self, upd: PublicProfileUpdate<'_>) -> Result<(), String> {
        let mode = if upd.root_mode.trim() == "redirect" {
            "redirect"
        } else {
            "directory"
        };
        let clean_name: String = upd.host_name.trim().chars().take(80).collect();
        let headline: String = upd.host_headline.trim().chars().take(120).collect();
        let welcome: String = upd
            .welcome_message
            .replace("\r\n", "\n")
            .trim()
            .chars()
            .take(600)
            .collect();
        let clean_fname: String = upd.avatar_filename.trim().chars().take(96).collect();

        if upd.clear_avatar {
            self.conn
                .execute(
                    "UPDATE settings
                     SET root_mode = ?1, host_headline = ?2, welcome_message = ?3,
                         avatar_data_uri = '', avatar_hash = '', avatar_filename = ''
                     WHERE id = 1",
                    params![mode, headline, welcome],
                )
                .map_err(|e| e.to_string())?;
        } else if !upd.avatar_data_uri.trim().is_empty() {
            let valid_avatar = validate_avatar_data_uri(upd.avatar_data_uri)?;
            let hash = sha256_hex(&valid_avatar)[..16].to_string();
            self.conn
                .execute(
                    "UPDATE settings
                     SET root_mode = ?1, host_headline = ?2, welcome_message = ?3,
                         avatar_data_uri = ?4, avatar_hash = ?5, avatar_filename = ?6
                     WHERE id = 1",
                    params![mode, headline, welcome, valid_avatar, hash, clean_fname],
                )
                .map_err(|e| e.to_string())?;
        } else {
            self.conn
                .execute(
                    "UPDATE settings
                     SET root_mode = ?1, host_headline = ?2, welcome_message = ?3
                     WHERE id = 1",
                    params![mode, headline, welcome],
                )
                .map_err(|e| e.to_string())?;
        }

        if !clean_name.is_empty() {
            self.conn
                .execute(
                    "UPDATE settings SET host_name = ?1 WHERE id = 1",
                    params![clean_name],
                )
                .map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    pub fn reset_appearance(&self) -> rusqlite::Result<()> {
        self.conn.execute(
            "UPDATE settings
             SET layout_theme = 'editorial',
                 brand_name = '',
                 accent_color = '#903F00',
                 secondary_color = '#FFF1EB',
                 secondary_auto = 1,
                 bg_pattern = 'none',
                 bg_opacity = 15,
                 bg_image_data_uri = '',
                 bg_image_hash = '',
                 bg_image_filename = '',
                 surface_tone = 'warm',
                 corner_style = 'rounded',
                 hide_powered_by = 0,
                 monogram_fallback = 1,
                 logo_data_uri = '',
                 logo_filename = ''
             WHERE id = 1",
            [],
        )?;
        Ok(())
    }

    pub fn verify_admin_password(&self, password: &str) -> rusqlite::Result<bool> {
        let settings = self.get_settings()?;
        Ok(verify_password(password, &settings.admin_password_hash))
    }

    pub fn create_admin_session(&self) -> rusqlite::Result<String> {
        let raw = random_hex(32);
        let hash = sha256_hex(&raw);
        let now = Utc::now();
        let now_iso = now.to_rfc3339();
        let expires = (now + Duration::days(14)).to_rfc3339();
        self.conn.execute(
            "INSERT INTO admin_sessions (token_hash, expires_at, last_active_at) VALUES (?1, ?2, ?3)",
            params![hash, expires, now_iso],
        )?;
        Ok(raw)
    }

    pub fn validate_admin_session(&self, raw_cookie: &str) -> rusqlite::Result<bool> {
        self.validate_admin_session_at(raw_cookie, Utc::now())
    }

    pub fn validate_admin_session_at(
        &self,
        raw_cookie: &str,
        now: DateTime<Utc>,
    ) -> rusqlite::Result<bool> {
        let hash = sha256_hex(raw_cookie);
        let row: Option<(String, String)> = self
            .conn
            .query_row(
                "SELECT expires_at, last_active_at FROM admin_sessions WHERE token_hash = ?1",
                params![hash],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        match row {
            Some((exp_ts, last_ts)) => {
                let not_expired = DateTime::parse_from_rfc3339(&exp_ts)
                    .map(|dt| dt.with_timezone(&Utc) > now)
                    .unwrap_or(false);
                if !not_expired {
                    let _ = self.conn.execute(
                        "DELETE FROM admin_sessions WHERE token_hash = ?1",
                        params![hash],
                    );
                    return Ok(false);
                }

                let mut needs_touch = false;
                if last_ts.trim().is_empty() {
                    needs_touch = true;
                } else {
                    match DateTime::parse_from_rfc3339(&last_ts) {
                        Ok(dt) => {
                            let idle = now.signed_duration_since(dt.with_timezone(&Utc));
                            if idle > Duration::hours(ADMIN_SESSION_IDLE_HOURS) {
                                let _ = self.conn.execute(
                                    "DELETE FROM admin_sessions WHERE token_hash = ?1",
                                    params![hash],
                                );
                                return Ok(false);
                            }
                            if idle >= Duration::seconds(60) {
                                needs_touch = true;
                            }
                        }
                        Err(_) => {
                            let _ = self.conn.execute(
                                "DELETE FROM admin_sessions WHERE token_hash = ?1",
                                params![hash],
                            );
                            return Ok(false);
                        }
                    }
                }

                if needs_touch {
                    let _ = self.conn.execute(
                        "UPDATE admin_sessions SET last_active_at = ?1 WHERE token_hash = ?2",
                        params![now.to_rfc3339(), hash],
                    );
                }
                Ok(true)
            }
            None => Ok(false),
        }
    }

    pub fn delete_admin_session(&self, raw_cookie: &str) -> rusqlite::Result<()> {
        let hash = sha256_hex(raw_cookie);
        self.conn.execute(
            "DELETE FROM admin_sessions WHERE token_hash = ?1",
            params![hash],
        )?;
        Ok(())
    }

    pub fn cleanup_expired_admin_sessions(&self) -> rusqlite::Result<()> {
        let now = Utc::now();
        let now_iso = now.to_rfc3339();
        let idle_cutoff = (now - Duration::hours(ADMIN_SESSION_IDLE_HOURS)).to_rfc3339();
        self.conn.execute(
            "DELETE FROM admin_sessions WHERE expires_at <= ?1 OR (last_active_at != '' AND last_active_at <= ?2)",
            params![now_iso, idle_cutoff],
        )?;
        Ok(())
    }

    pub fn delete_all_admin_sessions(&self) -> rusqlite::Result<()> {
        self.conn.execute("DELETE FROM admin_sessions", [])?;
        Ok(())
    }

    pub fn set_calendar_mode(&self, mode: &str) -> rusqlite::Result<()> {
        let normalized = if mode == "advanced" {
            "advanced"
        } else {
            "simple"
        };
        self.conn.execute(
            "UPDATE settings SET calendar_mode = ?1 WHERE id = 1",
            params![normalized],
        )?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn update_simple_mode(
        &self,
        host_email: &str,
        ics_busy_url: &str,
        simple_video_mode: &str,
        static_video_url: &str,
        resend_api_key: &str,
        smtp_url: &str,
        smtp_from: &str,
        telegram_bot_token: &str,
        telegram_chat_id: &str,
        telegram_enabled: bool,
        activate: bool,
    ) -> rusqlite::Result<()> {
        let video_mode = if simple_video_mode == "static" {
            "static"
        } else {
            "jitsi"
        };
        let safe_static_url = if !static_video_url.trim().is_empty() {
            validate_https_meeting_url(static_video_url).unwrap_or_default()
        } else {
            String::new()
        };
        self.conn.execute(
            "UPDATE settings
             SET host_email = CASE WHEN ?1 != '' THEN ?1 ELSE host_email END,
                 ics_busy_url = ?2,
                 simple_video_mode = ?3,
                 static_video_url = ?4,
                 resend_api_key = CASE WHEN ?5 != '' THEN ?5 ELSE resend_api_key END,
                 smtp_url = CASE WHEN ?6 != '' THEN ?6 ELSE smtp_url END,
                 smtp_from = ?7,
                 telegram_bot_token = CASE WHEN ?8 != '' THEN ?8 ELSE telegram_bot_token END,
                 telegram_chat_id = ?9,
                 telegram_enabled = ?10,
                 calendar_mode = CASE WHEN ?11 = 1 THEN 'simple' ELSE calendar_mode END
             WHERE id = 1",
            params![
                host_email.trim(),
                ics_busy_url.trim(),
                video_mode,
                safe_static_url,
                resend_api_key.trim(),
                smtp_url.trim(),
                smtp_from.trim(),
                telegram_bot_token.trim(),
                telegram_chat_id.trim(),
                if telegram_enabled { 1 } else { 0 },
                if activate { 1 } else { 0 }
            ],
        )?;
        Ok(())
    }

    pub fn update_advanced_mode(
        &self,
        google_client_id: &str,
        google_client_secret: &str,
        google_calendar_id: &str,
        google_write_sync: bool,
        google_auto_meet: bool,
        activate: bool,
    ) -> rusqlite::Result<()> {
        let cal_id = if google_calendar_id.trim().is_empty() {
            "primary"
        } else {
            google_calendar_id.trim()
        };
        self.conn.execute(
            "UPDATE settings
             SET google_client_id = ?1,
                 google_client_secret = CASE WHEN ?2 != '' THEN ?2 ELSE google_client_secret END,
                 google_calendar_id = ?3,
                 google_write_sync = ?4,
                 google_auto_meet = ?5,
                 calendar_mode = CASE WHEN ?6 = 1 THEN 'advanced' ELSE calendar_mode END
             WHERE id = 1",
            params![
                google_client_id.trim(),
                google_client_secret.trim(),
                cal_id,
                if google_write_sync { 1 } else { 0 },
                if google_auto_meet { 1 } else { 0 },
                if activate { 1 } else { 0 }
            ],
        )?;
        Ok(())
    }

    pub fn save_quick_connect_ics(&self, ics_busy_url: &str) -> rusqlite::Result<()> {
        self.conn.execute(
            "UPDATE settings SET ics_busy_url = ?1, calendar_mode = 'simple' WHERE id = 1",
            params![ics_busy_url.trim()],
        )?;
        Ok(())
    }

    pub fn update_video_mode(
        &self,
        simple_video_mode: &str,
        static_video_url: &str,
    ) -> Result<(), String> {
        let mode = if simple_video_mode == "static" {
            "static"
        } else {
            "jitsi"
        };
        let clean_url = if mode == "static" {
            validate_https_meeting_url(static_video_url)?
        } else {
            String::new()
        };
        self.conn
            .execute(
                "UPDATE settings SET simple_video_mode = ?1, static_video_url = ?2 WHERE id = 1",
                params![mode, clean_url],
            )
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn update_video_preference(
        &self,
        provider: &str,
        static_video_url: &str,
    ) -> Result<(), String> {
        match provider {
            "google_meet" => {
                self.conn
                    .execute("UPDATE settings SET google_auto_meet = 1 WHERE id = 1", [])
                    .map_err(|e| e.to_string())?;
            }
            "static" => {
                let clean_url = validate_https_meeting_url(static_video_url)?;
                self.conn
                    .execute(
                        "UPDATE settings SET google_auto_meet = 0, simple_video_mode = 'static', static_video_url = ?1 WHERE id = 1",
                        params![clean_url],
                    )
                    .map_err(|e| e.to_string())?;
            }
            _ => {
                self.conn
                    .execute(
                        "UPDATE settings SET google_auto_meet = 0, simple_video_mode = 'jitsi' WHERE id = 1",
                        [],
                    )
                    .map_err(|e| e.to_string())?;
            }
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn update_notification_channels(
        &self,
        host_email: &str,
        resend_api_key: &str,
        smtp_url: &str,
        smtp_from: &str,
        telegram_bot_token: &str,
        telegram_chat_id: &str,
        telegram_enabled: bool,
    ) -> rusqlite::Result<()> {
        self.conn.execute(
            "UPDATE settings
             SET host_email = CASE WHEN ?1 != '' THEN ?1 ELSE host_email END,
                 resend_api_key = CASE WHEN ?2 != '' THEN ?2 ELSE resend_api_key END,
                 smtp_url = CASE WHEN ?3 != '' THEN ?3 ELSE smtp_url END,
                 smtp_from = ?4,
                 telegram_bot_token = CASE WHEN ?5 != '' THEN ?5 ELSE telegram_bot_token END,
                 telegram_chat_id = ?6,
                 telegram_enabled = ?7
             WHERE id = 1",
            params![
                host_email.trim(),
                resend_api_key.trim(),
                smtp_url.trim(),
                smtp_from.trim(),
                telegram_bot_token.trim(),
                telegram_chat_id.trim(),
                if telegram_enabled { 1 } else { 0 }
            ],
        )?;
        Ok(())
    }

    pub fn list_calendar_sources(&self) -> rusqlite::Result<Vec<CalendarSource>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, kind, label, account_email, google_calendar_id, google_refresh_token,
                    ics_url, check_conflicts, is_write_target, cached_count, last_error, created_at,
                    oauth_scopes
             FROM calendar_sources
             ORDER BY is_write_target DESC, id ASC",
        )?;
        let rows = stmt.query_map([], map_calendar_source_row)?;
        rows.collect()
    }

    pub fn get_calendar_source(&self, id: i64) -> rusqlite::Result<Option<CalendarSource>> {
        self.conn
            .query_row(
                "SELECT id, kind, label, account_email, google_calendar_id, google_refresh_token,
                        ics_url, check_conflicts, is_write_target, cached_count, last_error, created_at,
                        oauth_scopes
                 FROM calendar_sources WHERE id = ?1",
                params![id],
                map_calendar_source_row,
            )
            .optional()
    }

    pub fn get_write_target_google_source(&self) -> rusqlite::Result<Option<CalendarSource>> {
        self.conn
            .query_row(
                "SELECT id, kind, label, account_email, google_calendar_id, google_refresh_token,
                        ics_url, check_conflicts, is_write_target, cached_count, last_error, created_at,
                        oauth_scopes
                 FROM calendar_sources
                 WHERE kind = 'google_oauth' AND google_refresh_token != ''
                 ORDER BY is_write_target DESC, id ASC
                 LIMIT 1",
                [],
                map_calendar_source_row,
            )
            .optional()
    }

    pub fn update_calendar_source_scopes(&self, id: i64, scopes: &str) -> rusqlite::Result<()> {
        self.conn.execute(
            "UPDATE calendar_sources SET oauth_scopes = ?1 WHERE id = ?2",
            params![scopes.trim(), id],
        )?;
        Ok(())
    }

    pub fn add_or_update_google_source(
        &self,
        label: &str,
        account_email: &str,
        calendar_id: &str,
        refresh_token: &str,
    ) -> Result<CalendarSource, String> {
        let clean_email = account_email.trim();
        let clean_cal_id = if calendar_id.trim().is_empty() {
            "primary"
        } else {
            calendar_id.trim()
        };
        let clean_token = refresh_token.trim();
        if clean_token.is_empty() {
            return Err("Missing Google refresh token.".to_string());
        }

        let existing_id: Option<i64> = self
            .conn
            .query_row(
                "SELECT id FROM calendar_sources
                 WHERE kind = 'google_oauth' AND lower(account_email) = lower(?1) AND google_calendar_id = ?2",
                params![clean_email, clean_cal_id],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| e.to_string())?;

        let target_id = if let Some(id) = existing_id {
            self.conn
                .execute(
                    "UPDATE calendar_sources
                     SET google_refresh_token = ?1, check_conflicts = 1, last_error = ''
                     WHERE id = ?2",
                    params![clean_token, id],
                )
                .map_err(|e| e.to_string())?;
            id
        } else {
            let total: usize = self
                .conn
                .query_row("SELECT COUNT(*) FROM calendar_sources", [], |r| {
                    r.get::<_, i64>(0)
                })
                .map_err(|e| e.to_string())? as usize;
            if total >= MAX_CALENDAR_SOURCES {
                return Err(format!(
                    "Maximum of {MAX_CALENDAR_SOURCES} connected calendars reached. Remove one before adding another."
                ));
            }
            let has_write_target: i64 = self
                .conn
                .query_row(
                    "SELECT COUNT(*) FROM calendar_sources WHERE kind = 'google_oauth' AND is_write_target = 1",
                    [],
                    |r| r.get(0),
                )
                .unwrap_or(0);
            let google_count: i64 = self
                .conn
                .query_row(
                    "SELECT COUNT(*) FROM calendar_sources WHERE kind = 'google_oauth'",
                    [],
                    |r| r.get(0),
                )
                .unwrap_or(0);
            let final_label = if !label.trim().is_empty() {
                label.trim().to_string()
            } else if google_count == 0 {
                "Personal Google".to_string()
            } else {
                format!("Google Account {}", google_count + 1)
            };
            let is_write = if has_write_target == 0 { 1 } else { 0 };
            let now = Utc::now().to_rfc3339();
            self.conn
                .execute(
                    "INSERT INTO calendar_sources
                     (kind, label, account_email, google_calendar_id, google_refresh_token, ics_url, check_conflicts, is_write_target, cached_count, last_error, created_at)
                     VALUES ('google_oauth', ?1, ?2, ?3, ?4, '', 1, ?5, 0, '', ?6)",
                    params![final_label, clean_email, clean_cal_id, clean_token, is_write, now],
                )
                .map_err(|e| e.to_string())?;
            self.conn.last_insert_rowid()
        };

        let src = self
            .get_calendar_source(target_id)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| "Failed to load saved calendar source.".to_string())?;

        if src.is_write_target {
            let _ = self.conn.execute(
                "UPDATE settings
                 SET google_refresh_token = ?1, google_account_email = ?2,
                     google_calendar_id = ?3, calendar_mode = 'advanced'
                 WHERE id = 1",
                params![src.google_refresh_token, src.account_email, src.google_calendar_id],
            );
        }
        Ok(src)
    }

    pub fn add_ics_source(&self, label: &str, ics_url: &str) -> Result<CalendarSource, String> {
        let clean_url = ics_url.trim();
        let parsed = reqwest::Url::parse(clean_url)
            .map_err(|_| "Please enter a valid https:// calendar (.ics) URL.".to_string())?;
        if parsed.scheme() != "https" {
            return Err("Calendar feed URL must use https://.".to_string());
        }
        let host = parsed
            .host_str()
            .ok_or_else(|| "Calendar feed URL is missing a host.".to_string())?;
        if crate::outbound::is_private_or_loopback_host(host) {
            return Err("Private or local network calendar URLs are not allowed.".to_string());
        }

        let final_label = if label.trim().is_empty() {
            derive_ics_label(clean_url)
        } else {
            label.trim().chars().take(64).collect()
        };

        let existing_id: Option<i64> = self
            .conn
            .query_row(
                "SELECT id FROM calendar_sources WHERE kind = 'ics' AND ics_url = ?1",
                params![clean_url],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| e.to_string())?;

        let target_id = if let Some(id) = existing_id {
            self.conn
                .execute(
                    "UPDATE calendar_sources
                     SET label = ?1, check_conflicts = 1, last_error = ''
                     WHERE id = ?2",
                    params![final_label, id],
                )
                .map_err(|e| e.to_string())?;
            id
        } else {
            let total: usize = self
                .conn
                .query_row("SELECT COUNT(*) FROM calendar_sources", [], |r| {
                    r.get::<_, i64>(0)
                })
                .map_err(|e| e.to_string())? as usize;
            if total >= MAX_CALENDAR_SOURCES {
                return Err(format!(
                    "Maximum of {MAX_CALENDAR_SOURCES} connected calendars reached. Remove one before adding another."
                ));
            }
            let now = Utc::now().to_rfc3339();
            self.conn
                .execute(
                    "INSERT INTO calendar_sources
                     (kind, label, account_email, google_calendar_id, google_refresh_token, ics_url, check_conflicts, is_write_target, cached_count, last_error, created_at)
                     VALUES ('ics', ?1, '', '', '', ?2, 1, 0, 0, '', ?3)",
                    params![final_label, clean_url, now],
                )
                .map_err(|e| e.to_string())?;
            self.conn.last_insert_rowid()
        };

        self.get_calendar_source(target_id)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| "Failed to load saved iCal source.".to_string())
    }

    pub fn toggle_calendar_source(&self, id: i64) -> Result<bool, String> {
        let cur: Option<i64> = self
            .conn
            .query_row(
                "SELECT check_conflicts FROM calendar_sources WHERE id = ?1",
                params![id],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| e.to_string())?;
        let Some(val) = cur else {
            return Err("Calendar source not found.".to_string());
        };
        let next = if val != 0 { 0 } else { 1 };
        self.conn
            .execute(
                "UPDATE calendar_sources SET check_conflicts = ?1 WHERE id = ?2",
                params![next, id],
            )
            .map_err(|e| e.to_string())?;
        Ok(next != 0)
    }

    pub fn set_write_target_calendar(&self, id: i64) -> Result<(), String> {
        let src = self
            .get_calendar_source(id)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| "Calendar source not found.".to_string())?;
        if src.kind != "google_oauth" {
            return Err("Only Google Calendar accounts can be set as the write target.".to_string());
        }
        self.conn
            .execute(
                "UPDATE calendar_sources SET is_write_target = CASE WHEN id = ?1 THEN 1 ELSE 0 END",
                params![id],
            )
            .map_err(|e| e.to_string())?;
        self.conn
            .execute(
                "UPDATE settings
                 SET google_refresh_token = ?1, google_account_email = ?2,
                     google_calendar_id = ?3, calendar_mode = 'advanced'
                 WHERE id = 1",
                params![src.google_refresh_token, src.account_email, src.google_calendar_id],
            )
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn delete_calendar_source(&self, id: i64) -> Result<(), String> {
        let existing = self
            .get_calendar_source(id)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| "Calendar source not found.".to_string())?;

        self.conn
            .execute("DELETE FROM calendar_sources WHERE id = ?1", params![id])
            .map_err(|e| e.to_string())?;
        self.conn
            .execute(
                "DELETE FROM busy_blocks WHERE source = ?1",
                params![format!("cal:{id}")],
            )
            .map_err(|e| e.to_string())?;

        if existing.is_write_target {
            if let Ok(Some(next_google)) = self.get_write_target_google_source() {
                let _ = self.set_write_target_calendar(next_google.id);
            } else {
                let _ = self.conn.execute(
                    "UPDATE settings
                     SET google_refresh_token = '', google_account_email = '', calendar_mode = 'simple'
                     WHERE id = 1",
                    [],
                );
            }
        }
        Ok(())
    }

    pub fn replace_calendar_source_cache(
        &mut self,
        source_id: i64,
        blocks: &[(DateTime<Utc>, DateTime<Utc>)],
    ) -> rusqlite::Result<()> {
        let source_key = format!("cal:{source_id}");
        let tx = self.conn.transaction()?;
        tx.execute(
            "DELETE FROM busy_blocks WHERE source = ?1",
            params![source_key],
        )?;
        for (start, end) in blocks {
            tx.execute(
                "INSERT INTO busy_blocks (source, title, start_utc, end_utc) VALUES (?1, 'Connected Calendar', ?2, ?3)",
                params![source_key, start.to_rfc3339(), end.to_rfc3339()],
            )?;
        }
        tx.execute(
            "UPDATE calendar_sources SET cached_count = ?1, last_error = '' WHERE id = ?2",
            params![blocks.len() as i64, source_id],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn set_calendar_source_error(&self, source_id: i64, err: &str) -> rusqlite::Result<()> {
        let short: String = err.chars().take(180).collect();
        self.conn.execute(
            "UPDATE calendar_sources SET last_error = ?1 WHERE id = ?2",
            params![short, source_id],
        )?;
        Ok(())
    }

    pub fn clear_legacy_external_caches(&self) -> rusqlite::Result<()> {
        self.conn.execute(
            "DELETE FROM busy_blocks WHERE source IN ('google_cache', 'ics_cache')",
            [],
        )?;
        Ok(())
    }

    pub fn count_ics_cached_blocks(&self) -> rusqlite::Result<i64> {
        self.conn.query_row(
            "SELECT COUNT(*) FROM busy_blocks WHERE source = 'ics_cache'",
            [],
            |r| r.get(0),
        )
    }

    pub fn count_google_cached_blocks(&self) -> rusqlite::Result<i64> {
        self.conn.query_row(
            "SELECT COUNT(*) FROM busy_blocks WHERE source = 'google_cache'",
            [],
            |r| r.get(0),
        )
    }

    pub fn save_google_oauth_tokens(
        &self,
        refresh_token: &str,
        account_email: &str,
    ) -> rusqlite::Result<()> {
        self.conn.execute(
            "UPDATE settings
             SET google_refresh_token = ?1,
                 google_account_email = ?2,
                 calendar_mode = 'advanced'
             WHERE id = 1",
            params![refresh_token, account_email],
        )?;
        Ok(())
    }

    pub fn update_availability(
        &mut self,
        rules: &[AvailabilityRule],
        buffer_minutes: i64,
        daily_cap: i64,
    ) -> rusqlite::Result<()> {
        let tx = self.conn.transaction()?;
        for rule in rules {
            tx.execute(
                "INSERT INTO availability_rules (weekday, enabled, start_time, end_time)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(weekday) DO UPDATE SET
                   enabled = excluded.enabled,
                   start_time = excluded.start_time,
                   end_time = excluded.end_time",
                params![
                    rule.weekday,
                    if rule.enabled { 1 } else { 0 },
                    rule.start_time,
                    rule.end_time
                ],
            )?;
        }
        tx.execute(
            "UPDATE settings SET buffer_minutes = ?1, daily_cap = ?2 WHERE id = 1",
            params![buffer_minutes.clamp(0, 120), daily_cap.clamp(1, 50)],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn update_availability_and_tz(
        &mut self,
        rules: &[AvailabilityRule],
        buffer_minutes: i64,
        daily_cap: i64,
        host_timezone: Option<&str>,
    ) -> rusqlite::Result<()> {
        self.update_availability(rules, buffer_minutes, daily_cap)?;
        if let Some(tz) = host_timezone {
            let trimmed = tz.trim();
            if !trimmed.is_empty() && trimmed.parse::<chrono_tz::Tz>().is_ok() {
                self.conn.execute(
                    "UPDATE settings SET host_timezone = ?1 WHERE id = 1",
                    params![trimmed],
                )?;
            }
        }
        Ok(())
    }

    pub fn list_meeting_types(&self) -> rusqlite::Result<Vec<MeetingType>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, slug, title, duration_minutes, description, location_label, active, topic_color, show_on_directory
             FROM meeting_types WHERE active = 1 ORDER BY duration_minutes ASC, id ASC",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(MeetingType {
                id: r.get(0)?,
                slug: r.get(1)?,
                title: r.get(2)?,
                duration_minutes: r.get(3)?,
                description: r.get(4)?,
                location_label: r.get(5)?,
                active: r.get::<_, i64>(6)? != 0,
                topic_color: sanitize_topic_color(&r.get::<_, String>(7)?),
                show_on_directory: r.get::<_, i64>(8)? != 0,
            })
        })?;
        rows.collect()
    }

    pub fn list_directory_meeting_types(&self) -> rusqlite::Result<Vec<MeetingType>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, slug, title, duration_minutes, description, location_label, active, topic_color, show_on_directory
             FROM meeting_types WHERE active = 1 AND show_on_directory = 1 ORDER BY duration_minutes ASC, id ASC",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(MeetingType {
                id: r.get(0)?,
                slug: r.get(1)?,
                title: r.get(2)?,
                duration_minutes: r.get(3)?,
                description: r.get(4)?,
                location_label: r.get(5)?,
                active: r.get::<_, i64>(6)? != 0,
                topic_color: sanitize_topic_color(&r.get::<_, String>(7)?),
                show_on_directory: r.get::<_, i64>(8)? != 0,
            })
        })?;
        rows.collect()
    }

    pub fn list_all_meeting_types(&self) -> rusqlite::Result<Vec<MeetingType>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, slug, title, duration_minutes, description, location_label, active, topic_color, show_on_directory
             FROM meeting_types ORDER BY active DESC, duration_minutes ASC, id ASC",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(MeetingType {
                id: r.get(0)?,
                slug: r.get(1)?,
                title: r.get(2)?,
                duration_minutes: r.get(3)?,
                description: r.get(4)?,
                location_label: r.get(5)?,
                active: r.get::<_, i64>(6)? != 0,
                topic_color: sanitize_topic_color(&r.get::<_, String>(7)?),
                show_on_directory: r.get::<_, i64>(8)? != 0,
            })
        })?;
        rows.collect()
    }

    pub fn upsert_meeting_type(
        &self,
        slug: &str,
        title: &str,
        duration_minutes: i64,
        location_label: &str,
        description: &str,
    ) -> Result<MeetingType, String> {
        let existing_count: usize = self
            .conn
            .query_row("SELECT COUNT(*) FROM meeting_types", [], |r| r.get::<_, i64>(0))
            .unwrap_or(0)
            .max(0) as usize;
        let default_color = TOPIC_COLOR_PRESETS[existing_count % TOPIC_COLOR_PRESETS.len()].0;

        let clean_slug = validate_meeting_slug(slug)?;
        let clean_title = title.trim();
        if clean_title.is_empty() {
            return Err("Meeting title is required.".to_string());
        }
        let duration = duration_minutes.clamp(10, 240);
        let location = if location_label.trim().is_empty() {
            "Google Meet / Auto-Jitsi"
        } else {
            location_label.trim()
        };
        let desc = description.trim();

        self.conn
            .execute(
                "INSERT INTO meeting_types (slug, title, duration_minutes, description, location_label, active, topic_color, show_on_directory)
                 VALUES (?1, ?2, ?3, ?4, ?5, 1, ?6, 1)
                 ON CONFLICT(slug) DO UPDATE SET
                   title = excluded.title,
                   duration_minutes = excluded.duration_minutes,
                   description = excluded.description,
                   location_label = excluded.location_label,
                   active = 1",
                params![clean_slug, clean_title, duration, desc, location, default_color],
            )
            .map_err(|e| e.to_string())?;

        self.get_meeting_type_by_slug(&clean_slug)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| "Failed to load saved meeting type.".to_string())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn upsert_meeting_type_full(
        &self,
        slug: &str,
        title: &str,
        duration_minutes: i64,
        location_label: &str,
        description: &str,
        topic_color: &str,
        show_on_directory: bool,
    ) -> Result<MeetingType, String> {
        let clean_slug = validate_meeting_slug(slug)?;
        let clean_title = title.trim();
        if clean_title.is_empty() {
            return Err("Meeting title is required.".to_string());
        }
        let duration = duration_minutes.clamp(10, 240);
        let location = if location_label.trim().is_empty() {
            "Google Meet / Auto-Jitsi"
        } else {
            location_label.trim()
        };
        let desc = description.trim();
        let color = sanitize_topic_color(topic_color);
        let show_dir = if show_on_directory { 1_i64 } else { 0_i64 };

        self.conn
            .execute(
                "INSERT INTO meeting_types (slug, title, duration_minutes, description, location_label, active, topic_color, show_on_directory)
                 VALUES (?1, ?2, ?3, ?4, ?5, 1, ?6, ?7)
                 ON CONFLICT(slug) DO UPDATE SET
                   title = excluded.title,
                   duration_minutes = excluded.duration_minutes,
                   description = excluded.description,
                   location_label = excluded.location_label,
                   topic_color = excluded.topic_color,
                   show_on_directory = excluded.show_on_directory,
                   active = 1",
                params![clean_slug, clean_title, duration, desc, location, color, show_dir],
            )
            .map_err(|e| e.to_string())?;

        self.get_meeting_type_by_slug(&clean_slug)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| "Failed to load saved meeting type.".to_string())
    }

    pub fn get_meeting_type_by_id(&self, id: i64) -> rusqlite::Result<Option<MeetingType>> {
        self.conn
            .query_row(
                "SELECT id, slug, title, duration_minutes, description, location_label, active, topic_color, show_on_directory
                 FROM meeting_types WHERE id = ?1",
                params![id],
                |r| {
                    Ok(MeetingType {
                        id: r.get(0)?,
                        slug: r.get(1)?,
                        title: r.get(2)?,
                        duration_minutes: r.get(3)?,
                        description: r.get(4)?,
                        location_label: r.get(5)?,
                        active: r.get::<_, i64>(6)? != 0,
                        topic_color: sanitize_topic_color(&r.get::<_, String>(7)?),
                        show_on_directory: r.get::<_, i64>(8)? != 0,
                    })
                },
            )
            .optional()
    }

    pub fn update_meeting_type_by_id(
        &mut self,
        id: i64,
        slug: &str,
        title: &str,
        duration_minutes: i64,
        location_label: &str,
        description: &str,
    ) -> Result<MeetingType, String> {
        let existing = self
            .get_meeting_type_by_id(id)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| "Meeting type not found.".to_string())?;
        self.update_meeting_type_by_id_full(
            id,
            slug,
            title,
            duration_minutes,
            location_label,
            description,
            &existing.topic_color,
            existing.show_on_directory,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn update_meeting_type_by_id_full(
        &mut self,
        id: i64,
        slug: &str,
        title: &str,
        duration_minutes: i64,
        location_label: &str,
        description: &str,
        topic_color: &str,
        show_on_directory: bool,
    ) -> Result<MeetingType, String> {
        let clean_slug = validate_meeting_slug(slug)?;
        let clean_title = title.trim();
        if clean_title.is_empty() {
            return Err("Meeting title is required.".to_string());
        }
        let duration = duration_minutes.clamp(10, 240);
        let location = if location_label.trim().is_empty() {
            "Google Meet / Auto-Jitsi"
        } else {
            location_label.trim()
        };
        let desc = description.trim();
        let color = sanitize_topic_color(topic_color);
        let show_dir = if show_on_directory { 1_i64 } else { 0_i64 };

        let existing = self
            .get_meeting_type_by_id(id)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| "Meeting type not found.".to_string())?;

        let conflict: Option<i64> = self
            .conn
            .query_row(
                "SELECT id FROM meeting_types WHERE slug = ?1 AND id != ?2",
                params![clean_slug, id],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| e.to_string())?;
        if conflict.is_some() {
            return Err(format!(
                "Slug '/{clean_slug}' is already used by another meeting type."
            ));
        }

        let tx = self.conn.transaction().map_err(|e| e.to_string())?;
        tx.execute(
            "UPDATE meeting_types
             SET slug = ?1, title = ?2, duration_minutes = ?3, description = ?4, location_label = ?5, topic_color = ?6, show_on_directory = ?7
             WHERE id = ?8",
            params![clean_slug, clean_title, duration, desc, location, color, show_dir, id],
        )
        .map_err(|e| e.to_string())?;

        if existing.slug != clean_slug {
            tx.execute(
                "UPDATE burn_links SET meeting_slug = ?1 WHERE meeting_slug = ?2",
                params![clean_slug, existing.slug],
            )
            .map_err(|e| e.to_string())?;
            tx.execute(
                "UPDATE bookings SET meeting_slug = ?1 WHERE meeting_slug = ?2",
                params![clean_slug, existing.slug],
            )
            .map_err(|e| e.to_string())?;
        }
        tx.commit().map_err(|e| e.to_string())?;

        self.get_meeting_type_by_id(id)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| "Failed to load updated meeting type.".to_string())
    }

    pub fn toggle_meeting_type(&self, id: i64) -> Result<(), String> {
        let current: Option<i64> = self
            .conn
            .query_row(
                "SELECT active FROM meeting_types WHERE id = ?1",
                params![id],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| e.to_string())?;

        let Some(active) = current else {
            return Err("Meeting type not found.".to_string());
        };

        if active != 0 {
            let active_count: i64 = self
                .conn
                .query_row(
                    "SELECT COUNT(*) FROM meeting_types WHERE active = 1",
                    [],
                    |r| r.get(0),
                )
                .map_err(|e| e.to_string())?;
            if active_count <= 1 {
                return Err("Keep at least one active meeting type.".to_string());
            }
        }

        let next = if active != 0 { 0 } else { 1 };
        self.conn
            .execute(
                "UPDATE meeting_types SET active = ?1 WHERE id = ?2",
                params![next, id],
            )
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn delete_meeting_type(&self, id: i64) -> Result<(), String> {
        let active: Option<i64> = self
            .conn
            .query_row(
                "SELECT active FROM meeting_types WHERE id = ?1",
                params![id],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| e.to_string())?;

        let Some(is_active) = active else {
            return Err("Meeting type not found.".to_string());
        };

        if is_active != 0 {
            let active_count: i64 = self
                .conn
                .query_row(
                    "SELECT COUNT(*) FROM meeting_types WHERE active = 1",
                    [],
                    |r| r.get(0),
                )
                .map_err(|e| e.to_string())?;
            if active_count <= 1 {
                return Err("Cannot delete the only active meeting type.".to_string());
            }
        }

        self.conn
            .execute("DELETE FROM meeting_types WHERE id = ?1", params![id])
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn get_meeting_type_by_slug(&self, slug: &str) -> rusqlite::Result<Option<MeetingType>> {
        self.conn
            .query_row(
                "SELECT id, slug, title, duration_minutes, description, location_label, active, topic_color, show_on_directory
                 FROM meeting_types WHERE slug = ?1 AND active = 1",
                params![slug],
                |r| {
                    Ok(MeetingType {
                        id: r.get(0)?,
                        slug: r.get(1)?,
                        title: r.get(2)?,
                        duration_minutes: r.get(3)?,
                        description: r.get(4)?,
                        location_label: r.get(5)?,
                        active: r.get::<_, i64>(6)? != 0,
                        topic_color: sanitize_topic_color(&r.get::<_, String>(7)?),
                        show_on_directory: r.get::<_, i64>(8)? != 0,
                    })
                },
            )
            .optional()
    }

    pub fn list_availability_rules(&self) -> rusqlite::Result<Vec<AvailabilityRule>> {
        let mut stmt = self.conn.prepare(
            "SELECT weekday, enabled, start_time, end_time
             FROM availability_rules ORDER BY weekday ASC",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(AvailabilityRule {
                weekday: r.get(0)?,
                enabled: r.get::<_, i64>(1)? != 0,
                start_time: r.get(2)?,
                end_time: r.get(3)?,
            })
        })?;
        rows.collect()
    }

    pub fn add_busy_block(
        &self,
        source: &str,
        title: &str,
        start_utc: DateTime<Utc>,
        end_utc: DateTime<Utc>,
    ) -> rusqlite::Result<BusyBlock> {
        self.conn.execute(
            "INSERT INTO busy_blocks (source, title, start_utc, end_utc) VALUES (?1, ?2, ?3, ?4)",
            params![source, title, start_utc.to_rfc3339(), end_utc.to_rfc3339()],
        )?;
        let id = self.conn.last_insert_rowid();
        Ok(BusyBlock {
            id,
            source: source.to_string(),
            title: title.to_string(),
            start_utc,
            end_utc,
        })
    }

    pub fn replace_ics_cache(&mut self, blocks: &[(DateTime<Utc>, DateTime<Utc>)]) -> rusqlite::Result<()> {
        let tx = self.conn.transaction()?;
        tx.execute("DELETE FROM busy_blocks WHERE source = 'ics_cache'", [])?;
        for (start, end) in blocks {
            tx.execute(
                "INSERT INTO busy_blocks (source, title, start_utc, end_utc) VALUES ('ics_cache', 'External ICS', ?1, ?2)",
                params![start.to_rfc3339(), end.to_rfc3339()],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn replace_google_cache(
        &mut self,
        blocks: &[(DateTime<Utc>, DateTime<Utc>)],
    ) -> rusqlite::Result<()> {
        let tx = self.conn.transaction()?;
        tx.execute("DELETE FROM busy_blocks WHERE source = 'google_cache'", [])?;
        for (start, end) in blocks {
            tx.execute(
                "INSERT INTO busy_blocks (source, title, start_utc, end_utc) VALUES ('google_cache', 'Google Calendar', ?1, ?2)",
                params![start.to_rfc3339(), end.to_rfc3339()],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn list_busy_blocks_in_range(
        &self,
        start: DateTime<Utc>,
        end: DateTime<Utc>,
    ) -> rusqlite::Result<Vec<BusyBlock>> {
        let mode: String = self
            .conn
            .query_row("SELECT calendar_mode FROM settings WHERE id = 1", [], |r| {
                r.get(0)
            })
            .unwrap_or_else(|_| "simple".to_string());
        let external_source = if mode == "advanced" {
            "google_cache"
        } else {
            "ics_cache"
        };
        let mut stmt = self.conn.prepare(
            "SELECT id, source, title, start_utc, end_utc
             FROM busy_blocks
             WHERE end_utc > ?1 AND start_utc < ?2
               AND (
                 source IN ('focus', ?3)
                 OR source IN (SELECT 'cal:' || id FROM calendar_sources WHERE check_conflicts = 1)
               )
             ORDER BY start_utc ASC",
        )?;
        let rows = stmt.query_map(
            params![start.to_rfc3339(), end.to_rfc3339(), external_source],
            |r| {
                let s: String = r.get(3)?;
                let e: String = r.get(4)?;
                Ok(BusyBlock {
                    id: r.get(0)?,
                    source: r.get(1)?,
                    title: r.get(2)?,
                    start_utc: parse_utc(&s),
                    end_utc: parse_utc(&e),
                })
            },
        )?;
        rows.collect()
    }

    pub fn list_focus_blocks(&self, from_utc: DateTime<Utc>) -> rusqlite::Result<Vec<BusyBlock>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, source, title, start_utc, end_utc
             FROM busy_blocks
             WHERE source = 'focus' AND end_utc >= ?1
             ORDER BY start_utc ASC",
        )?;
        let rows = stmt.query_map(params![from_utc.to_rfc3339()], |r| {
            let s: String = r.get(3)?;
            let e: String = r.get(4)?;
            Ok(BusyBlock {
                id: r.get(0)?,
                source: r.get(1)?,
                title: r.get(2)?,
                start_utc: parse_utc(&s),
                end_utc: parse_utc(&e),
            })
        })?;
        rows.collect()
    }

    pub fn delete_focus_block(&self, id: i64) -> rusqlite::Result<()> {
        self.conn.execute(
            "DELETE FROM busy_blocks WHERE id = ?1 AND source = 'focus'",
            params![id],
        )?;
        Ok(())
    }

    pub fn create_burn_link(
        &self,
        meeting_slug: &str,
        guest_name: &str,
        evening_override: bool,
    ) -> rusqlite::Result<BurnLink> {
        let token = random_hex(12); // 96-bit entropy (24 hex chars)
        let now = Utc::now().to_rfc3339();
        self.conn.execute(
            "INSERT INTO burn_links (token, meeting_slug, guest_name, evening_override, status, created_at)
             VALUES (?1, ?2, ?3, ?4, 'waiting', ?5)",
            params![
                token,
                meeting_slug,
                guest_name.trim(),
                if evening_override { 1 } else { 0 },
                now
            ],
        )?;
        let id = self.conn.last_insert_rowid();
        Ok(BurnLink {
            id,
            token,
            meeting_slug: meeting_slug.to_string(),
            guest_name: guest_name.trim().to_string(),
            evening_override,
            status: "waiting".to_string(),
            booking_id: None,
            created_at: now,
        })
    }

    pub fn get_burn_link_by_token(&self, token: &str) -> rusqlite::Result<Option<BurnLink>> {
        self.conn
            .query_row(
                "SELECT id, token, meeting_slug, guest_name, evening_override, status, booking_id, created_at
                 FROM burn_links WHERE token = ?1",
                params![token],
                |r| {
                    Ok(BurnLink {
                        id: r.get(0)?,
                        token: r.get(1)?,
                        meeting_slug: r.get(2)?,
                        guest_name: r.get(3)?,
                        evening_override: r.get::<_, i64>(4)? != 0,
                        status: r.get(5)?,
                        booking_id: r.get(6)?,
                        created_at: r.get(7)?,
                    })
                },
            )
            .optional()
    }

    pub fn list_burn_links(&self, limit: i64) -> rusqlite::Result<Vec<BurnLink>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, token, meeting_slug, guest_name, evening_override, status, booking_id, created_at
             FROM burn_links ORDER BY id DESC LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![limit], |r| {
            Ok(BurnLink {
                id: r.get(0)?,
                token: r.get(1)?,
                meeting_slug: r.get(2)?,
                guest_name: r.get(3)?,
                evening_override: r.get::<_, i64>(4)? != 0,
                status: r.get(5)?,
                booking_id: r.get(6)?,
                created_at: r.get(7)?,
            })
        })?;
        rows.collect()
    }

    pub fn create_booking_atomic(
        &mut self,
        req: NewBookingRequest,
        buffer_minutes: i64,
        daily_cap: i64,
    ) -> Result<Booking, BookingError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;

        // 1. Validate 1-time burn link if provided
        if let Some(ref token) = req.burn_link_token {
            let link: Option<(String, Option<i64>, String)> = tx
                .query_row(
                    "SELECT status, booking_id, meeting_slug FROM burn_links WHERE token = ?1",
                    params![token],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?;
            match link {
                Some((status, Some(bid), _)) if status == "burned" => {
                    let manage: Option<String> = tx
                        .query_row(
                            "SELECT manage_token FROM bookings WHERE id = ?1",
                            params![bid],
                            |r| r.get(0),
                        )
                        .optional()?;
                    return Err(BookingError::BurnLinkAlreadyUsed(
                        manage.unwrap_or_default(),
                    ));
                }
                Some((status, _, slug)) if status == "waiting" && slug == req.meeting_slug => {}
                _ => return Err(BookingError::BurnLinkInvalid),
            }
        }

        // 2. Check overlapping confirmed bookings (with buffer)
        let pad_start = (req.start_utc - Duration::minutes(buffer_minutes)).to_rfc3339();
        let pad_end = (req.end_utc + Duration::minutes(buffer_minutes)).to_rfc3339();
        let overlap_count: i64 = tx.query_row(
            "SELECT COUNT(*) FROM bookings
             WHERE status = 'confirmed' AND end_utc > ?1 AND start_utc < ?2",
            params![pad_start, pad_end],
            |r| r.get(0),
        )?;
        if overlap_count > 0 {
            return Err(BookingError::SlotUnavailable(
                "This time slot was just booked".to_string(),
            ));
        }

        // 3. Check overlapping busy blocks for active calendar mode
        let (mode, host_tz_name): (String, String) = tx
            .query_row(
                "SELECT calendar_mode, host_timezone FROM settings WHERE id = 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap_or_else(|_| ("simple".to_string(), "Europe/Berlin".to_string()));
        let external_source = if mode == "advanced" {
            "google_cache"
        } else {
            "ics_cache"
        };
        let busy_count: i64 = tx.query_row(
            "SELECT COUNT(*) FROM busy_blocks
             WHERE end_utc > ?1 AND start_utc < ?2
               AND (
                 source IN ('focus', ?3)
                 OR source IN (SELECT 'cal:' || id FROM calendar_sources WHERE check_conflicts = 1)
               )",
            params![req.start_utc.to_rfc3339(), req.end_utc.to_rfc3339(), external_source],
            |r| r.get(0),
        )?;
        if busy_count > 0 {
            return Err(BookingError::SlotUnavailable(
                "Host is busy during this interval".to_string(),
            ));
        }

        // 4. Enforce daily cap in host local timezone day window
        let (day_start_utc, day_end_utc) = host_day_utc_bounds(req.start_utc, &host_tz_name);
        let day_count: i64 = tx.query_row(
            "SELECT COUNT(*) FROM bookings
             WHERE status = 'confirmed' AND start_utc >= ?1 AND start_utc < ?2",
            params![day_start_utc, day_end_utc],
            |r| r.get(0),
        )?;
        if day_count >= daily_cap {
            return Err(BookingError::DailyCapReached);
        }

        let reference = format!(
            "RC-{}-{}",
            req.start_utc.format("%Y-%m%d"),
            random_hex(4).to_uppercase()
        );
        let manage_token = random_hex(16);
        let now = Utc::now().to_rfc3339();

        tx.execute(
            "INSERT INTO bookings (
                reference, manage_token, meeting_slug, guest_name, guest_email,
                guest_timezone, topic, start_utc, end_utc, video_url,
                sync_adapter, google_event_id, status, burn_link_token, created_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, 'confirmed', ?13, ?14)",
            params![
                reference,
                manage_token,
                req.meeting_slug,
                req.guest_name.trim(),
                req.guest_email.trim(),
                req.guest_timezone.trim(),
                req.topic.trim(),
                req.start_utc.to_rfc3339(),
                req.end_utc.to_rfc3339(),
                req.video_url,
                req.sync_adapter,
                req.google_event_id,
                req.burn_link_token,
                now
            ],
        )?;
        let booking_id = tx.last_insert_rowid();

        if let Some(ref token) = req.burn_link_token {
            tx.execute(
                "UPDATE burn_links SET status = 'burned', booking_id = ?1 WHERE token = ?2",
                params![booking_id, token],
            )?;
        }

        tx.commit()?;

        Ok(Booking {
            id: booking_id,
            reference,
            manage_token,
            meeting_slug: req.meeting_slug,
            guest_name: req.guest_name.trim().to_string(),
            guest_email: req.guest_email.trim().to_string(),
            guest_timezone: req.guest_timezone.trim().to_string(),
            topic: req.topic.trim().to_string(),
            start_utc: req.start_utc,
            end_utc: req.end_utc,
            video_url: req.video_url,
            sync_adapter: req.sync_adapter,
            google_event_id: req.google_event_id,
            status: "confirmed".to_string(),
            burn_link_token: req.burn_link_token,
            created_at: now,
        })
    }

    pub fn reschedule_booking_atomic(
        &mut self,
        booking_id: i64,
        new_start: DateTime<Utc>,
        new_end: DateTime<Utc>,
        buffer_minutes: i64,
    ) -> Result<Booking, BookingError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;

        let exists: Option<i64> = tx
            .query_row(
                "SELECT id FROM bookings WHERE id = ?1 AND status = 'confirmed'",
                params![booking_id],
                |r| r.get(0),
            )
            .optional()?;
        if exists.is_none() {
            return Err(BookingError::NotFound);
        }

        let pad_start = (new_start - Duration::minutes(buffer_minutes)).to_rfc3339();
        let pad_end = (new_end + Duration::minutes(buffer_minutes)).to_rfc3339();
        let overlap_count: i64 = tx.query_row(
            "SELECT COUNT(*) FROM bookings
             WHERE status = 'confirmed' AND id != ?1 AND end_utc > ?2 AND start_utc < ?3",
            params![booking_id, pad_start, pad_end],
            |r| r.get(0),
        )?;
        if overlap_count > 0 {
            return Err(BookingError::SlotUnavailable(
                "Target time slot overlaps another booking".to_string(),
            ));
        }

        let (mode, host_tz_name, daily_cap): (String, String, i64) = tx
            .query_row(
                "SELECT calendar_mode, host_timezone, daily_cap FROM settings WHERE id = 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap_or_else(|_| ("simple".to_string(), "Europe/Berlin".to_string(), 4));
        let external_source = if mode == "advanced" {
            "google_cache"
        } else {
            "ics_cache"
        };
        let busy_count: i64 = tx.query_row(
            "SELECT COUNT(*) FROM busy_blocks
             WHERE end_utc > ?1 AND start_utc < ?2
               AND (
                 source IN ('focus', ?3)
                 OR source IN (SELECT 'cal:' || id FROM calendar_sources WHERE check_conflicts = 1)
               )",
            params![new_start.to_rfc3339(), new_end.to_rfc3339(), external_source],
            |r| r.get(0),
        )?;
        if busy_count > 0 {
            return Err(BookingError::SlotUnavailable(
                "Host is busy during this interval".to_string(),
            ));
        }

        let (day_start_utc, day_end_utc) = host_day_utc_bounds(new_start, &host_tz_name);
        let day_count: i64 = tx.query_row(
            "SELECT COUNT(*) FROM bookings
             WHERE status = 'confirmed' AND id != ?1 AND start_utc >= ?2 AND start_utc < ?3",
            params![booking_id, day_start_utc, day_end_utc],
            |r| r.get(0),
        )?;
        if day_count >= daily_cap {
            return Err(BookingError::DailyCapReached);
        }

        tx.execute(
            "UPDATE bookings SET start_utc = ?1, end_utc = ?2 WHERE id = ?3",
            params![new_start.to_rfc3339(), new_end.to_rfc3339(), booking_id],
        )?;
        tx.commit()?;

        self.get_booking_by_id(booking_id)?
            .ok_or(BookingError::NotFound)
    }

    /// Cancels a booking only if it is still `confirmed`. Returns the booking when the status
    /// actually changed, `None` otherwise (unknown token or already cancelled), so callers can
    /// avoid re-sending cancellation notifications on repeated requests.
    pub fn cancel_confirmed_booking_by_manage_token(&self, token: &str) -> rusqlite::Result<Option<Booking>> {
        let changed = self.conn.execute(
            "UPDATE bookings SET status = 'cancelled' WHERE manage_token = ?1 AND status = 'confirmed'",
            params![token],
        )?;
        if changed == 0 {
            return Ok(None);
        }
        self.get_booking_by_manage_token(token)
    }

    pub fn cancel_booking_by_manage_token(&self, token: &str) -> rusqlite::Result<Option<Booking>> {
        let booking = self.get_booking_by_manage_token(token)?;
        if let Some(ref b) = booking {
            self.conn.execute(
                "UPDATE bookings SET status = 'cancelled' WHERE id = ?1",
                params![b.id],
            )?;
        }
        self.get_booking_by_manage_token(token)
    }

    pub fn cancel_booking_by_id(&self, id: i64) -> rusqlite::Result<Option<Booking>> {
        self.conn.execute(
            "UPDATE bookings SET status = 'cancelled' WHERE id = ?1",
            params![id],
        )?;
        self.get_booking_by_id(id)
    }

    pub fn update_booking_google_sync(
        &self,
        id: i64,
        google_event_id: &str,
        video_url: Option<&str>,
    ) -> rusqlite::Result<()> {
        if let Some(url) = video_url {
            self.conn.execute(
                "UPDATE bookings
                 SET google_event_id = ?1, video_url = ?2, sync_adapter = 'google_oauth'
                 WHERE id = ?3",
                params![google_event_id, url, id],
            )?;
        } else {
            self.conn.execute(
                "UPDATE bookings
                 SET google_event_id = ?1, sync_adapter = 'google_oauth'
                 WHERE id = ?2",
                params![google_event_id, id],
            )?;
        }
        Ok(())
    }

    pub fn get_booking_by_manage_token(&self, token: &str) -> rusqlite::Result<Option<Booking>> {
        self.conn
            .query_row(
                "SELECT id, reference, manage_token, meeting_slug, guest_name, guest_email,
                        guest_timezone, topic, start_utc, end_utc, video_url, sync_adapter,
                        google_event_id, status, burn_link_token, created_at
                 FROM bookings WHERE manage_token = ?1",
                params![token],
                map_booking_row,
            )
            .optional()
    }

    pub fn get_booking_by_id(&self, id: i64) -> rusqlite::Result<Option<Booking>> {
        self.conn
            .query_row(
                "SELECT id, reference, manage_token, meeting_slug, guest_name, guest_email,
                        guest_timezone, topic, start_utc, end_utc, video_url, sync_adapter,
                        google_event_id, status, burn_link_token, created_at
                 FROM bookings WHERE id = ?1",
                params![id],
                map_booking_row,
            )
            .optional()
    }

    pub fn get_booking_by_ref_or_id(&self, key: &str) -> rusqlite::Result<Option<Booking>> {
        if let Ok(id) = key.parse::<i64>() {
            return self.get_booking_by_id(id);
        }
        self.conn
            .query_row(
                "SELECT id, reference, manage_token, meeting_slug, guest_name, guest_email,
                        guest_timezone, topic, start_utc, end_utc, video_url, sync_adapter,
                        google_event_id, status, burn_link_token, created_at
                 FROM bookings WHERE reference = ?1",
                params![key],
                map_booking_row,
            )
            .optional()
    }

    pub fn list_bookings(
        &self,
        include_cancelled: bool,
        limit: i64,
    ) -> rusqlite::Result<Vec<Booking>> {
        let sql = if include_cancelled {
            "SELECT id, reference, manage_token, meeting_slug, guest_name, guest_email,
                    guest_timezone, topic, start_utc, end_utc, video_url, sync_adapter,
                    google_event_id, status, burn_link_token, created_at
             FROM bookings ORDER BY start_utc ASC LIMIT ?1"
        } else {
            "SELECT id, reference, manage_token, meeting_slug, guest_name, guest_email,
                    guest_timezone, topic, start_utc, end_utc, video_url, sync_adapter,
                    google_event_id, status, burn_link_token, created_at
             FROM bookings WHERE status = 'confirmed' ORDER BY start_utc ASC LIMIT ?1"
        };
        let mut stmt = self.conn.prepare(sql)?;
        let rows = stmt.query_map(params![limit], map_booking_row)?;
        rows.collect()
    }

    pub fn list_confirmed_bookings_in_range(
        &self,
        start: DateTime<Utc>,
        end: DateTime<Utc>,
    ) -> rusqlite::Result<Vec<Booking>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, reference, manage_token, meeting_slug, guest_name, guest_email,
                    guest_timezone, topic, start_utc, end_utc, video_url, sync_adapter,
                    google_event_id, status, burn_link_token, created_at
             FROM bookings
             WHERE status = 'confirmed' AND end_utc > ?1 AND start_utc < ?2
             ORDER BY start_utc ASC",
        )?;
        let rows = stmt.query_map(
            params![start.to_rfc3339(), end.to_rfc3339()],
            map_booking_row,
        )?;
        rows.collect()
    }

    pub fn list_unsynced_upcoming_bookings(&self) -> rusqlite::Result<Vec<Booking>> {
        let now = Utc::now().to_rfc3339();
        let mut stmt = self.conn.prepare(
            "SELECT id, reference, manage_token, meeting_slug, guest_name, guest_email,
                    guest_timezone, topic, start_utc, end_utc, video_url, sync_adapter,
                    google_event_id, status, burn_link_token, created_at
             FROM bookings
             WHERE status = 'confirmed' AND google_event_id IS NULL AND end_utc > ?1
             ORDER BY start_utc ASC",
        )?;
        let rows = stmt.query_map(params![now], map_booking_row)?;
        rows.collect()
    }

    pub fn create_mcp_token(&self, name: &str, scopes: &str) -> rusqlite::Result<CreatedMcpToken> {
        let secret_part = random_hex(20);
        let raw_token = format!("rc_live_{secret_part}");
        let prefix = format!(
            "rc_live_{}...{}",
            &secret_part[..4],
            &secret_part[secret_part.len() - 4..]
        );
        let hash = sha256_hex(&raw_token);
        let now = Utc::now().to_rfc3339();
        self.conn.execute(
            "INSERT INTO mcp_tokens (name, token_prefix, token_hash, scopes, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![name.trim(), prefix, hash, scopes.trim(), now],
        )?;
        let id = self.conn.last_insert_rowid();
        Ok(CreatedMcpToken {
            id,
            name: name.trim().to_string(),
            token_prefix: prefix,
            raw_token,
            scopes: scopes.trim().to_string(),
        })
    }

    pub fn verify_mcp_token(&self, raw_token: &str) -> rusqlite::Result<Option<McpToken>> {
        let hash = sha256_hex(raw_token.trim());
        let token = self
            .conn
            .query_row(
                "SELECT id, name, token_prefix, scopes, last_used_at, created_at
                 FROM mcp_tokens WHERE token_hash = ?1",
                params![hash],
                |r| {
                    Ok(McpToken {
                        id: r.get(0)?,
                        name: r.get(1)?,
                        token_prefix: r.get(2)?,
                        scopes: r.get(3)?,
                        last_used_at: r.get(4)?,
                        created_at: r.get(5)?,
                    })
                },
            )
            .optional()?;
        if let Some(ref t) = token {
            let should_touch = match t.last_used_at.as_deref() {
                None => true,
                Some(ts) => DateTime::parse_from_rfc3339(ts)
                    .map(|dt| (Utc::now() - dt.with_timezone(&Utc)) >= Duration::seconds(60))
                    .unwrap_or(true),
            };
            if should_touch {
                let _ = self.conn.execute(
                    "UPDATE mcp_tokens SET last_used_at = ?1 WHERE id = ?2",
                    params![Utc::now().to_rfc3339(), t.id],
                );
            }
        }
        Ok(token)
    }

    pub fn list_mcp_tokens(&self) -> rusqlite::Result<Vec<McpToken>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, name, token_prefix, scopes, last_used_at, created_at
             FROM mcp_tokens ORDER BY id DESC",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(McpToken {
                id: r.get(0)?,
                name: r.get(1)?,
                token_prefix: r.get(2)?,
                scopes: r.get(3)?,
                last_used_at: r.get(4)?,
                created_at: r.get(5)?,
            })
        })?;
        rows.collect()
    }

    pub fn revoke_mcp_token(&self, id: i64) -> rusqlite::Result<()> {
        self.conn
            .execute("DELETE FROM mcp_tokens WHERE id = ?1", params![id])?;
        Ok(())
    }

    pub fn record_outbound_audit(
        &self,
        host: &str,
        purpose: &str,
        allowed: bool,
        status_code: u16,
    ) -> rusqlite::Result<()> {
        let safe_host = sanitize_audit_host(host);
        self.conn.execute(
            "INSERT INTO outbound_audit (host, purpose, allowed, status_code, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                safe_host,
                purpose,
                if allowed { 1 } else { 0 },
                i64::from(status_code),
                Utc::now().to_rfc3339()
            ],
        )?;
        let id = self.conn.last_insert_rowid();
        if id % 100 == 0 {
            let _ = self.conn.execute(
                "DELETE FROM outbound_audit WHERE id < ?1",
                params![id.saturating_sub(5000)],
            );
        }
        Ok(())
    }

    pub fn record_security_audit(
        &self,
        event_type: &str,
        actor_ip: &str,
        detail: &str,
    ) -> rusqlite::Result<()> {
        let clean_detail = sanitize_guest_text(detail, 240, true);
        let clean_ip = sanitize_guest_text(actor_ip, 64, true);
        self.conn.execute(
            "INSERT INTO security_audit (event_type, actor_ip, detail, created_at)
             VALUES (?1, ?2, ?3, ?4)",
            params![event_type, clean_ip, clean_detail, Utc::now().to_rfc3339()],
        )?;
        let id = self.conn.last_insert_rowid();
        if id % 100 == 0 {
            let _ = self.conn.execute(
                "DELETE FROM security_audit WHERE id < ?1",
                params![id.saturating_sub(5000)],
            );
        }
        Ok(())
    }

    pub fn count_security_audit_events(&self, event_type: &str) -> rusqlite::Result<i64> {
        self.conn.query_row(
            "SELECT COUNT(*) FROM security_audit WHERE event_type = ?1",
            params![event_type],
            |r| r.get(0),
        )
    }

    pub fn count_denied_outbound(&self) -> rusqlite::Result<i64> {
        self.conn.query_row(
            "SELECT COUNT(*) FROM outbound_audit WHERE allowed = 0",
            [],
            |r| r.get(0),
        )
    }
}

fn map_booking_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Booking> {
    let start_s: String = r.get(8)?;
    let end_s: String = r.get(9)?;
    Ok(Booking {
        id: r.get(0)?,
        reference: r.get(1)?,
        manage_token: r.get(2)?,
        meeting_slug: r.get(3)?,
        guest_name: r.get(4)?,
        guest_email: r.get(5)?,
        guest_timezone: r.get(6)?,
        topic: r.get(7)?,
        start_utc: parse_utc(&start_s),
        end_utc: parse_utc(&end_s),
        video_url: r.get(10)?,
        sync_adapter: r.get(11)?,
        google_event_id: r.get(12)?,
        status: r.get(13)?,
        burn_link_token: r.get(14)?,
        created_at: r.get(15)?,
    })
}

fn parse_utc(s: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(s)
        .map(|dt| dt.with_timezone(&Utc))
        .unwrap_or_else(|_| Utc::now())
}

fn map_calendar_source_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<CalendarSource> {
    Ok(CalendarSource {
        id: r.get(0)?,
        kind: r.get(1)?,
        label: r.get(2)?,
        account_email: r.get(3)?,
        google_calendar_id: r.get(4)?,
        google_refresh_token: r.get(5)?,
        ics_url: r.get(6)?,
        check_conflicts: r.get::<_, i64>(7)? != 0,
        is_write_target: r.get::<_, i64>(8)? != 0,
        cached_count: r.get(9)?,
        last_error: r.get(10)?,
        created_at: r.get(11)?,
        oauth_scopes: r.get(12).unwrap_or_default(),
    })
}

pub fn derive_ics_label(url: &str) -> String {
    if let Ok(parsed) = reqwest::Url::parse(url.trim()) {
        if let Some(host) = parsed.host_str() {
            let h = host.to_lowercase();
            if h.contains("icloud.com") {
                return "Apple iCloud".to_string();
            }
            if h.contains("outlook.") || h.contains("office365.") || h.contains("live.com") {
                return "Outlook / 365".to_string();
            }
            if h.contains("proton.") {
                return "Proton Calendar".to_string();
            }
            if h.contains("google.com") {
                return "Google iCal Feed".to_string();
            }
            return host.to_string();
        }
    }
    "iCal Feed".to_string()
}

pub fn sanitize_hex_color(raw: &str) -> String {
    sanitize_hex_color_or(raw, "#903F00")
}

pub fn sanitize_topic_color(raw: &str) -> String {
    sanitize_hex_color_or(raw, "#F97316")
}

pub fn sanitize_hex_color_or(raw: &str, fallback: &str) -> String {
    let trimmed = raw.trim().trim_start_matches('#');
    if trimmed.len() == 6 && trimmed.chars().all(|c| c.is_ascii_hexdigit()) {
        format!("#{}", trimmed.to_ascii_uppercase())
    } else {
        fallback.to_string()
    }
}

pub const MAX_WALLPAPER_DATA_URI_LEN: usize = 7_200_000;

pub fn validate_logo_data_uri(raw: &str) -> Result<String, String> {
    validate_image_data_uri(raw, MAX_WALLPAPER_DATA_URI_LEN, "Logo file", "5 MB")
}

pub fn logo_asset_url(logo_data_uri: &str) -> Option<String> {
    let trimmed = logo_data_uri.trim();
    if trimmed.is_empty() || decode_image_data_uri(trimmed).is_none() {
        return None;
    }
    let hash = sha256_hex(trimmed);
    Some(format!("/static/logo/{}", &hash[..16]))
}

pub fn validate_avatar_data_uri(raw: &str) -> Result<String, String> {
    validate_image_data_uri(raw, MAX_WALLPAPER_DATA_URI_LEN, "Host photo", "5 MB")
}

pub fn validate_wallpaper_data_uri(raw: &str) -> Result<String, String> {
    validate_image_data_uri(raw, MAX_WALLPAPER_DATA_URI_LEN, "Background image", "5 MB")
}

pub fn avatar_url_from_hash(hash: &str) -> Option<String> {
    let trimmed = hash.trim();
    if trimmed.len() == 16 && trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        Some(format!("/static/avatar/{trimmed}"))
    } else {
        None
    }
}

pub fn wallpaper_url_from_hash(hash: &str) -> Option<String> {
    let trimmed = hash.trim();
    if trimmed.len() == 16 && trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        Some(format!("/static/wallpaper/{trimmed}"))
    } else {
        None
    }
}

pub fn wallpaper_asset_url(bg_image_data_uri: &str) -> Option<String> {
    let trimmed = bg_image_data_uri.trim();
    if trimmed.is_empty() || validate_wallpaper_data_uri(trimmed).is_err() {
        return None;
    }
    let hash = sha256_hex(trimmed);
    Some(format!("/static/wallpaper/{}", &hash[..16]))
}

pub fn decode_image_data_uri(raw: &str) -> Option<(&'static str, Vec<u8>)> {
    let trimmed = raw.trim();
    const MIME_PREFIXES: &[(&str, &str)] = &[
        ("data:image/svg+xml;base64,", "image/svg+xml"),
        ("data:image/png;base64,", "image/png"),
        ("data:image/webp;base64,", "image/webp"),
        ("data:image/jpeg;base64,", "image/jpeg"),
    ];
    let (prefix, mime) = MIME_PREFIXES
        .iter()
        .find(|(p, _)| trimmed.starts_with(*p))?;
    let payload = &trimmed[prefix.len()..];
    let bytes = decode_base64(payload)?;
    Some((*mime, bytes))
}

fn decode_base64(input: &str) -> Option<Vec<u8>> {
    let bytes = input.as_bytes();
    if bytes.is_empty() || bytes.len() % 4 != 0 {
        return None;
    }
    let val = |b: u8| -> Option<u8> {
        match b {
            b'A'..=b'Z' => Some(b - b'A'),
            b'a'..=b'z' => Some(b - b'a' + 26),
            b'0'..=b'9' => Some(b - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    };
    let mut out = Vec::with_capacity((bytes.len() / 4) * 3);
    for chunk in bytes.chunks_exact(4) {
        let a = val(chunk[0])?;
        let b = val(chunk[1])?;
        out.push((a << 2) | (b >> 4));
        if chunk[2] != b'=' {
            let c = val(chunk[2])?;
            out.push((b << 4) | (c >> 2));
            if chunk[3] != b'=' {
                let d = val(chunk[3])?;
                out.push((c << 6) | d);
            }
        } else if chunk[3] != b'=' {
            return None;
        }
    }
    Some(out)
}

fn validate_image_data_uri(
    raw: &str,
    max_len: usize,
    label: &str,
    max_human: &str,
) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(String::new());
    }
    if trimmed.len() > max_len {
        return Err(format!("{label} is too large (max {max_human})."));
    }
    const ALLOWED_PREFIXES: &[&str] = &[
        "data:image/svg+xml;base64,",
        "data:image/png;base64,",
        "data:image/webp;base64,",
        "data:image/jpeg;base64,",
    ];
    let Some(prefix) = ALLOWED_PREFIXES.iter().find(|p| trimmed.starts_with(*p)) else {
        return Err(format!("{label} must be an SVG, PNG, WebP, or JPEG image."));
    };
    let payload = &trimmed[prefix.len()..];
    if payload.is_empty()
        || !payload
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'+' || b == b'/' || b == b'=')
    {
        return Err("Invalid base64 image payload.".to_string());
    }
    Ok(trimmed.to_string())
}

pub fn compute_monogram(brand_name: &str, host_name: &str) -> String {
    let clean = brand_name.trim();
    if clean.is_empty() || clean.eq_ignore_ascii_case("rustcal") {
        return "RC".to_string();
    }
    let words: Vec<&str> = clean.split_whitespace().filter(|w| !w.is_empty()).collect();
    if words.len() >= 2 {
        let mut out = String::new();
        for w in words.iter().take(2) {
            if let Some(ch) = w.chars().find(|c| c.is_alphanumeric()) {
                out.extend(ch.to_uppercase());
            }
        }
        if !out.is_empty() {
            return out;
        }
    }
    let single: String = clean
        .chars()
        .filter(|c| c.is_alphanumeric())
        .take(2)
        .flat_map(|c| c.to_uppercase())
        .collect();
    if !single.is_empty() {
        return single;
    }
    host_name
        .chars()
        .find(|c| c.is_alphanumeric())
        .map(|c| c.to_uppercase().to_string())
        .unwrap_or_else(|| "RC".to_string())
}

pub fn validate_meeting_slug(raw: &str) -> Result<String, String> {
    let cleaned = raw.trim().trim_start_matches('/').to_ascii_lowercase();
    if cleaned.is_empty() || cleaned.len() > 48 {
        return Err("Slug must be between 1 and 48 characters.".to_string());
    }
    if cleaned.starts_with('-')
        || cleaned.ends_with('-')
        || !cleaned
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
    {
        return Err("Slug may only contain lowercase letters, numbers, and hyphens.".to_string());
    }
    const RESERVED: &[&str] = &[
        "admin", "setup", "mcp", "static", "healthz", "b", "login", "logout",
    ];
    if RESERVED.contains(&cleaned.as_str()) {
        return Err(format!("Slug '/{cleaned}' is reserved by RustCal."));
    }
    Ok(cleaned)
}

pub fn random_hex(num_bytes: usize) -> String {
    let mut bytes = vec![0u8; num_bytes];
    rand::thread_rng().fill(bytes.as_mut_slice());
    hex::encode(bytes)
}

pub fn sha256_hex(input: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(input.as_bytes());
    hex::encode(hasher.finalize())
}

/// Minimum admin password length enforced by `/setup` (and warned about for env bootstrap).
pub const MIN_ADMIN_PASSWORD_LEN: usize = 12;
/// Sliding inactivity timeout for admin sessions (absolute max lifetime remains 14 days).
pub const ADMIN_SESSION_IDLE_HOURS: i64 = 24;

pub fn hash_password(password: &str) -> String {
    let salt = SaltString::generate(&mut OsRng);
    Argon2::default()
        .hash_password(password.as_bytes(), &salt)
        .expect("Argon2id password hashing failed")
        .to_string()
}

pub fn needs_password_rehash(stored: &str) -> bool {
    !stored.starts_with("$argon2id$")
}

pub fn verify_password(password: &str, stored: &str) -> bool {
    if stored.starts_with("$argon2") {
        let Ok(parsed) = PasswordHash::new(stored) else {
            return false;
        };
        return Argon2::default()
            .verify_password(password.as_bytes(), &parsed)
            .is_ok();
    }
    // Legacy backwards compatibility for pre-Argon2id installations (`sha256$<salt>$<digest>`)
    let parts: Vec<&str> = stored.split('$').collect();
    if parts.len() != 3 || parts[0] != "sha256" {
        return false;
    }
    let salt = parts[1];
    let expected = parts[2];
    let mut digest = sha256_hex(&format!("{salt}:{password}"));
    for _ in 0..10_000 {
        digest = sha256_hex(&format!("{salt}:{digest}"));
    }
    constant_time_eq(digest.as_bytes(), expected.as_bytes())
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    crate::security::constant_time_eq(a, b)
}

pub fn validate_public_base_url(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim().trim_end_matches('/');
    let parsed = reqwest::Url::parse(trimmed)
        .map_err(|_| "Public URL must be a valid https:// URL.".to_string())?;
    if !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
    {
        return Err("Public URL must not contain credentials, query strings, or fragments.".to_string());
    }
    let host = parsed
        .host_str()
        .ok_or_else(|| "Public URL is missing a hostname.".to_string())?;
    let is_local = matches!(
        host.to_ascii_lowercase().as_str(),
        "localhost" | "127.0.0.1" | "::1" | "[::1]"
    );
    match parsed.scheme() {
        "https" => {}
        "http" if is_local => {}
        _ => {
            return Err(
                "Public URL must use https:// (http:// is only allowed for localhost/127.0.0.1)."
                    .to_string(),
            );
        }
    }
    Ok(parsed.as_str().trim_end_matches('/').to_string())
}

pub fn validate_https_meeting_url(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > 512
        || trimmed.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return Err("Meeting URL must be a valid https:// URL without spaces.".to_string());
    }
    let parsed = reqwest::Url::parse(trimmed)
        .map_err(|_| "Meeting URL must be a valid https:// URL.".to_string())?;
    if parsed.scheme() != "https" || parsed.host_str().is_none() {
        return Err("Meeting URL must start with https://.".to_string());
    }
    Ok(trimmed.to_string())
}

pub fn validate_guest_email(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > 254
        || trimmed
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || matches!(c, ';' | ',' | '<' | '>'))
    {
        return Err("Please enter a valid email address.".to_string());
    }
    let Some((local, domain)) = trimmed.split_once('@') else {
        return Err("Please enter a valid email address.".to_string());
    };
    if local.is_empty()
        || domain.is_empty()
        || !domain.contains('.')
        || domain.starts_with('.')
        || domain.ends_with('.')
    {
        return Err("Please enter a valid email address.".to_string());
    }
    trimmed
        .parse::<lettre::Address>()
        .map_err(|_| "Please enter a valid email address.".to_string())?;
    Ok(trimmed.to_string())
}

pub fn sanitize_guest_text(raw: &str, max_chars: usize, single_line: bool) -> String {
    let normalized = raw.replace("\r\n", "\n").replace('\r', "\n");
    let cleaned: String = normalized
        .chars()
        .filter_map(|c| {
            if c == '\0' {
                return None;
            }
            if c == '\n' {
                return if single_line { Some(' ') } else { Some('\n') };
            }
            if c.is_control() {
                return None;
            }
            Some(c)
        })
        .collect();
    cleaned.trim().chars().take(max_chars).collect()
}

fn sanitize_audit_host(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.contains("://") {
        if let Ok(parsed) = reqwest::Url::parse(trimmed) {
            if let Some(h) = parsed.host_str() {
                return h.to_ascii_lowercase();
            }
        }
        return "invalid-url".to_string();
    }
    sanitize_guest_text(trimmed, 128, true).to_ascii_lowercase()
}

fn host_day_utc_bounds(instant_utc: DateTime<Utc>, host_tz_name: &str) -> (String, String) {
    let tz = crate::slots::parse_tz(host_tz_name);
    let local_date = instant_utc.with_timezone(&tz).date_naive();
    let start_naive = local_date.and_hms_opt(0, 0, 0).expect("valid midnight");
    let next_naive = (local_date + Duration::days(1))
        .and_hms_opt(0, 0, 0)
        .expect("valid next midnight");
    let start_utc = tz
        .from_local_datetime(&start_naive)
        .earliest()
        .map(|dt| dt.with_timezone(&Utc))
        .unwrap_or_else(|| Utc.from_utc_datetime(&start_naive));
    let end_utc = tz
        .from_local_datetime(&next_naive)
        .earliest()
        .map(|dt| dt.with_timezone(&Utc))
        .unwrap_or_else(|| Utc.from_utc_datetime(&next_naive));
    (start_utc.to_rfc3339(), end_utc.to_rfc3339())
}

#[cfg(unix)]
fn restrict_db_file_permissions(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let perms = std::fs::Permissions::from_mode(0o600);
    let _ = std::fs::set_permissions(path, perms.clone());
    if let Some(s) = path.to_str() {
        for suffix in ["-wal", "-shm"] {
            let sidecar = format!("{s}{suffix}");
            if Path::new(&sidecar).exists() {
                let _ = std::fs::set_permissions(sidecar, perms.clone());
            }
        }
    }
}

#[cfg(not(unix))]
fn restrict_db_file_permissions(_path: &Path) {}

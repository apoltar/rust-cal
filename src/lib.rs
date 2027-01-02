#![forbid(unsafe_code)]

pub mod db;
pub mod favicon;
pub mod ics;
pub mod mcp;
pub mod outbound;
pub mod providers;
pub mod security;
pub mod slots;
pub mod web;

use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use db::Database;
use outbound::OutboundClient;
use security::SecurityGuard;

#[derive(Clone)]
pub struct AppState {
    pub db: Arc<Mutex<Database>>,
    pub outbound: OutboundClient,
    pub security: Arc<SecurityGuard>,
    pub version: &'static str,
    pub last_external_sync: Arc<Mutex<Option<Instant>>>,
    pub external_sync_in_flight: Arc<AtomicBool>,
    pub external_sync_lock: Arc<tokio::sync::Mutex<()>>,
    pub wallpaper_cache: Arc<Mutex<Option<(String, &'static str, Arc<[u8]>)>>>,
    pub avatar_cache: Arc<Mutex<Option<(String, &'static str, Arc<[u8]>)>>>,
}

impl AppState {
    /// Builds state with an explicit reverse-proxy trust mode (see `RUSTCAL_TRUSTED_PROXY`).
    pub fn with_trusted_proxy(db: Database, mode: security::TrustedProxy) -> Self {
        Self {
            security: Arc::new(SecurityGuard::with_trusted_proxy(mode)),
            ..Self::new(db)
        }
    }

    pub fn new(db: Database) -> Self {
        Self {
            db: Arc::new(Mutex::new(db)),
            outbound: OutboundClient::new(),
            security: Arc::new(SecurityGuard::new()),
            version: env!("CARGO_PKG_VERSION"),
            last_external_sync: Arc::new(Mutex::new(None)),
            external_sync_in_flight: Arc::new(AtomicBool::new(false)),
            external_sync_lock: Arc::new(tokio::sync::Mutex::new(())),
            wallpaper_cache: Arc::new(Mutex::new(None)),
            avatar_cache: Arc::new(Mutex::new(None)),
        }
    }
}

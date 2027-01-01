#![forbid(unsafe_code)]

pub mod db;
pub mod ics;
pub mod mcp;
pub mod outbound;
pub mod providers;
pub mod slots;
pub mod web;

use std::sync::{Arc, Mutex};
use std::time::Instant;

use db::Database;
use outbound::OutboundClient;

#[derive(Clone)]
pub struct AppState {
    pub db: Arc<Mutex<Database>>,
    pub outbound: OutboundClient,
    pub version: &'static str,
    pub last_external_sync: Arc<Mutex<Option<Instant>>>,
}

impl AppState {
    pub fn new(db: Database) -> Self {
        Self {
            db: Arc::new(Mutex::new(db)),
            outbound: OutboundClient::new(),
            version: env!("CARGO_PKG_VERSION"),
            last_external_sync: Arc::new(Mutex::new(None)),
        }
    }
}

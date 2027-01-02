#![forbid(unsafe_code)]

use std::net::SocketAddr;
use std::path::PathBuf;

use clap::{Parser, Subcommand};
use rustcal::db::{Database, MIN_ADMIN_PASSWORD_LEN};
use rustcal::security::TrustedProxy;
use rustcal::{mcp, web, AppState};

#[derive(Parser, Debug)]
#[command(
    name = "rustcal",
    version,
    about = "Single-binary, AI-auditable self-hosted Calendly in Rust + SQLite"
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Commands>,

    /// Bind address when running without a subcommand (defaults to `serve`)
    #[arg(long, env = "RUSTCAL_BIND", default_value = "127.0.0.1:3000")]
    bind: String,

    /// Path to the SQLite database file
    #[arg(long, env = "RUSTCAL_DB", default_value = "./rustcal.db")]
    db: PathBuf,

    /// Public base URL used for generated links and OAuth callbacks
    #[arg(long, env = "RUSTCAL_PUBLIC_URL", default_value = "http://127.0.0.1:3000")]
    public_url: String,

    /// Optional admin password for non-interactive headless bootstrap
    #[arg(long, env = "RUSTCAL_ADMIN_PASSWORD", hide_env_values = true)]
    admin_password: Option<String>,

    /// Optional owner display name for headless bootstrap
    #[arg(long, env = "RUSTCAL_HOST_NAME")]
    host_name: Option<String>,

    /// Optional owner notification email for headless bootstrap
    #[arg(long, env = "RUSTCAL_HOST_EMAIL")]
    host_email: Option<String>,

    /// Optional Cloudflare Turnstile site key for guest booking bot protection
    #[arg(long, env = "RUSTCAL_TURNSTILE_SITE_KEY")]
    turnstile_site_key: Option<String>,

    /// Optional Cloudflare Turnstile secret key for server-side siteverify
    #[arg(long, env = "RUSTCAL_TURNSTILE_SECRET", hide_env_values = true)]
    turnstile_secret_key: Option<String>,

    /// Optional comma-separated allowed hostnames for Cloudflare Turnstile siteverify
    #[arg(long, env = "RUSTCAL_TURNSTILE_HOSTNAMES")]
    turnstile_hostnames: Option<String>,

    /// Reverse proxy trust for client IPs: none | cloudflare | xff | xff:<hops>
    #[arg(long, env = "RUSTCAL_TRUSTED_PROXY", default_value = "none")]
    trusted_proxy: String,
}

#[derive(Subcommand, Debug)]
enum Commands {
    /// Start the RustCal HTTP server (SSR UI + Remote HTTP /mcp)
    Serve {
        #[arg(long, env = "RUSTCAL_BIND", default_value = "127.0.0.1:3000")]
        bind: String,
        #[arg(long, env = "RUSTCAL_DB", default_value = "./rustcal.db")]
        db: PathBuf,
        #[arg(long, env = "RUSTCAL_PUBLIC_URL", default_value = "http://127.0.0.1:3000")]
        public_url: String,
        #[arg(long, env = "RUSTCAL_ADMIN_PASSWORD", hide_env_values = true)]
        admin_password: Option<String>,
        #[arg(long, env = "RUSTCAL_HOST_NAME")]
        host_name: Option<String>,
        #[arg(long, env = "RUSTCAL_HOST_EMAIL")]
        host_email: Option<String>,
        #[arg(long, env = "RUSTCAL_TURNSTILE_SITE_KEY")]
        turnstile_site_key: Option<String>,
        #[arg(long, env = "RUSTCAL_TURNSTILE_SECRET", hide_env_values = true)]
        turnstile_secret_key: Option<String>,
        #[arg(long, env = "RUSTCAL_TURNSTILE_HOSTNAMES")]
        turnstile_hostnames: Option<String>,
        /// Reverse proxy trust for client IPs: none | cloudflare | xff | xff:<hops>
        #[arg(long, env = "RUSTCAL_TRUSTED_PROXY", default_value = "none")]
        trusted_proxy: String,
    },
    /// Run the MCP server over stdio (for local Claude Desktop / Cursor / Antigravity)
    Mcp {
        #[arg(long, env = "RUSTCAL_DB", default_value = "./rustcal.db")]
        db: PathBuf,
    },
    /// Manage scoped MCP bearer tokens from the CLI
    Token {
        #[command(subcommand)]
        action: TokenAction,
    },
}

#[derive(Subcommand, Debug)]
enum TokenAction {
    /// Mint a new scoped MCP bearer token (prints raw token once to stdout)
    Create {
        #[arg(long)]
        name: String,
        #[arg(
            long,
            default_value = "read:slots,read:bookings,write:burn_links,write:bookings"
        )]
        scopes: String,
        #[arg(long, env = "RUSTCAL_DB", default_value = "./rustcal.db")]
        db: PathBuf,
    },
}

#[tokio::main]
async fn main() {
    let cli = Cli::parse();

    match cli.command {
        Some(Commands::Serve {
            bind,
            db,
            public_url,
            admin_password,
            host_name,
            host_email,
            turnstile_site_key,
            turnstile_secret_key,
            turnstile_hostnames,
            trusted_proxy,
        }) => {
            run_serve(
                bind,
                db,
                public_url,
                admin_password,
                host_name,
                host_email,
                turnstile_site_key,
                turnstile_secret_key,
                turnstile_hostnames,
                trusted_proxy,
            )
            .await
        }
        None => {
            run_serve(
                cli.bind,
                cli.db,
                cli.public_url,
                cli.admin_password,
                cli.host_name,
                cli.host_email,
                cli.turnstile_site_key,
                cli.turnstile_secret_key,
                cli.turnstile_hostnames,
                cli.trusted_proxy,
            )
            .await
        }
        Some(Commands::Mcp { db }) => {
            let database = Database::open(&db).expect("failed to open SQLite database");
            let state = AppState::new(database);
            if let Err(err) = mcp::run_stdio(state).await {
                eprintln!("rustcal mcp error: {err}");
                std::process::exit(1);
            }
        }
        Some(Commands::Token {
            action: TokenAction::Create { name, scopes, db },
        }) => {
            let database = Database::open(&db).expect("failed to open SQLite database");
            match database.create_mcp_token(&name, &scopes) {
                Ok(created) => {
                    println!("{}", created.raw_token);
                    eprintln!(
                        "Created MCP token '{}' (prefix: {}, scopes: {})",
                        created.name, created.token_prefix, created.scopes
                    );
                }
                Err(err) => {
                    eprintln!("failed to create token: {err}");
                    std::process::exit(1);
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_serve(
    bind: String,
    db_path: PathBuf,
    public_url: String,
    admin_password: Option<String>,
    host_name: Option<String>,
    host_email: Option<String>,
    turnstile_site_key: Option<String>,
    turnstile_secret_key: Option<String>,
    turnstile_hostnames: Option<String>,
    trusted_proxy: String,
) {
    let proxy_mode: TrustedProxy = trusted_proxy.parse().unwrap_or_else(|err: String| {
        eprintln!("rustcal: {err}");
        std::process::exit(2);
    });
    let database = Database::open(&db_path).expect("failed to open SQLite database");
    let clean_url = public_url.trim_end_matches('/').to_string();
    database
        .ensure_public_url(&clean_url)
        .expect("failed to persist public URL");

    if host_name.is_some() || host_email.is_some() {
        database
            .ensure_host_identity(host_name.as_deref(), host_email.as_deref())
            .expect("failed to persist host identity");
    }

    if let Some(password) = admin_password.filter(|p| !p.trim().is_empty()) {
        if password.chars().count() < MIN_ADMIN_PASSWORD_LEN {
            eprintln!(
                "WARNING: RUSTCAL_ADMIN_PASSWORD is shorter than {MIN_ADMIN_PASSWORD_LEN} characters. Use a longer random password."
            );
        }
        database
            .bootstrap_admin_password(&password)
            .expect("failed to bootstrap admin password");
    }

    let ts_site = turnstile_site_key.or_else(|| std::env::var("TURNSTILE_SITE_KEY").ok());
    let ts_secret = turnstile_secret_key.or_else(|| std::env::var("TURNSTILE_SECRET").ok());
    let ts_hosts = turnstile_hostnames.or_else(|| std::env::var("TURNSTILE_HOSTNAMES").ok());
    if ts_site.is_some() && ts_secret.is_some() {
        database
            .ensure_turnstile_from_env(ts_site.as_deref(), ts_secret.as_deref(), ts_hosts.as_deref())
            .expect("failed to persist Cloudflare Turnstile config");
    }

    let is_initialized = database
        .get_settings()
        .map(|s| s.initialized)
        .unwrap_or(false);
    let turnstile_on = database
        .get_settings()
        .map(|s| s.turnstile_active())
        .unwrap_or(false);

    let state = AppState::with_trusted_proxy(database, proxy_mode);
    let setup_token = state.security.setup_token.clone();
    let app = web::router(state);

    let addr: SocketAddr = bind
        .parse()
        .unwrap_or_else(|_| panic!("invalid bind address: {bind}"));

    eprintln!(
        "RustCal v{} listening on http://{} (db: {}, public: {})",
        env!("CARGO_PKG_VERSION"),
        addr,
        db_path.display(),
        clean_url
    );
    eprintln!("Client IP source (RUSTCAL_TRUSTED_PROXY): {proxy_mode:?}");
    if clean_url.starts_with("https://") && !turnstile_on {
        eprintln!(
            "WARNING: Cloudflare Turnstile is disabled. Public booking pages rely only on rate limits and a honeypot; enable Turnstile in /admin/calendars."
        );
    }
    if !is_initialized {
        eprintln!(
            "First-run setup is locked with a one-time token:\n  Token: {setup_token}\n  URL:   {clean_url}/setup?token={setup_token}"
        );
    }

    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .expect("failed to bind TCP listener");

    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown_signal())
    .await
    .expect("HTTP server error");
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };

    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut sig) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            sig.recv().await;
        }
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
}

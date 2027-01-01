#![forbid(unsafe_code)]

use std::net::SocketAddr;
use std::path::PathBuf;

use clap::{Parser, Subcommand};
use rustcal::db::Database;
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
    #[arg(long, env = "RUSTCAL_ADMIN_PASSWORD")]
    admin_password: Option<String>,

    /// Optional owner display name for headless bootstrap
    #[arg(long, env = "RUSTCAL_HOST_NAME")]
    host_name: Option<String>,

    /// Optional owner notification email for headless bootstrap
    #[arg(long, env = "RUSTCAL_HOST_EMAIL")]
    host_email: Option<String>,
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
        #[arg(long, env = "RUSTCAL_ADMIN_PASSWORD")]
        admin_password: Option<String>,
        #[arg(long, env = "RUSTCAL_HOST_NAME")]
        host_name: Option<String>,
        #[arg(long, env = "RUSTCAL_HOST_EMAIL")]
        host_email: Option<String>,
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
        }) => run_serve(bind, db, public_url, admin_password, host_name, host_email).await,
        None => {
            run_serve(
                cli.bind,
                cli.db,
                cli.public_url,
                cli.admin_password,
                cli.host_name,
                cli.host_email,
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

async fn run_serve(
    bind: String,
    db_path: PathBuf,
    public_url: String,
    admin_password: Option<String>,
    host_name: Option<String>,
    host_email: Option<String>,
) {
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
        database
            .bootstrap_admin_password(&password)
            .expect("failed to bootstrap admin password");
    }

    let state = AppState::new(database);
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

    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .expect("failed to bind TCP listener");

    axum::serve(listener, app)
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

use std::sync::OnceLock;

use askama::Template;
use axum::extract::{DefaultBodyLimit, Path, Query, State};
use axum::http::header::{
    CACHE_CONTROL, CONTENT_DISPOSITION, CONTENT_SECURITY_POLICY, CONTENT_TYPE, COOKIE, SET_COOKIE,
};
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode};
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Form, Json, Router};
use chrono::{DateTime, Datelike, Duration, NaiveDate, NaiveTime, TimeZone, Utc};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::db::{
    avatar_url_from_hash, compute_monogram, decode_image_data_uri, logo_asset_url,
    sanitize_hex_color, sanitize_hex_color_or, sanitize_topic_color, sha256_hex,
    wallpaper_url_from_hash, AppearanceV2Update, AvailabilityRule, BookingError, NewBookingRequest,
    PublicProfileUpdate, Settings, MAX_CALENDAR_SOURCES, TOPIC_COLOR_PRESETS,
};
use crate::favicon::{
    brand_apple_touch_icon_bytes, brand_favicon_ico_bytes, render_slot_pills_favicon_svg,
};
use crate::ics::{generate_booking_ics, google_calendar_template_url};
use crate::mcp::{handle_jsonrpc, parse_scopes};
use crate::outbound::OutboundClient;
use crate::providers::{
    dispatch_notifications, ensure_external_busy_fresh, exchange_google_code,
    google_oauth_authorize_url, provision_meeting, refresh_all_calendar_sources,
    refresh_google_busy_cache, refresh_ics_busy_cache, send_test_owner_email,
    sync_existing_bookings_to_google, trigger_external_busy_refresh_background,
    verify_and_test_telegram, NotificationKind,
};
use crate::slots::{
    build_month_grid, common_timezones, compute_slots_for_date, parse_tz, prev_next_month,
};
use crate::AppState;

const APP_CSS: &str = include_str!("../static/app.css");
const APP_JS: &str = include_str!("../static/app.js");
const FAVICON_SVG: &str = include_str!("../static/favicon.svg");
const SESSION_COOKIE: &str = "rustcal_session";

fn asset_version() -> &'static str {
    static VERSION: OnceLock<String> = OnceLock::new();
    VERSION
        .get_or_init(|| {
            let full = crate::db::sha256_hex(&format!("{APP_CSS}::{APP_JS}::{FAVICON_SVG}"));
            format!("v3-{}", &full[..12])
        })
        .as_str()
}

pub fn router(state: AppState) -> Router {
    Router::new()
        .route("/healthz", get(healthz))
        .route("/favicon.svg", get(serve_favicon_svg))
        .route("/favicon.ico", get(serve_favicon_ico))
        .route("/apple-touch-icon.png", get(serve_apple_touch_icon))
        .route("/static/app.css", get(serve_css))
        .route("/static/app.js", get(serve_js))
        .route("/static/wallpaper/:hash", get(serve_wallpaper))
        .route("/static/avatar/:hash", get(serve_avatar))
        .route("/static/logo/:hash", get(serve_custom_logo))
        .route("/static/favicon/:spec", get(serve_dynamic_favicon_svg))
        .route("/static/:ver/app.css", get(serve_css_versioned))
        .route("/static/:ver/app.js", get(serve_js_versioned))
        .route("/static/:ver/favicon.svg", get(serve_favicon_svg_versioned))
        .route("/mcp", post(mcp_http_handler))
        .route("/", get(root_page))
        .route("/setup", get(setup_page).post(setup_submit))
        .route("/admin/login", get(login_page).post(login_submit))
        .route("/admin/logout", post(logout_submit))
        .route("/admin", get(admin_bookings_page))
        .route(
            "/admin/public-profile",
            post(admin_save_public_profile).layer(DefaultBodyLimit::max(16 * 1024 * 1024)),
        )
        .route("/admin/links", post(admin_create_burn_link))
        .route("/admin/meeting-types", post(admin_upsert_meeting_type))
        .route("/admin/meeting-types/:id/toggle", post(admin_toggle_meeting_type))
        .route("/admin/meeting-types/:id/delete", post(admin_delete_meeting_type))
        .route("/admin/bookings/:id/cancel", post(admin_cancel_booking))
        .route("/admin/calendars", get(admin_calendars_page))
        .route("/admin/calendars/refresh-all", post(admin_refresh_all_calendars))
        .route("/admin/calendars/sources/ics", post(admin_add_ics_source))
        .route("/admin/calendars/sources/:id/toggle", post(admin_toggle_calendar_source))
        .route(
            "/admin/calendars/sources/:id/write-target",
            post(admin_set_write_target_calendar),
        )
        .route("/admin/calendars/sources/:id/delete", post(admin_delete_calendar_source))
        .route("/admin/calendars/quick-connect", post(admin_quick_connect_ics))
        .route("/admin/calendars/ics-refresh", post(admin_refresh_ics_busy))
        .route("/admin/calendars/activate-google", post(admin_activate_google_mode))
        .route("/admin/calendars/video", post(admin_save_video))
        .route("/admin/calendars/notifications", post(admin_save_notifications))
        .route("/admin/calendars/telegram-test", post(admin_test_telegram))
        .route("/admin/calendars/email-test", post(admin_test_email))
        .route("/admin/calendars/simple", post(admin_save_simple))
        .route("/admin/calendars/advanced", post(admin_save_advanced))
        .route("/admin/calendars/google-refresh", post(admin_refresh_google_busy))
        .route("/admin/calendars/sync-existing", post(admin_sync_existing))
        .route("/admin/availability", post(admin_save_availability))
        .route("/admin/availability/overrides", post(admin_add_date_override))
        .route("/admin/availability/overrides/:id/delete", post(admin_delete_date_override))
        .route("/admin/google/connect", get(admin_google_connect))
        .route("/admin/google/callback", get(admin_google_callback))
        .route(
            "/admin/appearance",
            get(admin_appearance_page)
                .post(admin_save_appearance)
                .layer(DefaultBodyLimit::max(16 * 1024 * 1024)),
        )
        .route("/admin/appearance/reset", post(admin_reset_appearance))
        .route("/admin/mcp", get(admin_mcp_page))
        .route("/admin/mcp/tokens", post(admin_create_mcp_token))
        .route("/admin/mcp/tokens/:id/revoke", post(admin_revoke_mcp_token))
        .route("/b/:manage_token", get(booking_confirmed_page))
        .route("/b/:manage_token/ics", get(booking_download_ics))
        .route("/b/:manage_token/cancel", post(booking_cancel_guest))
        .route("/:slug", get(guest_booking_page))
        .route("/:slug/book", post(guest_book_submit))
        .fallback(|| async { (StatusCode::NOT_FOUND, [(CACHE_CONTROL, "no-store")], "Not Found") })
        .with_state(state)
}

async fn healthz(State(state): State<AppState>) -> impl IntoResponse {
    Json(json!({
        "status": "ok",
        "version": state.version,
        "sqlite": "wal"
    }))
}

async fn serve_css() -> impl IntoResponse {
    (
        [
            (CONTENT_TYPE, "text/css; charset=utf-8"),
            (CACHE_CONTROL, "no-cache"),
        ],
        APP_CSS,
    )
}

async fn serve_js() -> impl IntoResponse {
    (
        [
            (CONTENT_TYPE, "application/javascript; charset=utf-8"),
            (CACHE_CONTROL, "no-cache"),
        ],
        APP_JS,
    )
}

fn versioned_static_response(
    ver: &str,
    content_type: &'static str,
    body: &'static str,
) -> Response {
    if ver == asset_version() {
        (
            [
                (CONTENT_TYPE, content_type),
                (CACHE_CONTROL, "public, max-age=31536000, immutable"),
            ],
            body,
        )
            .into_response()
    } else {
        (
            StatusCode::NOT_FOUND,
            [
                (CACHE_CONTROL, "private, no-store, no-cache, max-age=0"),
                (HeaderName::from_static("cdn-cache-control"), "no-store"),
            ],
            "Asset version mismatch",
        )
            .into_response()
    }
}

async fn serve_css_versioned(Path(ver): Path<String>) -> Response {
    versioned_static_response(&ver, "text/css; charset=utf-8", APP_CSS)
}

async fn serve_js_versioned(Path(ver): Path<String>) -> Response {
    versioned_static_response(&ver, "application/javascript; charset=utf-8", APP_JS)
}

async fn serve_favicon_svg() -> impl IntoResponse {
    (
        [
            (CONTENT_TYPE, "image/svg+xml; charset=utf-8"),
            (CACHE_CONTROL, "public, max-age=86400"),
        ],
        FAVICON_SVG,
    )
}

async fn serve_favicon_svg_versioned(Path(ver): Path<String>) -> Response {
    versioned_static_response(&ver, "image/svg+xml; charset=utf-8", FAVICON_SVG)
}

async fn serve_favicon_ico() -> impl IntoResponse {
    (
        [
            (CONTENT_TYPE, "image/x-icon"),
            (CACHE_CONTROL, "public, max-age=86400"),
        ],
        brand_favicon_ico_bytes(),
    )
}

async fn serve_apple_touch_icon() -> impl IntoResponse {
    (
        [
            (CONTENT_TYPE, "image/png"),
            (CACHE_CONTROL, "public, max-age=86400"),
        ],
        brand_apple_touch_icon_bytes(),
    )
}

async fn serve_dynamic_favicon_svg(Path(spec): Path<String>) -> impl IntoResponse {
    let raw = spec.strip_suffix(".svg").unwrap_or(&spec);
    let candidate = format!("#{raw}");
    let svg = render_slot_pills_favicon_svg(&candidate);
    (
        [
            (CONTENT_TYPE, "image/svg+xml; charset=utf-8"),
            (CACHE_CONTROL, "public, max-age=31536000, immutable"),
        ],
        svg,
    )
}

async fn serve_custom_logo(
    State(state): State<AppState>,
    Path(hash): Path<String>,
) -> Response {
    if hash.len() != 16 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
        return (StatusCode::NOT_FOUND, [(CACHE_CONTROL, "no-store")], "Not Found").into_response();
    }

    let uri = state
        .db
        .lock()
        .ok()
        .and_then(|db| db.get_settings().ok())
        .map(|s| s.logo_data_uri)
        .unwrap_or_default();
    let trimmed = uri.trim();
    if trimmed.is_empty() || !sha256_hex(trimmed).starts_with(&hash) {
        return (StatusCode::NOT_FOUND, [(CACHE_CONTROL, "no-store")], "Not Found").into_response();
    }

    let Some((mime, raw_bytes)) = decode_image_data_uri(trimmed) else {
        return (StatusCode::NOT_FOUND, [(CACHE_CONTROL, "no-store")], "Not Found").into_response();
    };

    binary_asset_response(mime, raw_bytes)
}

fn guest_favicon_link(settings: &Settings) -> (String, &'static str) {
    let trimmed_logo = settings.logo_data_uri.trim();
    if !trimmed_logo.is_empty() {
        if let Some((mime, _)) = decode_image_data_uri(trimmed_logo) {
            let hash = sha256_hex(trimmed_logo);
            return (format!("/static/logo/{}", &hash[..16]), mime);
        }
    }
    let hex = sanitize_hex_color(&settings.accent_color);
    (format!("/static/favicon/{}.svg", &hex[1..]), "image/svg+xml")
}

async fn serve_wallpaper(
    State(state): State<AppState>,
    Path(hash): Path<String>,
) -> Response {
    if hash.len() != 16 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
        return (StatusCode::NOT_FOUND, [(CACHE_CONTROL, "no-store")], "Not Found").into_response();
    }

    if let Ok(guard) = state.wallpaper_cache.lock() {
        if let Some((ref cached_hash, mime, ref bytes)) = *guard {
            if cached_hash == &hash {
                return (
                    [
                        (CONTENT_TYPE, mime),
                        (CACHE_CONTROL, "public, max-age=31536000, immutable"),
                    ],
                    axum::body::Body::from(bytes.to_vec()),
                )
                    .into_response();
            }
        }
    }

    let uri = state
        .db
        .lock()
        .ok()
        .and_then(|db| db.get_wallpaper_data_uri().ok())
        .unwrap_or_default();
    let trimmed = uri.trim();
    if trimmed.is_empty() || !sha256_hex(trimmed).starts_with(&hash) {
        return (StatusCode::NOT_FOUND, [(CACHE_CONTROL, "no-store")], "Not Found").into_response();
    }

    let Some((mime, raw_bytes)) = decode_image_data_uri(trimmed) else {
        return (StatusCode::NOT_FOUND, [(CACHE_CONTROL, "no-store")], "Not Found").into_response();
    };

    let shared: std::sync::Arc<[u8]> = std::sync::Arc::from(raw_bytes);
    if let Ok(mut guard) = state.wallpaper_cache.lock() {
        *guard = Some((hash, mime, shared.clone()));
    }

    (
        [
            (CONTENT_TYPE, mime),
            (CACHE_CONTROL, "public, max-age=31536000, immutable"),
        ],
        axum::body::Body::from(shared.to_vec()),
    )
        .into_response()
}

fn binary_asset_response(mime: &'static str, bytes: Vec<u8>) -> Response {
    let mut resp = (
        [
            (CONTENT_TYPE, mime),
            (CACHE_CONTROL, "public, max-age=31536000, immutable"),
        ],
        axum::body::Body::from(bytes),
    )
        .into_response();
    if mime == "image/svg+xml" {
        resp.headers_mut().insert(
            CONTENT_SECURITY_POLICY,
            HeaderValue::from_static("default-src 'none'; style-src 'unsafe-inline'"),
        );
    }
    resp
}

async fn serve_avatar(State(state): State<AppState>, Path(hash): Path<String>) -> Response {
    if hash.len() != 16 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
        return (StatusCode::NOT_FOUND, [(CACHE_CONTROL, "no-store")], "Not Found").into_response();
    }

    if let Ok(guard) = state.avatar_cache.lock() {
        if let Some((ref cached_hash, mime, ref bytes)) = *guard {
            if cached_hash == &hash {
                return binary_asset_response(mime, bytes.to_vec());
            }
        }
    }

    let uri = state
        .db
        .lock()
        .ok()
        .and_then(|db| db.get_avatar_data_uri().ok())
        .unwrap_or_default();
    let trimmed = uri.trim();
    if trimmed.is_empty() || !sha256_hex(trimmed).starts_with(&hash) {
        return (StatusCode::NOT_FOUND, [(CACHE_CONTROL, "no-store")], "Not Found").into_response();
    }

    let Some((mime, raw_bytes)) = decode_image_data_uri(trimmed) else {
        return (StatusCode::NOT_FOUND, [(CACHE_CONTROL, "no-store")], "Not Found").into_response();
    };

    let shared: std::sync::Arc<[u8]> = std::sync::Arc::from(raw_bytes);
    if let Ok(mut guard) = state.avatar_cache.lock() {
        *guard = Some((hash, mime, shared.clone()));
    }

    binary_asset_response(mime, shared.to_vec())
}

fn format_duration_label(duration_minutes: i64) -> String {
    if duration_minutes >= 120 && duration_minutes % 60 == 0 {
        format!("{} hr", duration_minutes / 60)
    } else {
        format!("{duration_minutes} min")
    }
}

#[derive(Deserialize, Default)]
struct HostDirectoryQuery {
    tz: Option<String>,
}

struct DirectoryTopicVm {
    href: String,
    title: String,
    duration_label: String,
    location_label: String,
    description: String,
    topic_color: String,
}

#[derive(Template)]
#[template(path = "host_directory.html")]
struct HostDirectoryTemplate {
    asset_v: &'static str,
    guest_favicon_href: String,
    guest_favicon_type: &'static str,
    theme_css: String,
    is_theme_centered: bool,
    is_theme_sidebar: bool,
    surface_tone: String,
    brand_display_name: String,
    public_domain: String,
    has_custom_logo: bool,
    logo_data_uri: String,
    show_monogram: bool,
    brand_monogram: String,
    hide_powered_by: bool,
    host_name: String,
    host_initial: String,
    host_headline: String,
    welcome_message: String,
    host_timezone: String,
    avatar_url: String,
    topics: Vec<DirectoryTopicVm>,
    topics_count_label: String,
}

async fn root_page(
    State(state): State<AppState>,
    Query(q): Query<HostDirectoryQuery>,
) -> Response {
    let (settings, active_mts, listed_mts) = {
        let db = match state.db.lock() {
            Ok(d) => d,
            Err(_) => return (StatusCode::INTERNAL_SERVER_ERROR, "DB lock").into_response(),
        };
        let settings = match db.get_settings() {
            Ok(s) => s,
            Err(_) => return (StatusCode::INTERNAL_SERVER_ERROR, "DB error").into_response(),
        };
        let active_mts = db.list_meeting_types().unwrap_or_default();
        let listed_mts = db.list_directory_meeting_types().unwrap_or_default();
        (settings, active_mts, listed_mts)
    };

    if !settings.initialized {
        return Redirect::to("/setup").into_response();
    }

    let tz_clean = q
        .tz
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    if settings.root_mode == "redirect" {
        let default_slug = active_mts
            .first()
            .map(|m| m.slug.as_str())
            .unwrap_or("30m");
        let target = match tz_clean {
            Some(tz) => format!("/{default_slug}?tz={}", urlencoding::encode(tz)),
            None => format!("/{default_slug}"),
        };
        return Redirect::to(&target).into_response();
    }

    trigger_external_busy_refresh_background(&state, std::time::Duration::from_secs(60));

    let theme_css = build_guest_theme_css(&settings);
    let (guest_favicon_href, guest_favicon_type) = guest_favicon_link(&settings);
    let is_theme_centered = settings.layout_theme == "centered";
    let is_theme_sidebar = settings.layout_theme == "sidebar";
    let brand_display_name = if settings.brand_name.trim().is_empty() {
        "RustCal".to_string()
    } else {
        settings.brand_name.clone()
    };
    let brand_monogram = compute_monogram(&settings.brand_name, &settings.host_name);
    let logo_url = logo_asset_url(&settings.logo_data_uri).unwrap_or_default();
    let has_custom_logo = !logo_url.is_empty();
    let show_monogram = !has_custom_logo && settings.monogram_fallback;
    let public_domain = settings
        .public_base_url
        .trim_end_matches('/')
        .trim_start_matches("https://")
        .trim_start_matches("http://")
        .to_string();
    let host_initial = settings
        .host_name
        .chars()
        .next()
        .unwrap_or('A')
        .to_uppercase()
        .to_string();
    let avatar_url = avatar_url_from_hash(&settings.avatar_hash).unwrap_or_default();

    let topics: Vec<DirectoryTopicVm> = listed_mts
        .into_iter()
        .map(|m| {
            let href = match tz_clean {
                Some(tz) => format!("/{}?tz={}", m.slug, urlencoding::encode(tz)),
                None => format!("/{}", m.slug),
            };
            DirectoryTopicVm {
                href,
                title: m.title,
                duration_label: format_duration_label(m.duration_minutes),
                location_label: m.location_label,
                description: m.description,
                topic_color: sanitize_topic_color(&m.topic_color),
            }
        })
        .collect();

    let topics_count_label = if topics.len() == 1 {
        "1 topic".to_string()
    } else {
        format!("{} topics", topics.len())
    };

    render_html(HostDirectoryTemplate {
        asset_v: asset_version(),
        guest_favicon_href,
        guest_favicon_type,
        theme_css,
        is_theme_centered,
        is_theme_sidebar,
        surface_tone: settings.surface_tone,
        brand_display_name,
        public_domain,
        has_custom_logo,
        logo_data_uri: logo_url,
        show_monogram,
        brand_monogram,
        hide_powered_by: settings.hide_powered_by,
        host_name: settings.host_name,
        host_initial,
        host_headline: settings.host_headline,
        welcome_message: settings.welcome_message,
        host_timezone: settings.host_timezone,
        avatar_url,
        topics,
        topics_count_label,
    })
}

// ---------- Setup & Auth ----------

struct TzOptionVm {
    name: String,
    selected: bool,
}

fn build_tz_options(selected: &str) -> Vec<TzOptionVm> {
    let mut opts: Vec<TzOptionVm> = common_timezones()
        .iter()
        .map(|&tz| TzOptionVm {
            name: tz.to_string(),
            selected: tz == selected,
        })
        .collect();
    if !selected.is_empty() && !opts.iter().any(|o| o.name == selected) {
        opts.insert(
            0,
            TzOptionVm {
                name: selected.to_string(),
                selected: true,
            },
        );
    }
    opts
}

#[derive(Template)]
#[template(path = "setup.html")]
struct SetupTemplate {
    asset_v: &'static str,
    error: String,
    host_name: String,
    host_email: String,
    public_base_url: String,
    timezones: Vec<TzOptionVm>,
}

async fn setup_page(State(state): State<AppState>) -> Response {
    let settings = match state.db.lock().ok().and_then(|db| db.get_settings().ok()) {
        Some(s) => s,
        None => return (StatusCode::INTERNAL_SERVER_ERROR, "DB error").into_response(),
    };
    if settings.initialized {
        return Redirect::to("/admin/login").into_response();
    }
    render_html(SetupTemplate {
        asset_v: asset_version(),
        error: String::new(),
        host_name: settings.host_name,
        host_email: settings.host_email,
        public_base_url: settings.public_base_url,
        timezones: build_tz_options(&settings.host_timezone),
    })
}

#[derive(Deserialize)]
struct SetupForm {
    host_name: String,
    host_email: String,
    host_timezone: String,
    public_base_url: String,
    password: String,
}

async fn setup_submit(State(state): State<AppState>, Form(form): Form<SetupForm>) -> Response {
    let mut response_cookie = String::new();
    {
        let db = match state.db.lock() {
            Ok(d) => d,
            Err(_) => return (StatusCode::INTERNAL_SERVER_ERROR, "DB lock").into_response(),
        };
        let settings = match db.get_settings() {
            Ok(s) => s,
            Err(_) => return (StatusCode::INTERNAL_SERVER_ERROR, "DB error").into_response(),
        };
        if settings.initialized {
            return Redirect::to("/admin/login").into_response();
        }
        if form.password.len() < 8 {
            return render_html(SetupTemplate {
                asset_v: asset_version(),
                error: "Password must be at least 8 characters.".to_string(),
                host_name: form.host_name,
                host_email: form.host_email,
                public_base_url: form.public_base_url,
                timezones: build_tz_options(&form.host_timezone),
            });
        }
        if db
            .complete_setup(
                &form.host_name,
                &form.host_email,
                &form.host_timezone,
                &form.public_base_url,
                &form.password,
            )
            .is_err()
        {
            return (StatusCode::INTERNAL_SERVER_ERROR, "Setup failed").into_response();
        }
        if let Ok(session) = db.create_admin_session() {
            response_cookie = session;
        }
    }

    let mut resp = Redirect::to("/admin").into_response();
    set_session_cookie(&mut resp, &response_cookie);
    resp
}

#[derive(Template)]
#[template(path = "login.html")]
struct LoginTemplate {
    asset_v: &'static str,
    error: String,
}

async fn login_page(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if is_authenticated(&state, &headers) {
        return Redirect::to("/admin").into_response();
    }
    let initialized = state
        .db
        .lock()
        .ok()
        .and_then(|db| db.get_settings().ok())
        .map(|s| s.initialized)
        .unwrap_or(false);
    if !initialized {
        return Redirect::to("/setup").into_response();
    }
    render_html(LoginTemplate {
        asset_v: asset_version(),
        error: String::new(),
    })
}

#[derive(Deserialize)]
struct LoginForm {
    password: String,
}

async fn login_submit(State(state): State<AppState>, Form(form): Form<LoginForm>) -> Response {
    let session = {
        let db = match state.db.lock() {
            Ok(d) => d,
            Err(_) => return (StatusCode::INTERNAL_SERVER_ERROR, "DB lock").into_response(),
        };
        match db.verify_admin_password(&form.password) {
            Ok(true) => db.create_admin_session().ok(),
            _ => None,
        }
    };

    match session {
        Some(tok) => {
            let mut resp = Redirect::to("/admin").into_response();
            set_session_cookie(&mut resp, &tok);
            resp
        }
        None => render_html(LoginTemplate {
            asset_v: asset_version(),
            error: "Invalid admin password.".to_string(),
        }),
    }
}

async fn logout_submit(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Some(tok) = extract_cookie(&headers, SESSION_COOKIE) {
        if let Ok(db) = state.db.lock() {
            let _ = db.delete_admin_session(&tok);
        }
    }
    let mut resp = Redirect::to("/admin/login").into_response();
    if let Ok(val) = HeaderValue::from_str(&format!(
        "{SESSION_COOKIE}=; Path=/; HttpOnly; SameSite=Lax; Max-Age=0"
    )) {
        resp.headers_mut().append(SET_COOKIE, val);
    }
    resp
}

// ---------- Guest Booking & Confirmed Flow ----------

#[derive(Deserialize, Default)]
struct GuestBookingQuery {
    date: Option<String>,
    month: Option<String>,
    tz: Option<String>,
    t: Option<String>,
    reschedule: Option<String>,
    err: Option<String>,
}

struct CalCellVm {
    day_num: String,
    date_iso: String,
    url: String,
    is_empty: bool,
    is_available: bool,
    is_selected: bool,
}

struct WeekCellVm {
    weekday_label: &'static str,
    day_num: String,
    date_iso: String,
    url: String,
    is_available: bool,
    is_selected: bool,
}

struct SlotVm {
    start_rfc3339: String,
    guest_label: String,
    host_label: String,
    is_override: bool,
    is_selected: bool,
}

/// Builds a strictly validated CSS `:root` override block + background pattern rules for public guest pages.
/// Every value is derived from validated hex digits, validated base64 image URIs, or fixed enums — never raw user CSS.
pub fn build_guest_theme_css(settings: &Settings) -> String {
    fn parse_rgb(hex: &str, fallback: (u8, u8, u8)) -> (u8, u8, u8) {
        if hex.len() == 7 && hex.starts_with('#') {
            let r = u8::from_str_radix(&hex[1..3], 16).unwrap_or(fallback.0);
            let g = u8::from_str_radix(&hex[3..5], 16).unwrap_or(fallback.1);
            let b = u8::from_str_radix(&hex[5..7], 16).unwrap_or(fallback.2);
            (r, g, b)
        } else {
            fallback
        }
    }

    fn mix_rgb(a: (u8, u8, u8), b: (u8, u8, u8), pct_a: u16) -> (u8, u8, u8) {
        let pct_b = 100u16.saturating_sub(pct_a);
        (
            ((u16::from(a.0) * pct_a + u16::from(b.0) * pct_b) / 100) as u8,
            ((u16::from(a.1) * pct_a + u16::from(b.1) * pct_b) / 100) as u8,
            ((u16::from(a.2) * pct_a + u16::from(b.2) * pct_b) / 100) as u8,
        )
    }

    fn rgb_hex(c: (u8, u8, u8)) -> String {
        format!("#{:02X}{:02X}{:02X}", c.0, c.1, c.2)
    }

    let hex = sanitize_hex_color(&settings.accent_color);
    let (r, g, b) = parse_rgb(&hex, (0x90, 0x3F, 0x00));

    let hr = (u16::from(r) * 85 / 100) as u8;
    let hg = (u16::from(g) * 85 / 100) as u8;
    let hb = (u16::from(b) * 85 / 100) as u8;

    let sr = (u16::from(r) * 78 / 100) as u8;
    let sg = (u16::from(g) * 78 / 100) as u8;
    let sb = (u16::from(b) * 78 / 100) as u8;

    let luma = (299 * u32::from(r) + 587 * u32::from(g) + 114 * u32::from(b)) / 1000;
    let on_primary = if luma > 165 { "#18181B" } else { "#FFFFFF" };
    let sidebar_ink =
        if (299 * u32::from(sr) + 587 * u32::from(sg) + 114 * u32::from(sb)) / 1000 > 165 {
            "#18181B"
        } else {
            "#FFFFFF"
        };

    let is_carbon = settings.surface_tone == "carbon";
    let (bg, bg_rgb, on_bg, surface, surface_lowest, muted) = match settings.surface_tone.as_str() {
        "crisp" => ("#FFFFFF", (255, 255, 255), "#0F172A", "#F8FAFC", "#FFFFFF", "#475569"),
        "slate" => ("#F8FAFC", (248, 250, 252), "#0F172A", "#F1F5F9", "#FFFFFF", "#475569"),
        "carbon" => ("#0F1115", (15, 17, 21), "#F4F4F5", "#181B20", "#181B20", "#A1A1AA"),
        _ => ("#FDFBF7", (253, 251, 247), "#231914", "#FFF8F6", "#FFFFFF", "#564338"),
    };

    // Derive harmonized secondary tint, mid surface, input fill, and borders
    let sec_rgb = if settings.secondary_auto {
        if is_carbon {
            mix_rgb((24, 27, 32), (r, g, b), 86)
        } else {
            mix_rgb((255, 255, 255), (r, g, b), 92)
        }
    } else {
        let sec_hex = sanitize_hex_color_or(&settings.secondary_color, "#FFF1EB");
        parse_rgb(&sec_hex, (0xFF, 0xF1, 0xEB))
    };

    let surface_low = rgb_hex(sec_rgb);
    let surface_mid = rgb_hex(mix_rgb(sec_rgb, (r, g, b), 86));
    let border_rgb = if is_carbon {
        mix_rgb((46, 51, 61), (r, g, b), 78)
    } else {
        mix_rgb(mix_rgb(sec_rgb, (r, g, b), 82), (100, 116, 139), 88)
    };
    let border = rgb_hex(border_rgb);
    let input_bg = if is_carbon {
        format!("rgba({},{},{},0.45)", sec_rgb.0, sec_rgb.1, sec_rgb.2)
    } else {
        format!("rgba({},{},{},0.55)", sec_rgb.0, sec_rgb.1, sec_rgb.2)
    };

    let (r_sm, r_base, r_md, r_btn, r_slot) = match settings.corner_style.as_str() {
        "sharp" => ("2px", "4px", "4px", "4px", "4px"),
        "pill" => ("8px", "14px", "20px", "9999px", "9999px"),
        _ => ("4px", "8px", "12px", "8px", "10px"),
    };

    let mut css = format!(
        ":root {{\
         --primary:{hex};\
         --primary-hover:#{hr:02X}{hg:02X}{hb:02X};\
         --primary-soft:rgba({r},{g},{b},0.12);\
         --primary-sidebar:#{sr:02X}{sg:02X}{sb:02X};\
         --sidebar-ink:{sidebar_ink};\
         --on-primary:{on_primary};\
         --bg:{bg};\
         --on-bg:{on_bg};\
         --surface:{surface};\
         --surface-lowest:{surface_lowest};\
         --surface-low:{surface_low};\
         --surface-mid:{surface_mid};\
         --input-bg:{input_bg};\
         --on-surface-variant:{muted};\
         --outline-variant:{border};\
         --radius-sm:{r_sm};\
         --radius:{r_base};\
         --radius-md:{r_md};\
         --btn-radius:{r_btn};\
         --slot-radius:{r_slot};\
         }}"
    );

    // Background pattern or custom wallpaper (applied to guest page & Studio Sidebar canvas)
    let opacity_pct = settings.bg_opacity.clamp(0, 40) as f32;
    let alpha = opacity_pct / 100.0;
    let (pr, pg, pb) = if is_carbon && luma < 70 {
        (196u8, 204u8, 230u8)
    } else {
        (r, g, b)
    };

    let bg_rule = match settings.bg_pattern.as_str() {
        "dots" => format!(
            ".guest-page:not(:has(.studio-canvas)),.guest-page .studio-canvas{{background-color:var(--bg);background-image:radial-gradient(rgba({pr},{pg},{pb},{alpha:.3}) 1.15px,transparent 1.15px);background-size:16px 16px;}}"
        ),
        "grid" => format!(
            ".guest-page:not(:has(.studio-canvas)),.guest-page .studio-canvas{{background-color:var(--bg);background-image:linear-gradient(to right,rgba({pr},{pg},{pb},{alpha:.3}) 1px,transparent 1px),linear-gradient(to bottom,rgba({pr},{pg},{pb},{alpha:.3}) 1px,transparent 1px);background-size:24px 24px;}}"
        ),
        "topo" => format!(
            ".guest-page:not(:has(.studio-canvas)),.guest-page .studio-canvas{{background-color:var(--bg);background-image:repeating-radial-gradient(circle at 18% 22%,transparent 0,transparent 26px,rgba({pr},{pg},{pb},{alpha:.3}) 27px,transparent 28px);}}"
        ),
        "mesh" => {
            let mesh_b = (alpha * 1.8).min(0.65);
            format!(
                ".guest-page:not(:has(.studio-canvas)),.guest-page .studio-canvas{{background-color:var(--bg);background-image:radial-gradient(at 15% 15%,rgba({pr},{pg},{pb},{alpha:.3}) 0px,transparent 55%),radial-gradient(at 85% 85%,rgba({},{},{},{mesh_b:.3}) 0px,transparent 58%);}}",
                sec_rgb.0, sec_rgb.1, sec_rgb.2
            )
        }
        "custom" => {
            if let Some(asset_url) = wallpaper_url_from_hash(&settings.bg_image_hash) {
                let veil = 1.0 - alpha;
                format!(
                    ".guest-page:not(:has(.studio-canvas)),.guest-page .studio-canvas{{background-color:var(--bg);background-image:linear-gradient(rgba({},{},{},{veil:.3}),rgba({},{},{},{veil:.3})),url(\"{asset_url}\");background-size:cover;background-position:center;background-attachment:fixed;}}",
                    bg_rgb.0, bg_rgb.1, bg_rgb.2, bg_rgb.0, bg_rgb.1, bg_rgb.2
                )
            } else {
                String::new()
            }
        }
        _ => String::new(),
    };
    css.push_str(&bg_rule);
    css
}

#[derive(Template)]
#[template(path = "guest_booking.html")]
struct GuestBookingTemplate {
    asset_v: &'static str,
    guest_favicon_href: String,
    guest_favicon_type: &'static str,
    theme_css: String,
    is_theme_centered: bool,
    is_theme_sidebar: bool,
    surface_tone: String,
    brand_display_name: String,
    public_domain: String,
    has_custom_logo: bool,
    logo_data_uri: String,
    show_monogram: bool,
    brand_monogram: String,
    hide_powered_by: bool,
    meeting_slug: String,
    meeting_title: String,
    topic_color: String,
    duration_minutes: i64,
    location_label: String,
    meeting_description: String,
    host_name: String,
    host_initial: String,
    host_headline: String,
    avatar_url: String,
    show_back_to_directory: bool,
    directory_back_url: String,
    guest_timezone: String,
    timezones: Vec<TzOptionVm>,
    initial_tz_compare: String,
    month_label: String,
    prev_month_url: String,
    next_month_url: String,
    prev_week_url: String,
    next_week_url: String,
    calendar_cells: Vec<CalCellVm>,
    week_cells: Vec<WeekCellVm>,
    selected_date_label: String,
    slots: Vec<SlotVm>,
    slots_count: usize,
    selected_slot_rfc: String,
    month_slots_json: String,
    has_burn_link: bool,
    burn_token: String,
    burn_token_short: String,
    burn_guest_name: String,
    evening_override: bool,
    is_reschedule: bool,
    reschedule_token: String,
    reschedule_ref: String,
    prefill_name: String,
    prefill_email: String,
    error: String,
}

async fn guest_booking_page(
    State(state): State<AppState>,
    Path(slug): Path<String>,
    Query(q): Query<GuestBookingQuery>,
) -> Response {
    trigger_external_busy_refresh_background(&state, std::time::Duration::from_secs(60));

    let (settings, meeting, rules, bookings, busy_blocks, burn_link, reschedule_booking) = {
        let db = match state.db.lock() {
            Ok(d) => d,
            Err(_) => return (StatusCode::INTERNAL_SERVER_ERROR, "DB lock").into_response(),
        };
        let settings = match db.get_settings() {
            Ok(s) => s,
            Err(_) => return (StatusCode::INTERNAL_SERVER_ERROR, "DB error").into_response(),
        };
        let Some(meeting) = db.get_meeting_type_by_slug(&slug).ok().flatten() else {
            return (StatusCode::NOT_FOUND, "Meeting type not found").into_response();
        };

        let burn_link = match q.t.as_deref().filter(|s| !s.is_empty()) {
            Some(tok) => match db.get_burn_link_by_token(tok).ok().flatten() {
                Some(bl) if bl.status == "burned" => {
                    if let Some(bid) = bl.booking_id {
                        if let Ok(Some(existing)) = db.get_booking_by_id(bid) {
                            return Redirect::to(&format!("/b/{}", existing.manage_token))
                                .into_response();
                        }
                    }
                    return (StatusCode::GONE, "This 1-time invite has already been used.")
                        .into_response();
                }
                Some(bl) if bl.status == "waiting" => Some(bl),
                _ => {
                    return (StatusCode::NOT_FOUND, "Invalid or expired invite link.")
                        .into_response();
                }
            },
            None => None,
        };

        let reschedule_booking = q
            .reschedule
            .as_deref()
            .filter(|s| !s.is_empty())
            .and_then(|tok| db.get_booking_by_manage_token(tok).ok().flatten())
            .filter(|b| b.status == "confirmed");

        let rules = db.list_availability_rules().unwrap_or_default();
        let now = Utc::now();
        let bookings = db
            .list_confirmed_bookings_in_range(now - Duration::days(32), now + Duration::days(365))
            .unwrap_or_default();
        let busy_blocks = db
            .list_busy_blocks_in_range(now - Duration::days(32), now + Duration::days(365))
            .unwrap_or_default();

        (
            settings,
            meeting,
            rules,
            bookings,
            busy_blocks,
            burn_link,
            reschedule_booking,
        )
    };

    let host_tz = parse_tz(&settings.host_timezone);
    let guest_tz_name = q
        .tz
        .clone()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| settings.host_timezone.clone());
    let guest_tz = parse_tz(&guest_tz_name);
    let now = Utc::now();
    let today = now.with_timezone(&host_tz).date_naive();

    let (view_year, view_month) = q
        .month
        .as_deref()
        .and_then(parse_year_month)
        .or_else(|| {
            q.date
                .as_deref()
                .and_then(|d| NaiveDate::parse_from_str(d, "%Y-%m-%d").ok())
                .map(|d| (d.year(), d.month()))
        })
        .unwrap_or((today.year(), today.month()));

    let evening_override = burn_link
        .as_ref()
        .map(|b| b.evening_override)
        .unwrap_or(false);
    let ignore_id = reschedule_booking.as_ref().map(|b| b.id);

    let requested_date = q
        .date
        .as_deref()
        .and_then(|d| NaiveDate::parse_from_str(d, "%Y-%m-%d").ok());

    let (raw_cells, mut slot_map) = build_month_grid(
        view_year,
        view_month,
        requested_date.unwrap_or(today),
        host_tz,
        guest_tz,
        &rules,
        &bookings,
        &busy_blocks,
        meeting.duration_minutes,
        settings.buffer_minutes,
        settings.daily_cap,
        evening_override,
        now,
        ignore_id,
    );

    // Choose requested date or first available day in this month
    let selected_date = match requested_date {
        Some(d) => d,
        None => raw_cells
            .iter()
            .find(|c| c.is_available)
            .and_then(|c| NaiveDate::parse_from_str(&c.date_iso, "%Y-%m-%d").ok())
            .unwrap_or(today),
    };

    let build_query_url = |date_opt: Option<&str>, month_opt: Option<(i32, u32)>| -> String {
        let mut parts = vec![format!("tz={}", urlencoding::encode(&guest_tz_name))];
        if let Some(d) = date_opt {
            parts.push(format!("date={d}"));
        }
        if let Some((y, m)) = month_opt {
            parts.push(format!("month={y:04}-{m:02}"));
        }
        if let Some(ref bl) = burn_link {
            parts.push(format!("t={}", bl.token));
        }
        if let Some(ref rb) = reschedule_booking {
            parts.push(format!("reschedule={}", rb.manage_token));
        }
        format!("/{}?{}", meeting.slug, parts.join("&"))
    };

    let calendar_cells: Vec<CalCellVm> = raw_cells
        .into_iter()
        .map(|c| {
            let is_selected = !c.is_empty && c.date_iso == selected_date.format("%Y-%m-%d").to_string();
            let url = if c.is_empty {
                String::new()
            } else {
                build_query_url(Some(&c.date_iso), Some((view_year, view_month)))
            };
            CalCellVm {
                day_num: c.day_num,
                date_iso: c.date_iso,
                url,
                is_empty: c.is_empty,
                is_available: c.is_available,
                is_selected,
            }
        })
        .collect();

    let day_slots = slot_map.get(&selected_date).cloned().unwrap_or_default();
    let slots: Vec<SlotVm> = day_slots
        .iter()
        .enumerate()
        .map(|(i, s)| SlotVm {
            start_rfc3339: s.start_rfc3339.clone(),
            guest_label: s.guest_label.clone(),
            host_label: s.host_label.clone(),
            is_override: s.is_override,
            is_selected: i == 0,
        })
        .collect();

    let selected_slot_rfc = slots
        .first()
        .map(|s| s.start_rfc3339.clone())
        .unwrap_or_default();
    let initial_tz_compare = slots
        .first()
        .map(|s| {
            format!(
                "{} your time = {} {}'s time",
                s.guest_label, s.host_label, settings.host_name
            )
        })
        .unwrap_or_default();

    let ((py, pm), (ny, nm)) = prev_next_month(view_year, view_month);
    let month_first = NaiveDate::from_ymd_opt(view_year, view_month, 1).unwrap_or(today);
    let host_initial = settings
        .host_name
        .chars()
        .next()
        .unwrap_or('A')
        .to_uppercase()
        .to_string();

    let prefill_name = burn_link
        .as_ref()
        .map(|b| b.guest_name.clone())
        .or_else(|| reschedule_booking.as_ref().map(|b| b.guest_name.clone()))
        .unwrap_or_default();
    let prefill_email = reschedule_booking
        .as_ref()
        .map(|b| b.guest_email.clone())
        .unwrap_or_default();

    // Build 7-day Monday..Sunday week strip around selected_date for Minimal Centered theme
    let wd_offset = i64::from(selected_date.weekday().num_days_from_monday());
    let week_monday = selected_date - Duration::days(wd_offset);
    let week_labels = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
    let week_cells: Vec<WeekCellVm> = (0..7)
        .map(|i| {
            let d = week_monday + Duration::days(i);
            let is_available = if d.year() == view_year && d.month() == view_month {
                slot_map.get(&d).map(|v| !v.is_empty()).unwrap_or(false)
            } else {
                let extra = compute_slots_for_date(
                    d,
                    host_tz,
                    guest_tz,
                    &rules,
                    &bookings,
                    &busy_blocks,
                    meeting.duration_minutes,
                    settings.buffer_minutes,
                    settings.daily_cap,
                    evening_override,
                    now,
                    ignore_id,
                );
                let avail = !extra.is_empty();
                slot_map.insert(d, extra);
                avail
            };
            let iso = d.format("%Y-%m-%d").to_string();
            WeekCellVm {
                weekday_label: week_labels[i as usize],
                day_num: d.day().to_string(),
                date_iso: iso.clone(),
                url: build_query_url(Some(&iso), Some((d.year(), d.month()))),
                is_available,
                is_selected: d == selected_date,
            }
        })
        .collect();

    let mut month_slots_obj = serde_json::Map::new();
    for (d, d_slots) in &slot_map {
        if d_slots.is_empty() {
            continue;
        }
        let items: Vec<Value> = d_slots
            .iter()
            .map(|s| {
                json!({
                    "rfc": s.start_rfc3339,
                    "g": s.guest_label,
                    "h": s.host_label,
                    "ov": s.is_override
                })
            })
            .collect();
        month_slots_obj.insert(
            d.format("%Y-%m-%d").to_string(),
            json!({
                "date_label": d.format("%A, %b %d").to_string(),
                "slots": items
            }),
        );
    }
    let month_slots_json = serde_json::to_string(&Value::Object(month_slots_obj))
        .unwrap_or_else(|_| "{}".to_string())
        .replace("</", "<\\/");

    let prev_week_iso = (selected_date - Duration::days(7))
        .format("%Y-%m-%d")
        .to_string();
    let next_week_iso = (selected_date + Duration::days(7))
        .format("%Y-%m-%d")
        .to_string();
    let prev_week_url = build_query_url(Some(&prev_week_iso), None);
    let next_week_url = build_query_url(Some(&next_week_iso), None);

    let theme_css = build_guest_theme_css(&settings);
    let (guest_favicon_href, guest_favicon_type) = guest_favicon_link(&settings);
    let is_theme_centered = settings.layout_theme == "centered";
    let is_theme_sidebar = settings.layout_theme == "sidebar";
    let brand_display_name = if settings.brand_name.trim().is_empty() {
        "RustCal".to_string()
    } else {
        settings.brand_name.clone()
    };
    let brand_monogram = compute_monogram(&settings.brand_name, &settings.host_name);
    let logo_url = logo_asset_url(&settings.logo_data_uri).unwrap_or_default();
    let has_custom_logo = !logo_url.is_empty();
    let show_monogram = !has_custom_logo && settings.monogram_fallback;
    let public_domain = settings
        .public_base_url
        .trim_end_matches('/')
        .trim_start_matches("https://")
        .trim_start_matches("http://")
        .to_string();
    let avatar_url = avatar_url_from_hash(&settings.avatar_hash).unwrap_or_default();
    let show_back_to_directory =
        settings.root_mode != "redirect" && meeting.show_on_directory && burn_link.is_none();
    let directory_back_url = match q.tz.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(tz) => format!("/?tz={}", urlencoding::encode(tz)),
        None => "/".to_string(),
    };
    let topic_color = sanitize_topic_color(&meeting.topic_color);

    render_html(GuestBookingTemplate {
        asset_v: asset_version(),
        guest_favicon_href,
        guest_favicon_type,
        theme_css,
        is_theme_centered,
        is_theme_sidebar,
        surface_tone: settings.surface_tone,
        brand_display_name,
        public_domain,
        has_custom_logo,
        logo_data_uri: logo_url,
        show_monogram,
        brand_monogram,
        hide_powered_by: settings.hide_powered_by,
        meeting_slug: meeting.slug.clone(),
        meeting_title: meeting.title,
        topic_color,
        duration_minutes: meeting.duration_minutes,
        location_label: meeting.location_label,
        meeting_description: meeting.description,
        host_name: settings.host_name,
        host_initial,
        host_headline: settings.host_headline,
        avatar_url,
        show_back_to_directory,
        directory_back_url,
        guest_timezone: guest_tz_name.clone(),
        timezones: build_tz_options(&guest_tz_name),
        initial_tz_compare,
        month_label: month_first.format("%B %Y").to_string(),
        prev_month_url: build_query_url(None, Some((py, pm))),
        next_month_url: build_query_url(None, Some((ny, nm))),
        prev_week_url,
        next_week_url,
        calendar_cells,
        week_cells,
        selected_date_label: selected_date.format("%A, %b %d").to_string(),
        slots_count: slots.len(),
        slots,
        selected_slot_rfc,
        month_slots_json,
        has_burn_link: burn_link.is_some(),
        burn_token: burn_link
            .as_ref()
            .map(|b| b.token.clone())
            .unwrap_or_default(),
        burn_token_short: burn_link
            .as_ref()
            .map(|b| b.token.chars().take(4).collect())
            .unwrap_or_default(),
        burn_guest_name: burn_link
            .as_ref()
            .map(|b| b.guest_name.clone())
            .unwrap_or_default(),
        evening_override,
        is_reschedule: reschedule_booking.is_some(),
        reschedule_token: reschedule_booking
            .as_ref()
            .map(|b| b.manage_token.clone())
            .unwrap_or_default(),
        reschedule_ref: reschedule_booking
            .as_ref()
            .map(|b| b.reference.clone())
            .unwrap_or_default(),
        prefill_name,
        prefill_email,
        error: q.err.unwrap_or_default(),
    })
}

#[derive(Deserialize)]
struct BookForm {
    slot: String,
    guest_timezone: String,
    #[serde(default)]
    burn_token: String,
    #[serde(default)]
    reschedule_token: String,
    #[serde(default)]
    guest_name: String,
    #[serde(default)]
    guest_email: String,
    #[serde(default)]
    topic: String,
}

async fn guest_book_submit(
    State(state): State<AppState>,
    Path(slug): Path<String>,
    Form(form): Form<BookForm>,
) -> Response {
    ensure_external_busy_fresh(&state, std::time::Duration::ZERO).await;

    let start_utc = match DateTime::parse_from_rfc3339(form.slot.trim()) {
        Ok(dt) => dt.with_timezone(&Utc),
        Err(_) => {
            return Redirect::to(&format!("/{slug}?err=Invalid+time+slot")).into_response();
        }
    };

    let (settings, meeting) = {
        let db = match state.db.lock() {
            Ok(d) => d,
            Err(_) => return (StatusCode::INTERNAL_SERVER_ERROR, "DB lock").into_response(),
        };
        let settings = match db.get_settings() {
            Ok(s) => s,
            Err(_) => return (StatusCode::INTERNAL_SERVER_ERROR, "DB error").into_response(),
        };
        let Some(meeting) = db.get_meeting_type_by_slug(&slug).ok().flatten() else {
            return (StatusCode::NOT_FOUND, "Meeting type not found").into_response();
        };
        (settings, meeting)
    };

    let end_utc = start_utc + Duration::minutes(meeting.duration_minutes);

    // Handle reschedule flow
    if !form.reschedule_token.trim().is_empty() {
        let updated = {
            let mut db = match state.db.lock() {
                Ok(d) => d,
                Err(_) => return (StatusCode::INTERNAL_SERVER_ERROR, "DB lock").into_response(),
            };
            let Some(existing) = db
                .get_booking_by_manage_token(form.reschedule_token.trim())
                .ok()
                .flatten()
            else {
                return (StatusCode::NOT_FOUND, "Booking not found").into_response();
            };
            db.reschedule_booking_atomic(existing.id, start_utc, end_utc, settings.buffer_minutes)
        };

        return match updated {
            Ok(booking) => {
                let manage = booking.manage_token.clone();
                tokio::spawn(dispatch_notifications(
                    state.clone(),
                    settings,
                    booking,
                    meeting,
                    NotificationKind::Rescheduled,
                ));
                Redirect::to(&format!("/b/{manage}")).into_response()
            }
            Err(err) => Redirect::to(&format!(
                "/{slug}?reschedule={}&err={}",
                form.reschedule_token,
                urlencoding::encode(&err.to_string())
            ))
            .into_response(),
        };
    }

    if form.guest_name.trim().is_empty() || !form.guest_email.contains('@') {
        return Redirect::to(&format!(
            "/{slug}?err=Please+enter+a+valid+name+and+email"
        ))
        .into_response();
    }

    let provisioned = provision_meeting(
        &state,
        &settings,
        &meeting,
        &form.guest_name,
        &form.guest_email,
        &form.topic,
        start_utc,
        end_utc,
    )
    .await;

    let burn_opt = if form.burn_token.trim().is_empty() {
        None
    } else {
        Some(form.burn_token.trim().to_string())
    };

    let created = {
        let mut db = match state.db.lock() {
            Ok(d) => d,
            Err(_) => return (StatusCode::INTERNAL_SERVER_ERROR, "DB lock").into_response(),
        };
        db.create_booking_atomic(
            NewBookingRequest {
                meeting_slug: meeting.slug.clone(),
                guest_name: form.guest_name,
                guest_email: form.guest_email,
                guest_timezone: form.guest_timezone,
                topic: form.topic,
                start_utc,
                end_utc,
                video_url: provisioned.video_url,
                sync_adapter: provisioned.sync_adapter,
                google_event_id: provisioned.google_event_id,
                burn_link_token: burn_opt,
            },
            settings.buffer_minutes,
            settings.daily_cap,
        )
    };

    match created {
        Ok(booking) => {
            let manage = booking.manage_token.clone();
            tokio::spawn(dispatch_notifications(
                state.clone(),
                settings,
                booking,
                meeting,
                NotificationKind::Booked,
            ));
            Redirect::to(&format!("/b/{manage}")).into_response()
        }
        Err(BookingError::BurnLinkAlreadyUsed(existing_manage)) if !existing_manage.is_empty() => {
            Redirect::to(&format!("/b/{existing_manage}")).into_response()
        }
        Err(err) => Redirect::to(&format!(
            "/{slug}?err={}",
            urlencoding::encode(&err.to_string())
        ))
        .into_response(),
    }
}

#[derive(Template)]
#[template(path = "booking_confirmed.html")]
struct BookingConfirmedTemplate {
    asset_v: &'static str,
    guest_favicon_href: String,
    guest_favicon_type: &'static str,
    theme_css: String,
    surface_tone: String,
    brand_display_name: String,
    has_custom_logo: bool,
    logo_data_uri: String,
    show_monogram: bool,
    brand_monogram: String,
    hide_powered_by: bool,
    meeting_slug: String,
    meeting_title: String,
    duration_minutes: i64,
    reference: String,
    manage_token: String,
    formatted_time: String,
    host_name: String,
    guest_name: String,
    guest_timezone: String,
    video_url: String,
    google_cal_url: String,
    is_cancelled: bool,
    from_burn_link: bool,
}

async fn booking_confirmed_page(
    State(state): State<AppState>,
    Path(manage_token): Path<String>,
) -> Response {
    let (settings, booking, meeting) = {
        let db = match state.db.lock() {
            Ok(d) => d,
            Err(_) => return (StatusCode::INTERNAL_SERVER_ERROR, "DB lock").into_response(),
        };
        let settings = match db.get_settings() {
            Ok(s) => s,
            Err(_) => return (StatusCode::INTERNAL_SERVER_ERROR, "DB error").into_response(),
        };
        let Some(booking) = db
            .get_booking_by_manage_token(&manage_token)
            .ok()
            .flatten()
        else {
            return (StatusCode::NOT_FOUND, "Booking not found").into_response();
        };
        let meeting = db
            .get_meeting_type_by_slug(&booking.meeting_slug)
            .ok()
            .flatten()
            .unwrap_or(crate::db::MeetingType {
                id: 0,
                slug: booking.meeting_slug.clone(),
                title: "Scheduled Meeting".to_string(),
                duration_minutes: (booking.end_utc - booking.start_utc).num_minutes(),
                description: String::new(),
                location_label: String::new(),
                active: true,
                topic_color: "#F97316".to_string(),
                show_on_directory: true,
            });
        (settings, booking, meeting)
    };

    let tz = parse_tz(&booking.guest_timezone);
    let formatted_time = format!(
        "{} · {} – {} {}",
        booking
            .start_utc
            .with_timezone(&tz)
            .format("%A, %b %d, %Y"),
        booking.start_utc.with_timezone(&tz).format("%H:%M"),
        booking.end_utc.with_timezone(&tz).format("%H:%M"),
        booking.guest_timezone
    );
    let google_cal_url = google_calendar_template_url(&booking, &meeting, &settings);
    let theme_css = build_guest_theme_css(&settings);
    let (guest_favicon_href, guest_favicon_type) = guest_favicon_link(&settings);
    let brand_display_name = if settings.brand_name.trim().is_empty() {
        "RustCal".to_string()
    } else {
        settings.brand_name.clone()
    };
    let brand_monogram = compute_monogram(&settings.brand_name, &settings.host_name);
    let logo_url = logo_asset_url(&settings.logo_data_uri).unwrap_or_default();
    let has_custom_logo = !logo_url.is_empty();
    let show_monogram = !has_custom_logo && settings.monogram_fallback;

    render_html(BookingConfirmedTemplate {
        asset_v: asset_version(),
        guest_favicon_href,
        guest_favicon_type,
        theme_css,
        surface_tone: settings.surface_tone,
        brand_display_name,
        has_custom_logo,
        logo_data_uri: logo_url,
        show_monogram,
        brand_monogram,
        hide_powered_by: settings.hide_powered_by,
        meeting_slug: meeting.slug,
        meeting_title: meeting.title,
        duration_minutes: meeting.duration_minutes,
        reference: booking.reference,
        manage_token: booking.manage_token,
        formatted_time,
        host_name: settings.host_name,
        guest_name: booking.guest_name,
        guest_timezone: booking.guest_timezone,
        video_url: booking.video_url,
        google_cal_url,
        is_cancelled: booking.status == "cancelled",
        from_burn_link: booking.burn_link_token.is_some(),
    })
}

async fn booking_download_ics(
    State(state): State<AppState>,
    Path(manage_token): Path<String>,
) -> Response {
    let (settings, booking, meeting) = {
        let db = match state.db.lock() {
            Ok(d) => d,
            Err(_) => return (StatusCode::INTERNAL_SERVER_ERROR, "DB lock").into_response(),
        };
        let settings = match db.get_settings() {
            Ok(s) => s,
            Err(_) => return (StatusCode::INTERNAL_SERVER_ERROR, "DB error").into_response(),
        };
        let Some(booking) = db
            .get_booking_by_manage_token(&manage_token)
            .ok()
            .flatten()
        else {
            return (StatusCode::NOT_FOUND, "Booking not found").into_response();
        };
        let meeting = db
            .get_meeting_type_by_slug(&booking.meeting_slug)
            .ok()
            .flatten()
            .unwrap_or(crate::db::MeetingType {
                id: 0,
                slug: booking.meeting_slug.clone(),
                title: "Meeting".to_string(),
                duration_minutes: 30,
                description: String::new(),
                location_label: String::new(),
                active: true,
                topic_color: "#F97316".to_string(),
                show_on_directory: true,
            });
        (settings, booking, meeting)
    };

    let ics = generate_booking_ics(&booking, &meeting, &settings, booking.status == "cancelled");
    (
        [
            (CONTENT_TYPE, "text/calendar; charset=utf-8"),
            (
                CONTENT_DISPOSITION,
                "attachment; filename=\"rustcal-invite.ics\"",
            ),
        ],
        ics,
    )
        .into_response()
}

async fn booking_cancel_guest(
    State(state): State<AppState>,
    Path(manage_token): Path<String>,
) -> Response {
    let res = {
        let db = match state.db.lock() {
            Ok(d) => d,
            Err(_) => return (StatusCode::INTERNAL_SERVER_ERROR, "DB lock").into_response(),
        };
        let settings = db.get_settings().ok();
        let booking = db.cancel_booking_by_manage_token(&manage_token).ok().flatten();
        let meeting = booking.as_ref().and_then(|b| {
            db.get_meeting_type_by_slug(&b.meeting_slug).ok().flatten()
        });
        (settings, booking, meeting)
    };

    if let (Some(settings), Some(booking), Some(meeting)) = res {
        tokio::spawn(dispatch_notifications(
            state.clone(),
            settings,
            booking,
            meeting,
            NotificationKind::Cancelled,
        ));
    }
    Redirect::to(&format!("/b/{manage_token}")).into_response()
}

// ---------- Admin Screens ----------

#[derive(Deserialize, Default)]
struct AdminFlashQuery {
    flash: Option<String>,
    err: Option<String>,
    copy: Option<String>,
    new_token: Option<String>,
    edit_mt: Option<i64>,
    new_mt: Option<String>,
    tab: Option<String>,
    stage: Option<String>,
}

struct BurnLinkVm {
    full_url: String,
    guest_name: String,
    evening_override: bool,
    is_booked: bool,
    booked_label: String,
}

struct AgendaBookingVm {
    id: i64,
    meeting_slug: String,
    meeting_title: String,
    duration_minutes: i64,
    manage_token: String,
    guest_name: String,
    guest_email: String,
    topic: String,
    time_label: String,
    video_url: String,
    is_personal_invite: bool,
}

struct MeetingTypeOptionVm {
    slug: String,
    title: String,
    duration_minutes: i64,
}

struct TopicColorPresetVm {
    hex: &'static str,
    label: &'static str,
}

struct MeetingTypeRowVm {
    id: i64,
    slug: String,
    title: String,
    duration_minutes: i64,
    duration_label: String,
    location_label: String,
    description: String,
    active: bool,
    topic_color: String,
    show_on_directory: bool,
    full_url: String,
}

#[derive(Template)]
#[template(path = "admin_bookings.html")]
struct AdminBookingsTemplate {
    asset_v: &'static str,
    host_label: String,
    flash: String,
    flash_error: String,
    flash_copy_url: String,
    public_booking_url: String,
    show_new_mt: bool,
    editing_id: i64,
    topic_color_presets: Vec<TopicColorPresetVm>,
    next_default_topic_color: String,
    total_upcoming: usize,
    today_header: String,
    today_count_label: String,
    upcoming_count_label: String,
    today_bookings: Vec<AgendaBookingVm>,
    upcoming_bookings: Vec<AgendaBookingVm>,
    meeting_types: Vec<MeetingTypeOptionVm>,
    all_meeting_types: Vec<MeetingTypeRowVm>,
    burn_links: Vec<BurnLinkVm>,
}

async fn admin_bookings_page(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<AdminFlashQuery>,
) -> Response {
    if !is_authenticated(&state, &headers) {
        return Redirect::to("/admin/login").into_response();
    }

    let (settings, mts, all_mts, links, bookings) = {
        let db = match state.db.lock() {
            Ok(d) => d,
            Err(_) => return (StatusCode::INTERNAL_SERVER_ERROR, "DB lock").into_response(),
        };
        (
            db.get_settings().expect("settings"),
            db.list_meeting_types().unwrap_or_default(),
            db.list_all_meeting_types().unwrap_or_default(),
            db.list_burn_links(8).unwrap_or_default(),
            db.list_bookings(false, 50).unwrap_or_default(),
        )
    };

    let host_tz = parse_tz(&settings.host_timezone);
    let now = Utc::now();
    let today_local = now.with_timezone(&host_tz).date_naive();
    let base = settings.public_base_url.trim_end_matches('/');
    let host_domain = base
        .trim_start_matches("https://")
        .trim_start_matches("http://");

    let mt_lookup: std::collections::HashMap<String, (String, i64)> = all_mts
        .iter()
        .map(|m| (m.slug.clone(), (m.title.clone(), m.duration_minutes)))
        .collect();

    let booking_dates_by_id: std::collections::HashMap<i64, String> = bookings
        .iter()
        .map(|b| {
            (
                b.id,
                b.start_utc
                    .with_timezone(&host_tz)
                    .format("Booked %b %-d")
                    .to_string(),
            )
        })
        .collect();

    let burn_links = links
        .into_iter()
        .map(|l| {
            let is_booked = l.status == "burned";
            let booked_label = l
                .booking_id
                .and_then(|bid| booking_dates_by_id.get(&bid).cloned())
                .unwrap_or_else(|| "Booked".to_string());
            BurnLinkVm {
                full_url: format!("{base}/{}?t={}", l.meeting_slug, l.token),
                guest_name: l.guest_name,
                evening_override: l.evening_override,
                is_booked,
                booked_label,
            }
        })
        .collect();

    let mut today_bookings = Vec::new();
    let mut upcoming_bookings = Vec::new();

    for b in bookings {
        if b.end_utc < now {
            continue;
        }
        let s = b.start_utc.with_timezone(&host_tz);
        let e = b.end_utc.with_timezone(&host_tz);
        let (meeting_title, duration_minutes) = mt_lookup
            .get(&b.meeting_slug)
            .cloned()
            .unwrap_or_else(|| {
                (
                    format!("/{}", b.meeting_slug),
                    (b.end_utc - b.start_utc).num_minutes().max(15),
                )
            });
        let is_today = s.date_naive() == today_local;
        let time_label = if is_today {
            format!("{} – {}", s.format("%H:%M"), e.format("%H:%M"))
        } else {
            format!(
                "{} · {} – {}",
                s.format("%a, %b %-d"),
                s.format("%H:%M"),
                e.format("%H:%M")
            )
        };
        let vm = AgendaBookingVm {
            id: b.id,
            meeting_slug: b.meeting_slug,
            meeting_title,
            duration_minutes,
            manage_token: b.manage_token,
            guest_name: b.guest_name,
            guest_email: b.guest_email,
            topic: b.topic,
            time_label,
            video_url: b.video_url,
            is_personal_invite: b.burn_link_token.is_some(),
        };
        if is_today {
            today_bookings.push(vm);
        } else {
            upcoming_bookings.push(vm);
        }
    }

    let total_upcoming = today_bookings.len() + upcoming_bookings.len();
    let today_count_label = if today_bookings.len() == 1 {
        "1 call".to_string()
    } else {
        format!("{} calls", today_bookings.len())
    };
    let upcoming_count_label = if upcoming_bookings.len() == 1 {
        "1 call".to_string()
    } else {
        format!("{} calls", upcoming_bookings.len())
    };
    let today_header = format!("Today · {}", today_local.format("%a, %b %-d"));

    let meeting_types: Vec<MeetingTypeOptionVm> = mts
        .into_iter()
        .map(|m| MeetingTypeOptionVm {
            slug: m.slug,
            title: m.title,
            duration_minutes: m.duration_minutes,
        })
        .collect();

    let all_meeting_types: Vec<MeetingTypeRowVm> = all_mts
        .into_iter()
        .map(|m| MeetingTypeRowVm {
            id: m.id,
            full_url: format!("{base}/{}", m.slug),
            slug: m.slug,
            title: m.title,
            duration_label: format_duration_label(m.duration_minutes),
            duration_minutes: m.duration_minutes,
            location_label: m.location_label,
            description: m.description,
            active: m.active,
            topic_color: sanitize_topic_color(&m.topic_color),
            show_on_directory: m.show_on_directory,
        })
        .collect();

    let default_slug = meeting_types
        .first()
        .map(|m| m.slug.clone())
        .unwrap_or_else(|| "30m".to_string());
    let public_booking_url = if settings.root_mode != "redirect" {
        format!("{base}/")
    } else {
        format!("{base}/{default_slug}")
    };
    let topic_color_presets: Vec<TopicColorPresetVm> = TOPIC_COLOR_PRESETS
        .iter()
        .map(|(hex, label)| TopicColorPresetVm { hex, label })
        .collect();
    let next_default_topic_color = TOPIC_COLOR_PRESETS
        [all_meeting_types.len() % TOPIC_COLOR_PRESETS.len()]
    .0
    .to_string();

    render_html(AdminBookingsTemplate {
        asset_v: asset_version(),
        host_label: format!("{} · {host_domain}", settings.host_name),
        flash: q.flash.unwrap_or_default(),
        flash_error: q.err.unwrap_or_default(),
        flash_copy_url: q.copy.unwrap_or_default(),
        public_booking_url,
        show_new_mt: q.new_mt.is_some(),
        editing_id: q.edit_mt.unwrap_or(0),
        topic_color_presets,
        next_default_topic_color,
        total_upcoming,
        today_header,
        today_count_label,
        upcoming_count_label,
        today_bookings,
        upcoming_bookings,
        meeting_types,
        all_meeting_types,
        burn_links,
    })
}

#[derive(Deserialize)]
struct PublicProfileForm {
    #[serde(default)]
    host_name: String,
    #[serde(default)]
    root_mode: String,
    #[serde(default)]
    host_headline: String,
    #[serde(default)]
    welcome_message: String,
    #[serde(default)]
    avatar_data_uri: String,
    #[serde(default)]
    avatar_filename: String,
    #[serde(default)]
    clear_avatar: String,
}

async fn admin_save_public_profile(
    State(state): State<AppState>,
    headers: HeaderMap,
    Form(form): Form<PublicProfileForm>,
) -> Response {
    if !is_authenticated(&state, &headers) {
        return Redirect::to("/admin/login").into_response();
    }
    let res = state
        .db
        .lock()
        .map_err(|_| "DB lock".to_string())
        .and_then(|db| {
            db.update_public_profile(PublicProfileUpdate {
                host_name: &form.host_name,
                root_mode: &form.root_mode,
                host_headline: &form.host_headline,
                welcome_message: &form.welcome_message,
                avatar_data_uri: &form.avatar_data_uri,
                avatar_filename: &form.avatar_filename,
                clear_avatar: form.clear_avatar.trim() == "1",
            })
        });

    match res {
        Ok(()) => {
            if let Ok(mut guard) = state.avatar_cache.lock() {
                *guard = None;
            }
            Redirect::to("/admin/appearance?flash=Public+profile+and+home+page+updated.")
                .into_response()
        }
        Err(err) => Redirect::to(&format!(
            "/admin/appearance?err={}",
            urlencoding::encode(&err)
        ))
        .into_response(),
    }
}

#[derive(Deserialize)]
struct UpsertMeetingTypeForm {
    #[serde(default)]
    id: Option<i64>,
    slug: String,
    title: String,
    duration_minutes: i64,
    #[serde(default)]
    location_label: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    topic_color: String,
    show_on_directory: Option<String>,
}

async fn admin_upsert_meeting_type(
    State(state): State<AppState>,
    headers: HeaderMap,
    Form(form): Form<UpsertMeetingTypeForm>,
) -> Response {
    if !is_authenticated(&state, &headers) {
        return Redirect::to("/admin/login").into_response();
    }
    let editing_id = form.id.filter(|&v| v > 0);
    let show_on_directory = form.show_on_directory.is_some();
    let res = {
        let mut db = match state.db.lock() {
            Ok(d) => d,
            Err(_) => return (StatusCode::INTERNAL_SERVER_ERROR, "DB lock").into_response(),
        };
        let settings = db.get_settings().expect("settings");
        let saved = match editing_id {
            Some(id) => db.update_meeting_type_by_id_full(
                id,
                &form.slug,
                &form.title,
                form.duration_minutes,
                &form.location_label,
                &form.description,
                &form.topic_color,
                show_on_directory,
            ),
            None => db.upsert_meeting_type_full(
                &form.slug,
                &form.title,
                form.duration_minutes,
                &form.location_label,
                &form.description,
                &form.topic_color,
                show_on_directory,
            ),
        };
        saved.map(|mt| {
            let url = format!(
                "{}/{}",
                settings.public_base_url.trim_end_matches('/'),
                mt.slug
            );
            (mt, url)
        })
    };

    match res {
        Ok((mt, url)) => Redirect::to(&format!(
            "/admin?flash={}&copy={}",
            urlencoding::encode(&format!(
                "Meeting type '/{}' ({} min) saved.",
                mt.slug, mt.duration_minutes
            )),
            urlencoding::encode(&url)
        ))
        .into_response(),
        Err(err) => {
            let edit_suffix = editing_id
                .map(|id| format!("&edit_mt={id}"))
                .unwrap_or_default();
            Redirect::to(&format!(
                "/admin?err={}{edit_suffix}",
                urlencoding::encode(&err)
            ))
            .into_response()
        }
    }
}

async fn admin_toggle_meeting_type(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Response {
    if !is_authenticated(&state, &headers) {
        return Redirect::to("/admin/login").into_response();
    }
    let res = state
        .db
        .lock()
        .map_err(|_| "DB lock".to_string())
        .and_then(|db| db.toggle_meeting_type(id));
    match res {
        Ok(()) => Redirect::to("/admin?flash=Meeting+type+status+updated.").into_response(),
        Err(err) => Redirect::to(&format!("/admin?err={}", urlencoding::encode(&err)))
            .into_response(),
    }
}

async fn admin_delete_meeting_type(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Response {
    if !is_authenticated(&state, &headers) {
        return Redirect::to("/admin/login").into_response();
    }
    let res = state
        .db
        .lock()
        .map_err(|_| "DB lock".to_string())
        .and_then(|db| db.delete_meeting_type(id));
    match res {
        Ok(()) => Redirect::to("/admin?flash=Meeting+type+deleted.").into_response(),
        Err(err) => Redirect::to(&format!("/admin?err={}", urlencoding::encode(&err)))
            .into_response(),
    }
}

#[derive(Deserialize)]
struct CreateBurnLinkForm {
    guest_name: String,
    meeting_slug: String,
    evening_override: Option<String>,
}

async fn admin_create_burn_link(
    State(state): State<AppState>,
    headers: HeaderMap,
    Form(form): Form<CreateBurnLinkForm>,
) -> Response {
    if !is_authenticated(&state, &headers) {
        return Redirect::to("/admin/login").into_response();
    }
    let evening = form.evening_override.is_some();
    let res = {
        let db = match state.db.lock() {
            Ok(d) => d,
            Err(_) => return (StatusCode::INTERNAL_SERVER_ERROR, "DB lock").into_response(),
        };
        let settings = db.get_settings().expect("settings");
        db.create_burn_link(&form.meeting_slug, &form.guest_name, evening)
            .map(|l| {
                format!(
                    "{}/{}?t={}",
                    settings.public_base_url.trim_end_matches('/'),
                    l.meeting_slug,
                    l.token
                )
            })
    };

    match res {
        Ok(url) => Redirect::to(&format!(
            "/admin?flash={}&copy={}",
            urlencoding::encode("Personal invite link created and ready to share."),
            urlencoding::encode(&url)
        ))
        .into_response(),
        Err(e) => Redirect::to(&format!(
            "/admin?flash={}",
            urlencoding::encode(&format!("Error: {e}"))
        ))
        .into_response(),
    }
}

async fn admin_cancel_booking(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Response {
    if !is_authenticated(&state, &headers) {
        return Redirect::to("/admin/login").into_response();
    }
    let res = {
        let db = match state.db.lock() {
            Ok(d) => d,
            Err(_) => return (StatusCode::INTERNAL_SERVER_ERROR, "DB lock").into_response(),
        };
        let settings = db.get_settings().ok();
        let booking = db.cancel_booking_by_id(id).ok().flatten();
        let meeting = booking
            .as_ref()
            .and_then(|b| db.get_meeting_type_by_slug(&b.meeting_slug).ok().flatten());
        (settings, booking, meeting)
    };
    if let (Some(settings), Some(booking), Some(meeting)) = res {
        tokio::spawn(dispatch_notifications(
            state.clone(),
            settings,
            booking,
            meeting,
            NotificationKind::Cancelled,
        ));
    }
    Redirect::to("/admin?flash=Booking+cancelled+and+slot+released.").into_response()
}

struct DayRuleVm {
    weekday: u8,
    label: &'static str,
    enabled: bool,
    start_time: String,
    end_time: String,
}

struct FocusBlockVm {
    id: i64,
    title: String,
    window_label: String,
}

struct SelectOptionVm {
    value: i64,
    label: String,
    selected: bool,
}

fn build_buffer_options(current: i64) -> Vec<SelectOptionVm> {
    let mut vals = vec![0, 5, 10, 15, 20, 30, 45, 60];
    if !vals.contains(&current) {
        vals.push(current);
        vals.sort_unstable();
    }
    vals.into_iter()
        .map(|v| SelectOptionVm {
            value: v,
            label: if v == 0 {
                "No buffer (0 min)".to_string()
            } else {
                format!("{v} min")
            },
            selected: v == current,
        })
        .collect()
}

fn build_cap_options(current: i64) -> Vec<SelectOptionVm> {
    let mut vals = vec![1, 2, 3, 4, 5, 6, 8, 10, 15, 50];
    if !vals.contains(&current) {
        vals.push(current);
        vals.sort_unstable();
    }
    vals.into_iter()
        .map(|v| SelectOptionVm {
            value: v,
            label: if v >= 50 {
                "Unlimited (50/day)".to_string()
            } else if v == 1 {
                "1 meeting".to_string()
            } else {
                format!("{v} meetings")
            },
            selected: v == current,
        })
        .collect()
}

struct CalendarSourceVm {
    id: i64,
    badge_code: String,
    label: String,
    is_google: bool,
    is_write_target: bool,
    check_conflicts: bool,
    meta_line: String,
    last_error: String,
}

#[derive(Template)]
#[template(path = "admin_calendars.html")]
struct AdminCalendarsTemplate {
    asset_v: &'static str,
    host_label: String,
    host_email: String,
    effective_email: String,
    host_timezone: String,
    timezones: Vec<TzOptionVm>,
    public_domain: String,
    flash: String,
    flash_error: String,
    open_stage: String,
    open_oauth_details: bool,
    schedule_tab: String,
    // Stage 1: Multi-Calendar Busy Sync (up to 5)
    sources: Vec<CalendarSourceVm>,
    sources_count: usize,
    active_sources_count: usize,
    remaining_slots: usize,
    can_add_more: bool,
    total_busy_events: i64,
    write_target_email: String,
    has_write_target: bool,
    has_unsynced: bool,
    unsynced_count: usize,
    google_creds_saved: bool,
    google_client_id: String,
    has_google_secret: bool,
    google_calendar_id: String,
    agent_oauth_prompt: String,
    // Stage 2: Video
    video_stage_title: String,
    video_stage_summary: String,
    video_is_google_meet: bool,
    video_is_jitsi: bool,
    video_is_static: bool,
    can_use_google_meet: bool,
    static_video_url: String,
    // Stage 3: Delivery (Invites + Alerts)
    delivery_stage_badge: String,
    delivery_stage_active: bool,
    delivery_stage_summary: String,
    google_invites_active: bool,
    write_target_has_gmail: bool,
    needs_gmail_reconnect: bool,
    has_resend_key: bool,
    has_smtp_url: bool,
    email_status_label: String,
    email_configured: bool,
    smtp_from: String,
    has_telegram_token: bool,
    telegram_chat_id: String,
    telegram_enabled: bool,
    telegram_active: bool,
    telegram_status_text: String,
    agent_telegram_prompt: String,
    // Workspace: Working Hours + Date Overrides
    buffer_options: Vec<SelectOptionVm>,
    cap_options: Vec<SelectOptionVm>,
    days: Vec<DayRuleVm>,
    overrides: Vec<FocusBlockVm>,
    overrides_count: usize,
    default_override_date: String,
}

fn shorten_ics_display(url: &str) -> String {
    if let Ok(parsed) = reqwest::Url::parse(url.trim()) {
        let host = parsed.host_str().unwrap_or("ics");
        let path = parsed.path();
        if path.len() > 22 {
            return format!("{host}/...ics");
        }
        return format!("{host}{path}");
    }
    url.chars().take(36).collect()
}

async fn admin_calendars_page(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<AdminFlashQuery>,
) -> Response {
    if !is_authenticated(&state, &headers) {
        return Redirect::to("/admin/login").into_response();
    }
    let now = Utc::now();
    let (settings, rules, unsynced_count, raw_sources, focus_blocks) = {
        let db = match state.db.lock() {
            Ok(d) => d,
            Err(_) => return (StatusCode::INTERNAL_SERVER_ERROR, "DB lock").into_response(),
        };
        (
            db.get_settings().expect("settings"),
            db.list_availability_rules().unwrap_or_default(),
            db.list_unsynced_upcoming_bookings()
                .map(|v| v.len())
                .unwrap_or(0),
            db.list_calendar_sources().unwrap_or_default(),
            db.list_focus_blocks(now - Duration::hours(1))
                .unwrap_or_default(),
        )
    };

    let labels = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
    let days: Vec<DayRuleVm> = (0u8..7)
        .map(|w| {
            let r = rules.iter().find(|r| r.weekday == w);
            DayRuleVm {
                weekday: w,
                label: labels[w as usize],
                enabled: r.map(|x| x.enabled).unwrap_or(false),
                start_time: r
                    .map(|x| x.start_time.clone())
                    .unwrap_or_else(|| "09:30".to_string()),
                end_time: r
                    .map(|x| x.end_time.clone())
                    .unwrap_or_else(|| "18:00".to_string()),
            }
        })
        .collect();

    let host_tz = parse_tz(&settings.host_timezone);
    let overrides: Vec<FocusBlockVm> = focus_blocks
        .into_iter()
        .map(|b| {
            let s_loc = b.start_utc.with_timezone(&host_tz);
            let e_loc = b.end_utc.with_timezone(&host_tz);
            let window_label = if s_loc.date_naive() == e_loc.date_naive() {
                format!(
                    "{} · {} – {}",
                    s_loc.format("%a, %b %d %Y"),
                    s_loc.format("%H:%M"),
                    e_loc.format("%H:%M")
                )
            } else {
                format!(
                    "{} {} – {} {}",
                    s_loc.format("%b %d"),
                    s_loc.format("%H:%M"),
                    e_loc.format("%b %d"),
                    e_loc.format("%H:%M")
                )
            };
            FocusBlockVm {
                id: b.id,
                title: if b.title.trim().is_empty() {
                    "Blocked time".to_string()
                } else {
                    b.title
                },
                window_label,
            }
        })
        .collect();
    let overrides_count = overrides.len();
    let default_override_date = now
        .with_timezone(&host_tz)
        .date_naive()
        .format("%Y-%m-%d")
        .to_string();

    let mut google_idx = 0usize;
    let mut active_sources_count = 0usize;
    let mut total_busy_events = 0i64;
    let mut write_target_email = String::new();
    let mut write_target_has_gmail = false;

    let sources: Vec<CalendarSourceVm> = raw_sources
        .into_iter()
        .map(|src| {
            let is_google = src.kind == "google_oauth";
            let badge_code = if is_google {
                google_idx += 1;
                format!("G{google_idx}")
            } else {
                "ICS".to_string()
            };
            if src.check_conflicts {
                active_sources_count += 1;
                total_busy_events += src.cached_count;
            }
            if is_google && src.is_write_target {
                write_target_email = src.account_email.clone();
                write_target_has_gmail = src.has_gmail_send();
            }
            let meta_line = if is_google {
                let acct = if src.account_email.is_empty() {
                    "Google Account".to_string()
                } else {
                    src.account_email.clone()
                };
                format!("{acct} · Google OAuth · {} busy", src.cached_count)
            } else {
                format!(
                    "{} · iCal .ics · {} busy · Recurring",
                    shorten_ics_display(&src.ics_url),
                    src.cached_count
                )
            };
            CalendarSourceVm {
                id: src.id,
                badge_code,
                label: src.label,
                is_google,
                is_write_target: is_google && src.is_write_target,
                check_conflicts: src.check_conflicts,
                meta_line,
                last_error: src.last_error,
            }
        })
        .collect();

    let sources_count = sources.len();
    let remaining_slots = MAX_CALENDAR_SOURCES.saturating_sub(sources_count);
    let has_write_target = !write_target_email.is_empty()
        || sources.iter().any(|s| s.is_google && s.is_write_target);

    let can_use_google_meet = has_write_target && settings.google_write_sync;
    let video_is_google_meet = can_use_google_meet && settings.google_auto_meet;
    let video_is_static = !video_is_google_meet
        && settings.simple_video_mode == "static"
        && !settings.static_video_url.trim().is_empty();
    let video_is_jitsi = !video_is_google_meet && !video_is_static;

    let (video_stage_title, video_stage_summary) = if video_is_google_meet {
        (
            "Auto Google Meet".to_string(),
            "Unique Meet link created on write target per booking".to_string(),
        )
    } else if video_is_static {
        (
            "Custom Video URL".to_string(),
            settings.static_video_url.clone(),
        )
    } else {
        (
            "Auto-Jitsi Room".to_string(),
            "Unique meet.jit.si room generated per booking (0 setup)".to_string(),
        )
    };

    let base = settings.public_base_url.trim_end_matches('/');
    let public_domain = base
        .trim_start_matches("https://")
        .trim_start_matches("http://")
        .to_string();
    let callback_url = format!("{base}/admin/google/callback");
    let agent_oauth_prompt = format!(
        "Help me set up Google Calendar & Gmail OAuth for my self-hosted RustCal at {base}.\n\
         1. Enable Google Calendar API and Gmail API in Google Cloud.\n\
         2. Create an OAuth 2.0 Web Client with Authorized Redirect URI: {callback_url}\n\
         3. Add scopes: calendar.events, calendar.readonly, gmail.send, userinfo.email (and add my email as test user if in Testing mode).\n\
         4. Give me the Client ID and Client Secret so I can paste them at {base}/admin/calendars?stage=sync-google and connect my Google accounts."
    );
    let agent_telegram_prompt = format!(
        "Help me set up instant Telegram booking notifications for my self-hosted RustCal at {base}.\n\
         1. Walk me through creating a bot in @BotFather (/newbot, e.g. \"RustCal Alerts\"), ask me to paste the Bot Token here, and ask me to open the new bot in Telegram and tap Start (/start) once.\n\
         2. Call https://api.telegram.org/bot<TOKEN>/getUpdates to automatically extract my numeric chat_id, then send a test ping via sendMessage to confirm it delivers.\n\
         3. Give me the Bot Token and numeric Chat ID (or enter and save them at {base}/admin/calendars?stage=delivery) with Telegram notifications enabled."
    );

    let effective_email = if !settings.host_email.trim().is_empty() {
        settings.host_email.clone()
    } else if !write_target_email.trim().is_empty() {
        write_target_email.clone()
    } else if !settings.google_account_email.trim().is_empty() {
        settings.google_account_email.clone()
    } else {
        "not set".to_string()
    };

    let (email_configured, email_status_label) = if !settings.resend_api_key.is_empty() {
        (true, "Resend".to_string())
    } else if !settings.smtp_url.is_empty() {
        (true, "SMTP".to_string())
    } else {
        (false, "Not configured".to_string())
    };

    let google_invites_active = has_write_target && settings.google_write_sync;
    let owner_is_different_from_wt = !effective_email.trim().is_empty()
        && effective_email != "not set"
        && !write_target_email.trim().is_empty()
        && !effective_email.eq_ignore_ascii_case(&write_target_email);
    let owner_email_ready = email_configured
        || (google_invites_active && (write_target_has_gmail || owner_is_different_from_wt));
    let needs_gmail_reconnect = google_invites_active && !owner_email_ready;

    let delivery_stage_active = owner_email_ready;
    let delivery_stage_badge = if email_configured {
        "Active".to_string()
    } else if google_invites_active && write_target_has_gmail {
        "Google + Gmail".to_string()
    } else if google_invites_active && owner_is_different_from_wt {
        "Active".to_string()
    } else if needs_gmail_reconnect {
        "Guest only".to_string()
    } else {
        "Download .ics".to_string()
    };
    let delivery_stage_summary = if google_invites_active && email_configured {
        format!("Google Invites + {email_status_label} to guest & {effective_email}")
    } else if google_invites_active && write_target_has_gmail {
        format!("Google Invite to guest + Gmail alert to {effective_email}")
    } else if google_invites_active && owner_is_different_from_wt {
        format!("Google Invites to guest & {effective_email}")
    } else if needs_gmail_reconnect {
        format!("Google emails guest only · Enable Gmail or Resend/SMTP to alert {effective_email}")
    } else if email_configured {
        format!("{email_status_label} invites to guest & {effective_email}")
    } else {
        "Guests download a calendar invite on confirmation · Add email or Google".to_string()
    };

    let has_telegram_token = !settings.telegram_bot_token.trim().is_empty();
    let telegram_active = settings.telegram_enabled
        && has_telegram_token
        && !settings.telegram_chat_id.trim().is_empty();
    let telegram_status_text = if telegram_active {
        "Telegram: Active".to_string()
    } else if has_telegram_token && settings.telegram_chat_id.trim().is_empty() {
        "Telegram: Needs Chat ID".to_string()
    } else {
        "Telegram: Not configured".to_string()
    };

    let open_stage = match q.stage.as_deref() {
        Some("video") => "video".to_string(),
        Some("delivery") => "delivery".to_string(),
        _ => String::new(),
    };
    let open_oauth_details =
        q.stage.as_deref() == Some("sync-google") || q.tab.as_deref() == Some("google");
    let schedule_tab = if q.tab.as_deref() == Some("overrides") {
        "overrides".to_string()
    } else {
        "hours".to_string()
    };

    let host_tz_name = settings.host_timezone.clone();

    render_html(AdminCalendarsTemplate {
        asset_v: asset_version(),
        host_label: format_host_label(&settings),
        host_email: settings.host_email,
        effective_email,
        timezones: build_tz_options(&host_tz_name),
        host_timezone: host_tz_name,
        public_domain,
        flash: q.flash.unwrap_or_default(),
        flash_error: q.err.unwrap_or_default(),
        open_stage,
        open_oauth_details,
        schedule_tab,
        sources,
        sources_count,
        active_sources_count,
        remaining_slots,
        can_add_more: remaining_slots > 0,
        total_busy_events,
        write_target_email,
        has_write_target,
        has_unsynced: unsynced_count > 0,
        unsynced_count,
        google_creds_saved: !settings.google_client_id.is_empty()
            && !settings.google_client_secret.is_empty(),
        google_client_id: settings.google_client_id,
        has_google_secret: !settings.google_client_secret.is_empty(),
        google_calendar_id: settings.google_calendar_id,
        agent_oauth_prompt,
        video_stage_title,
        video_stage_summary,
        video_is_google_meet,
        video_is_jitsi,
        video_is_static,
        can_use_google_meet,
        static_video_url: settings.static_video_url,
        delivery_stage_badge,
        delivery_stage_active,
        delivery_stage_summary,
        google_invites_active,
        write_target_has_gmail,
        needs_gmail_reconnect,
        has_resend_key: !settings.resend_api_key.is_empty(),
        has_smtp_url: !settings.smtp_url.is_empty(),
        email_status_label,
        email_configured,
        smtp_from: settings.smtp_from,
        has_telegram_token,
        telegram_chat_id: settings.telegram_chat_id,
        telegram_enabled: settings.telegram_enabled,
        telegram_active,
        telegram_status_text,
        agent_telegram_prompt,
        buffer_options: build_buffer_options(settings.buffer_minutes),
        cap_options: build_cap_options(settings.daily_cap),
        days,
        overrides,
        overrides_count,
        default_override_date,
    })
}

async fn admin_refresh_all_calendars(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Response {
    if !is_authenticated(&state, &headers) {
        return Redirect::to("/admin/login").into_response();
    }
    match refresh_all_calendar_sources(&state).await {
        Ok((cal_count, event_count)) => Redirect::to(&format!(
            "/admin/calendars?flash={}",
            urlencoding::encode(&format!(
                "Synced {event_count} busy events across {cal_count} active calendar(s)."
            ))
        ))
        .into_response(),
        Err(err) => Redirect::to(&format!(
            "/admin/calendars?err={}",
            urlencoding::encode(&format!("Calendar refresh issue: {err}"))
        ))
        .into_response(),
    }
}

#[derive(Deserialize)]
struct AddIcsSourceForm {
    #[serde(default)]
    label: String,
    ics_url: String,
}

async fn admin_add_ics_source(
    State(state): State<AppState>,
    headers: HeaderMap,
    Form(form): Form<AddIcsSourceForm>,
) -> Response {
    if !is_authenticated(&state, &headers) {
        return Redirect::to("/admin/login").into_response();
    }
    let added = state
        .db
        .lock()
        .map_err(|_| "DB lock".to_string())
        .and_then(|db| db.add_ics_source(&form.label, &form.ics_url));

    let src = match added {
        Ok(s) => s,
        Err(err) => {
            return Redirect::to(&format!(
                "/admin/calendars?err={}",
                urlencoding::encode(&err)
            ))
            .into_response();
        }
    };

    if let Ok(mut guard) = state.last_external_sync.lock() {
        *guard = None;
    }

    match refresh_all_calendar_sources(&state).await {
        Ok((_, total)) => Redirect::to(&format!(
            "/admin/calendars?flash={}",
            urlencoding::encode(&format!(
                "Connected '{}' ({total} busy events synced).",
                src.label
            ))
        ))
        .into_response(),
        Err(err) => Redirect::to(&format!(
            "/admin/calendars?err={}",
            urlencoding::encode(&format!("Feed saved, but sync check failed: {err}"))
        ))
        .into_response(),
    }
}

async fn admin_toggle_calendar_source(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Response {
    if !is_authenticated(&state, &headers) {
        return Redirect::to("/admin/login").into_response();
    }
    let res = state
        .db
        .lock()
        .map_err(|_| "DB lock".to_string())
        .and_then(|db| db.toggle_calendar_source(id));
    match res {
        Ok(enabled) => Redirect::to(&format!(
            "/admin/calendars?flash={}",
            urlencoding::encode(if enabled {
                "Conflict checking enabled for calendar."
            } else {
                "Conflict checking paused for calendar."
            })
        ))
        .into_response(),
        Err(err) => Redirect::to(&format!(
            "/admin/calendars?err={}",
            urlencoding::encode(&err)
        ))
        .into_response(),
    }
}

async fn admin_set_write_target_calendar(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Response {
    if !is_authenticated(&state, &headers) {
        return Redirect::to("/admin/login").into_response();
    }
    let res = state
        .db
        .lock()
        .map_err(|_| "DB lock".to_string())
        .and_then(|db| db.set_write_target_calendar(id));
    match res {
        Ok(()) => Redirect::to(
            "/admin/calendars?flash=Primary+write+target+and+Auto+Meet+calendar+updated.",
        )
        .into_response(),
        Err(err) => Redirect::to(&format!(
            "/admin/calendars?err={}",
            urlencoding::encode(&err)
        ))
        .into_response(),
    }
}

async fn admin_delete_calendar_source(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Response {
    if !is_authenticated(&state, &headers) {
        return Redirect::to("/admin/login").into_response();
    }
    let res = state
        .db
        .lock()
        .map_err(|_| "DB lock".to_string())
        .and_then(|db| db.delete_calendar_source(id));
    match res {
        Ok(()) => Redirect::to("/admin/calendars?flash=Calendar+removed.").into_response(),
        Err(err) => Redirect::to(&format!(
            "/admin/calendars?err={}",
            urlencoding::encode(&err)
        ))
        .into_response(),
    }
}

#[derive(Deserialize)]
struct QuickConnectForm {
    #[serde(default)]
    ics_busy_url: String,
}

async fn admin_quick_connect_ics(
    State(state): State<AppState>,
    headers: HeaderMap,
    Form(form): Form<QuickConnectForm>,
) -> Response {
    if !is_authenticated(&state, &headers) {
        return Redirect::to("/admin/login").into_response();
    }
    let trimmed = form.ics_busy_url.trim();
    if trimmed.is_empty() {
        return Redirect::to(
            "/admin/calendars?flash=Calendar+feed+URL+is+empty.",
        )
        .into_response();
    }
    let added = state
        .db
        .lock()
        .map_err(|_| "DB lock".to_string())
        .and_then(|db| db.add_ics_source("", trimmed));
    if let Err(err) = added {
        return Redirect::to(&format!(
            "/admin/calendars?err={}",
            urlencoding::encode(&err)
        ))
        .into_response();
    }
    if let Ok(mut guard) = state.last_external_sync.lock() {
        *guard = None;
    }
    match refresh_all_calendar_sources(&state).await {
        Ok((_, count)) => Redirect::to(&format!(
            "/admin/calendars?flash={}",
            urlencoding::encode(&format!(
                "iCal connected! Synced {count} busy events."
            ))
        ))
        .into_response(),
        Err(err) => Redirect::to(&format!(
            "/admin/calendars?err={}",
            urlencoding::encode(&format!("Link saved, but sync check failed: {err}"))
        ))
        .into_response(),
    }
}

async fn admin_refresh_ics_busy(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if !is_authenticated(&state, &headers) {
        return Redirect::to("/admin/login").into_response();
    }
    match refresh_ics_busy_cache(&state).await {
        Ok(count) => Redirect::to(&format!(
            "/admin/calendars?flash={}",
            urlencoding::encode(&format!("Synced {count} busy events from your .ics feed."))
        ))
        .into_response(),
        Err(err) => Redirect::to(&format!(
            "/admin/calendars?err={}",
            urlencoding::encode(&format!("iCal busy sync failed: {err}"))
        ))
        .into_response(),
    }
}

async fn admin_activate_google_mode(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if !is_authenticated(&state, &headers) {
        return Redirect::to("/admin/login").into_response();
    }
    let connected = state
        .db
        .lock()
        .ok()
        .and_then(|db| db.get_settings().ok())
        .map(|s| !s.google_refresh_token.trim().is_empty())
        .unwrap_or(false);
    if !connected {
        return Redirect::to(
            "/admin/calendars?stage=sync-google&err=Connect+Google+OAuth+first.",
        )
        .into_response();
    }
    if let Ok(db) = state.db.lock() {
        let _ = db.set_calendar_mode("advanced");
    }
    if let Ok(mut guard) = state.last_external_sync.lock() {
        *guard = None;
    }
    let _ = refresh_google_busy_cache(&state).await;
    Redirect::to("/admin/calendars?flash=Switched+to+Google+Calendar+OAuth+mode.").into_response()
}

#[derive(Deserialize)]
struct VideoModeForm {
    #[serde(default)]
    video_provider: String,
    #[serde(default)]
    simple_video_mode: String,
    #[serde(default)]
    static_video_url: String,
}

async fn admin_save_video(
    State(state): State<AppState>,
    headers: HeaderMap,
    Form(form): Form<VideoModeForm>,
) -> Response {
    if !is_authenticated(&state, &headers) {
        return Redirect::to("/admin/login").into_response();
    }
    let provider = if !form.video_provider.trim().is_empty() {
        form.video_provider.trim()
    } else {
        form.simple_video_mode.trim()
    };
    if provider == "static" && form.static_video_url.trim().is_empty() {
        return Redirect::to(
            "/admin/calendars?stage=video&err=Enter+a+valid+meeting+URL+for+Custom+Video.",
        )
        .into_response();
    }
    if let Ok(db) = state.db.lock() {
        let _ = db.update_video_preference(provider, &form.static_video_url);
    }
    Redirect::to("/admin/calendars?flash=Video+conferencing+preference+updated.").into_response()
}

#[derive(Deserialize)]
struct NotificationsForm {
    #[serde(default)]
    host_email: String,
    #[serde(default)]
    resend_api_key: String,
    #[serde(default)]
    smtp_url: String,
    #[serde(default)]
    smtp_from: String,
    #[serde(default)]
    telegram_bot_token: String,
    #[serde(default)]
    telegram_chat_id: String,
    telegram_enabled: Option<String>,
}

async fn admin_save_notifications(
    State(state): State<AppState>,
    headers: HeaderMap,
    Form(form): Form<NotificationsForm>,
) -> Response {
    if !is_authenticated(&state, &headers) {
        return Redirect::to("/admin/login").into_response();
    }
    if let Ok(db) = state.db.lock() {
        let _ = db.update_notification_channels(
            &form.host_email,
            &form.resend_api_key,
            &form.smtp_url,
            &form.smtp_from,
            &form.telegram_bot_token,
            &form.telegram_chat_id,
            form.telegram_enabled.is_some(),
        );
    }
    Redirect::to("/admin/calendars?flash=Delivery+and+alert+settings+saved.").into_response()
}

async fn admin_test_telegram(
    State(state): State<AppState>,
    headers: HeaderMap,
    Form(form): Form<NotificationsForm>,
) -> Response {
    if !is_authenticated(&state, &headers) {
        return Redirect::to("/admin/login").into_response();
    }
    // Persist any entered token / chat ID first so testing works in 1 click without double-submitting
    if let Ok(db) = state.db.lock() {
        let current_from = db
            .get_settings()
            .map(|s| s.smtp_from)
            .unwrap_or_default();
        let smtp_from = if form.smtp_from.trim().is_empty() {
            current_from
        } else {
            form.smtp_from.clone()
        };
        let _ = db.update_notification_channels(
            &form.host_email,
            &form.resend_api_key,
            &form.smtp_url,
            &smtp_from,
            &form.telegram_bot_token,
            &form.telegram_chat_id,
            true,
        );
    }

    match verify_and_test_telegram(&state).await {
        Ok(chat_id) => Redirect::to(&format!(
            "/admin/calendars?stage=delivery&flash={}",
            urlencoding::encode(&format!(
                "Telegram test ping sent! Connected to chat ID {chat_id}."
            ))
        ))
        .into_response(),
        Err(err) => Redirect::to(&format!(
            "/admin/calendars?stage=delivery&err={}",
            urlencoding::encode(&err)
        ))
        .into_response(),
    }
}

async fn admin_test_email(
    State(state): State<AppState>,
    headers: HeaderMap,
    Form(form): Form<NotificationsForm>,
) -> Response {
    if !is_authenticated(&state, &headers) {
        return Redirect::to("/admin/login").into_response();
    }
    if let Ok(db) = state.db.lock() {
        let current = db.get_settings().ok();
        let smtp_from = if form.smtp_from.trim().is_empty() {
            current.as_ref().map(|s| s.smtp_from.clone()).unwrap_or_default()
        } else {
            form.smtp_from.clone()
        };
        let tg_enabled = form.telegram_enabled.is_some()
            || current.as_ref().map(|s| s.telegram_enabled).unwrap_or(false);
        let _ = db.update_notification_channels(
            &form.host_email,
            &form.resend_api_key,
            &form.smtp_url,
            &smtp_from,
            &form.telegram_bot_token,
            &form.telegram_chat_id,
            tg_enabled,
        );
    }

    match send_test_owner_email(&state).await {
        Ok(msg) => Redirect::to(&format!(
            "/admin/calendars?stage=delivery&flash={}",
            urlencoding::encode(&msg)
        ))
        .into_response(),
        Err(err) => Redirect::to(&format!(
            "/admin/calendars?stage=delivery&err={}",
            urlencoding::encode(&err)
        ))
        .into_response(),
    }
}

#[derive(Deserialize)]
struct SimpleModeForm {
    #[serde(default)]
    host_email: String,
    #[serde(default)]
    ics_busy_url: String,
    #[serde(default)]
    simple_video_mode: String,
    #[serde(default)]
    static_video_url: String,
    #[serde(default)]
    resend_api_key: String,
    #[serde(default)]
    smtp_url: String,
    #[serde(default)]
    smtp_from: String,
    #[serde(default)]
    telegram_bot_token: String,
    #[serde(default)]
    telegram_chat_id: String,
    telegram_enabled: Option<String>,
    activate: Option<String>,
}

async fn admin_save_simple(
    State(state): State<AppState>,
    headers: HeaderMap,
    Form(form): Form<SimpleModeForm>,
) -> Response {
    if !is_authenticated(&state, &headers) {
        return Redirect::to("/admin/login").into_response();
    }
    if let Ok(db) = state.db.lock() {
        let _ = db.update_simple_mode(
            &form.host_email,
            &form.ics_busy_url,
            &form.simple_video_mode,
            &form.static_video_url,
            &form.resend_api_key,
            &form.smtp_url,
            &form.smtp_from,
            &form.telegram_bot_token,
            &form.telegram_chat_id,
            form.telegram_enabled.is_some(),
            form.activate.is_some(),
        );
    }
    Redirect::to("/admin/calendars?flash=Calendar+settings+saved.+All+upcoming+meetings+preserved.")
        .into_response()
}

#[derive(Deserialize)]
struct AdvancedModeForm {
    #[serde(default)]
    google_client_id: String,
    #[serde(default)]
    google_client_secret: String,
    #[serde(default)]
    google_calendar_id: String,
    google_write_sync: Option<String>,
    google_auto_meet: Option<String>,
    activate: Option<String>,
}

async fn admin_save_advanced(
    State(state): State<AppState>,
    headers: HeaderMap,
    Form(form): Form<AdvancedModeForm>,
) -> Response {
    if !is_authenticated(&state, &headers) {
        return Redirect::to("/admin/login").into_response();
    }
    if let Ok(db) = state.db.lock() {
        let _ = db.update_advanced_mode(
            &form.google_client_id,
            &form.google_client_secret,
            &form.google_calendar_id,
            form.google_write_sync.is_some(),
            form.google_auto_meet.is_some(),
            form.activate.is_some(),
        );
    }
    Redirect::to("/admin/calendars?stage=sync-google&flash=Google+OAuth+credentials+saved.+Click+Sign+in+with+Google+to+connect.")
        .into_response()
}

async fn admin_google_connect(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if !is_authenticated(&state, &headers) {
        return Redirect::to("/admin/login").into_response();
    }
    let settings = match state.db.lock().ok().and_then(|db| db.get_settings().ok()) {
        Some(s) => s,
        None => return (StatusCode::INTERNAL_SERVER_ERROR, "DB error").into_response(),
    };
    if settings.google_client_id.is_empty() || settings.google_client_secret.is_empty() {
        return Redirect::to(
            "/admin/calendars?stage=sync-google&err=Enter+and+save+Google+OAuth+Client+ID+%26+Secret+first+(or+copy+the+AI+Agent+setup+prompt+above).",
        )
        .into_response();
    }
    let url = google_oauth_authorize_url(&settings, &crate::db::random_hex(8));
    Redirect::to(&url).into_response()
}

#[derive(Deserialize)]
struct GoogleCallbackQuery {
    code: Option<String>,
    error: Option<String>,
}

async fn admin_google_callback(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<GoogleCallbackQuery>,
) -> Response {
    if !is_authenticated(&state, &headers) {
        return Redirect::to("/admin/login").into_response();
    }
    if let Some(err) = q.error {
        return Redirect::to(&format!(
            "/admin/calendars?flash={}",
            urlencoding::encode(&format!("Google OAuth cancelled: {err}"))
        ))
        .into_response();
    }
    let Some(code) = q.code else {
        return Redirect::to("/admin/calendars?flash=Missing+OAuth+code").into_response();
    };
    let settings = match state.db.lock().ok().and_then(|db| db.get_settings().ok()) {
        Some(s) => s,
        None => return (StatusCode::INTERNAL_SERVER_ERROR, "DB error").into_response(),
    };
    match exchange_google_code(&state, &settings, &code).await {
        Ok((refresh, email, granted_scopes)) => {
            let add_res = state
                .db
                .lock()
                .map_err(|_| "DB lock".to_string())
                .and_then(|db| {
                    let src = db.add_or_update_google_source(
                        "",
                        &email,
                        &settings.google_calendar_id,
                        &refresh,
                    )?;
                    if !granted_scopes.is_empty() {
                        let _ = db.update_calendar_source_scopes(src.id, &granted_scopes);
                    }
                    Ok(src)
                });
            if let Err(err) = add_res {
                return Redirect::to(&format!(
                    "/admin/calendars?err={}",
                    urlencoding::encode(&err)
                ))
                .into_response();
            }
            let gmail_note = if granted_scopes.contains("gmail.send") {
                " Owner Gmail alerts enabled."
            } else {
                ""
            };
            let sync_note = match refresh_all_calendar_sources(&state).await {
                Ok((_, n)) => format!("Connected {email} and synced {n} busy events.{gmail_note}"),
                Err(_) => format!("Connected Google Calendar ({email}).{gmail_note}"),
            };
            Redirect::to(&format!(
                "/admin/calendars?flash={}",
                urlencoding::encode(&sync_note)
            ))
            .into_response()
        }
        Err(err) => Redirect::to(&format!(
            "/admin/calendars?err={}",
            urlencoding::encode(&err)
        ))
        .into_response(),
    }
}

async fn admin_refresh_google_busy(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Response {
    if !is_authenticated(&state, &headers) {
        return Redirect::to("/admin/login").into_response();
    }
    match refresh_google_busy_cache(&state).await {
        Ok(count) => Redirect::to(&format!(
            "/admin/calendars?flash={}",
            urlencoding::encode(&format!(
                "Synced {count} busy events from Google Calendar."
            ))
        ))
        .into_response(),
        Err(err) => Redirect::to(&format!(
            "/admin/calendars?err={}",
            urlencoding::encode(&format!("Google Calendar busy sync failed: {err}"))
        ))
        .into_response(),
    }
}

async fn admin_sync_existing(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if !is_authenticated(&state, &headers) {
        return Redirect::to("/admin/login").into_response();
    }
    match sync_existing_bookings_to_google(&state).await {
        Ok(count) => Redirect::to(&format!(
            "/admin/calendars?flash={}",
            urlencoding::encode(&format!(
                "Synced {count} existing bookings to Google Calendar."
            ))
        ))
        .into_response(),
        Err(err) => Redirect::to(&format!(
            "/admin/calendars?flash={}",
            urlencoding::encode(&err)
        ))
        .into_response(),
    }
}

async fn admin_save_availability(
    State(state): State<AppState>,
    headers: HeaderMap,
    Form(form): Form<std::collections::HashMap<String, String>>,
) -> Response {
    if !is_authenticated(&state, &headers) {
        return Redirect::to("/admin/login").into_response();
    }
    let mut rules = Vec::new();
    for w in 0u8..7 {
        let enabled = form.contains_key(&format!("day_{w}_enabled"));
        let start = form
            .get(&format!("day_{w}_start"))
            .cloned()
            .unwrap_or_else(|| "09:30".to_string());
        let end = form
            .get(&format!("day_{w}_end"))
            .cloned()
            .unwrap_or_else(|| "18:00".to_string());
        rules.push(AvailabilityRule {
            weekday: w,
            enabled,
            start_time: start,
            end_time: end,
        });
    }
    let buffer = form
        .get("buffer_minutes")
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(10);
    let cap = form
        .get("daily_cap")
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(4);
    let host_tz = form.get("host_timezone").map(|s| s.as_str());

    if let Ok(mut db) = state.db.lock() {
        let _ = db.update_availability_and_tz(&rules, buffer, cap, host_tz);
    }
    Redirect::to("/admin/calendars?flash=Working+hours+and+guardrails+saved.").into_response()
}

#[derive(Deserialize)]
struct DateOverrideForm {
    date: String,
    #[serde(default)]
    start_time: String,
    #[serde(default)]
    end_time: String,
    all_day: Option<String>,
    #[serde(default)]
    title: String,
}

async fn admin_add_date_override(
    State(state): State<AppState>,
    headers: HeaderMap,
    Form(form): Form<DateOverrideForm>,
) -> Response {
    if !is_authenticated(&state, &headers) {
        return Redirect::to("/admin/login").into_response();
    }
    let Ok(date) = NaiveDate::parse_from_str(form.date.trim(), "%Y-%m-%d") else {
        return Redirect::to("/admin/calendars?tab=overrides&err=Invalid+date+format.")
            .into_response();
    };
    let host_tz_str = state
        .db
        .lock()
        .ok()
        .and_then(|db| db.get_settings().ok())
        .map(|s| s.host_timezone)
        .unwrap_or_else(|| "UTC".to_string());
    let tz = parse_tz(&host_tz_str);

    let (start_naive, end_naive) = if form.all_day.is_some() {
        (
            date.and_hms_opt(0, 0, 0).expect("valid midnight"),
            (date + Duration::days(1))
                .and_hms_opt(0, 0, 0)
                .expect("valid next midnight"),
        )
    } else {
        let st = NaiveTime::parse_from_str(form.start_time.trim(), "%H:%M")
            .unwrap_or_else(|_| NaiveTime::from_hms_opt(9, 0, 0).unwrap());
        let et = NaiveTime::parse_from_str(form.end_time.trim(), "%H:%M")
            .unwrap_or_else(|_| NaiveTime::from_hms_opt(18, 0, 0).unwrap());
        (date.and_time(st), date.and_time(et))
    };

    let Some(start_utc) = tz
        .from_local_datetime(&start_naive)
        .earliest()
        .map(|dt| dt.with_timezone(&Utc))
    else {
        return Redirect::to("/admin/calendars?tab=overrides&err=Invalid+start+time.")
            .into_response();
    };
    let Some(end_utc) = tz
        .from_local_datetime(&end_naive)
        .earliest()
        .map(|dt| dt.with_timezone(&Utc))
    else {
        return Redirect::to("/admin/calendars?tab=overrides&err=Invalid+end+time.")
            .into_response();
    };
    if end_utc <= start_utc {
        return Redirect::to(
            "/admin/calendars?tab=overrides&err=End+time+must+be+after+start+time.",
        )
        .into_response();
    }

    let label = if form.title.trim().is_empty() {
        "Date Override (Unavailable)".to_string()
    } else {
        form.title.trim().to_string()
    };
    if let Ok(db) = state.db.lock() {
        let _ = db.add_busy_block("focus", &label, start_utc, end_utc);
    }
    Redirect::to("/admin/calendars?tab=overrides&flash=Date+override+added.").into_response()
}

async fn admin_delete_date_override(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Response {
    if !is_authenticated(&state, &headers) {
        return Redirect::to("/admin/login").into_response();
    }
    if let Ok(db) = state.db.lock() {
        let _ = db.delete_focus_block(id);
    }
    Redirect::to("/admin/calendars?tab=overrides&flash=Date+override+removed.").into_response()
}

// ---------- Admin Appearance & Theme Customization ----------

#[derive(Template)]
#[template(path = "admin_appearance.html")]
struct AdminAppearanceTemplate {
    asset_v: &'static str,
    host_label: String,
    host_name: String,
    host_initial: String,
    host_headline: String,
    welcome_message: String,
    has_avatar: bool,
    avatar_url: String,
    avatar_filename: String,
    is_root_directory: bool,
    preview_topics: Vec<DirectoryTopicVm>,
    preview_topics_count_label: String,
    public_domain: String,
    sample_slug: String,
    sample_title: String,
    sample_duration: i64,
    host_timezone: String,
    flash: String,
    flash_error: String,
    is_editorial: bool,
    is_centered: bool,
    is_sidebar: bool,
    layout_theme: String,
    layout_theme_label: String,
    brand_name: String,
    brand_preview_name: String,
    brand_monogram: String,
    accent_color: String,
    secondary_color: String,
    secondary_auto: bool,
    bg_pattern: String,
    bg_opacity: i64,
    has_bg_image: bool,
    bg_image_data_uri: String,
    bg_image_filename: String,
    is_bg_none: bool,
    is_bg_dots: bool,
    is_bg_grid: bool,
    is_bg_topo: bool,
    is_bg_mesh: bool,
    is_bg_custom: bool,
    is_tone_warm: bool,
    is_tone_crisp: bool,
    is_tone_slate: bool,
    is_tone_carbon: bool,
    surface_tone: String,
    is_corner_sharp: bool,
    is_corner_rounded: bool,
    is_corner_pill: bool,
    corner_style: String,
    hide_powered_by: bool,
    monogram_fallback: bool,
    has_custom_logo: bool,
    logo_data_uri: String,
    logo_filename: String,
}

async fn admin_appearance_page(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<AdminFlashQuery>,
) -> Response {
    if !is_authenticated(&state, &headers) {
        return Redirect::to("/admin/login").into_response();
    }
    let (settings, sample_meeting, listed_mts) = {
        let db = match state.db.lock() {
            Ok(d) => d,
            Err(_) => return (StatusCode::INTERNAL_SERVER_ERROR, "DB lock").into_response(),
        };
        let settings = db.get_settings().expect("settings");
        let sample = db.list_meeting_types().ok().and_then(|v| v.into_iter().next());
        let listed = db.list_directory_meeting_types().unwrap_or_default();
        (settings, sample, listed)
    };

    let (sample_slug, sample_title, sample_duration) = match sample_meeting {
        Some(m) => (m.slug, m.title, m.duration_minutes),
        None => ("30m".to_string(), "Meeting".to_string(), 30),
    };
    let avatar_url = avatar_url_from_hash(&settings.avatar_hash).unwrap_or_default();
    let has_avatar = !avatar_url.is_empty();
    let is_root_directory = settings.root_mode != "redirect";
    let preview_topics: Vec<DirectoryTopicVm> = listed_mts
        .into_iter()
        .take(4)
        .map(|m| DirectoryTopicVm {
            href: format!("/{}", m.slug),
            title: m.title,
            duration_label: format_duration_label(m.duration_minutes),
            location_label: m.location_label,
            description: m.description,
            topic_color: sanitize_topic_color(&m.topic_color),
        })
        .collect();
    let preview_topics_count_label = if preview_topics.len() == 1 {
        "1 topic".to_string()
    } else {
        format!("{} topics", preview_topics.len())
    };

    let base = settings.public_base_url.trim_end_matches('/');
    let public_domain = base
        .trim_start_matches("https://")
        .trim_start_matches("http://")
        .to_string();
    let host_initial = settings
        .host_name
        .chars()
        .next()
        .unwrap_or('A')
        .to_uppercase()
        .to_string();
    let is_centered = settings.layout_theme == "centered";
    let is_sidebar = settings.layout_theme == "sidebar";
    let is_editorial = !is_centered && !is_sidebar;
    let layout_theme_label = if is_centered {
        "Minimal Centered".to_string()
    } else if is_sidebar {
        "Studio Sidebar".to_string()
    } else {
        "Editorial Split".to_string()
    };
    let brand_preview_name = if settings.brand_name.trim().is_empty() {
        "RustCal".to_string()
    } else {
        settings.brand_name.clone()
    };
    let brand_monogram = compute_monogram(&settings.brand_name, &settings.host_name);
    let accent_color = sanitize_hex_color(&settings.accent_color);
    let secondary_color = sanitize_hex_color_or(&settings.secondary_color, "#FFF1EB");
    let is_bg_dots = settings.bg_pattern == "dots";
    let is_bg_grid = settings.bg_pattern == "grid";
    let is_bg_topo = settings.bg_pattern == "topo";
    let is_bg_mesh = settings.bg_pattern == "mesh";
    let is_bg_custom = settings.bg_pattern == "custom";
    let is_bg_none = !is_bg_dots && !is_bg_grid && !is_bg_topo && !is_bg_mesh && !is_bg_custom;
    let is_tone_crisp = settings.surface_tone == "crisp";
    let is_tone_slate = settings.surface_tone == "slate";
    let is_tone_carbon = settings.surface_tone == "carbon";
    let is_tone_warm = !is_tone_crisp && !is_tone_slate && !is_tone_carbon;
    let is_corner_sharp = settings.corner_style == "sharp";
    let is_corner_pill = settings.corner_style == "pill";
    let is_corner_rounded = !is_corner_sharp && !is_corner_pill;

    let logo_url = logo_asset_url(&settings.logo_data_uri).unwrap_or_default();
    let has_custom_logo = !logo_url.is_empty();
    render_html(AdminAppearanceTemplate {
        asset_v: asset_version(),
        host_label: format_host_label(&settings),
        host_name: settings.host_name,
        host_initial,
        host_headline: settings.host_headline,
        welcome_message: settings.welcome_message,
        has_avatar,
        avatar_url,
        avatar_filename: settings.avatar_filename,
        is_root_directory,
        preview_topics,
        preview_topics_count_label,
        public_domain,
        sample_slug,
        sample_title,
        sample_duration,
        host_timezone: settings.host_timezone,
        flash: q.flash.unwrap_or_default(),
        flash_error: q.err.unwrap_or_default(),
        is_editorial,
        is_centered,
        is_sidebar,
        layout_theme: settings.layout_theme,
        layout_theme_label,
        brand_name: settings.brand_name,
        brand_preview_name,
        brand_monogram,
        accent_color,
        secondary_color,
        secondary_auto: settings.secondary_auto,
        bg_pattern: settings.bg_pattern,
        bg_opacity: settings.bg_opacity.clamp(0, 40),
        has_bg_image: wallpaper_url_from_hash(&settings.bg_image_hash).is_some(),
        bg_image_data_uri: wallpaper_url_from_hash(&settings.bg_image_hash).unwrap_or_default(),
        bg_image_filename: settings.bg_image_filename,
        is_bg_none,
        is_bg_dots,
        is_bg_grid,
        is_bg_topo,
        is_bg_mesh,
        is_bg_custom,
        is_tone_warm,
        is_tone_crisp,
        is_tone_slate,
        is_tone_carbon,
        surface_tone: settings.surface_tone,
        is_corner_sharp,
        is_corner_rounded,
        is_corner_pill,
        corner_style: settings.corner_style,
        hide_powered_by: settings.hide_powered_by,
        monogram_fallback: settings.monogram_fallback,
        has_custom_logo,
        logo_data_uri: logo_url,
        logo_filename: settings.logo_filename,
    })
}

#[derive(Deserialize)]
struct AppearanceForm {
    #[serde(default)]
    root_mode: String,
    #[serde(default)]
    host_name: String,
    #[serde(default)]
    host_headline: String,
    #[serde(default)]
    welcome_message: String,
    #[serde(default)]
    avatar_data_uri: String,
    #[serde(default)]
    avatar_filename: String,
    #[serde(default)]
    clear_avatar: String,
    #[serde(default)]
    layout_theme: String,
    #[serde(default)]
    brand_name: String,
    #[serde(default)]
    accent_color: String,
    #[serde(default)]
    secondary_color: String,
    #[serde(default)]
    secondary_auto: String,
    #[serde(default)]
    bg_pattern: String,
    #[serde(default = "default_bg_opacity")]
    bg_opacity: i64,
    #[serde(default)]
    surface_tone: String,
    #[serde(default)]
    corner_style: String,
    hide_powered_by: Option<String>,
    monogram_fallback: Option<String>,
    #[serde(default)]
    logo_data_uri: String,
    #[serde(default)]
    logo_filename: String,
    #[serde(default)]
    clear_logo: String,
    #[serde(default)]
    bg_image_data_uri: String,
    #[serde(default)]
    bg_image_filename: String,
    #[serde(default)]
    clear_bg_image: String,
}

fn default_bg_opacity() -> i64 {
    15
}

async fn admin_save_appearance(
    State(state): State<AppState>,
    headers: HeaderMap,
    Form(form): Form<AppearanceForm>,
) -> Response {
    if !is_authenticated(&state, &headers) {
        return Redirect::to("/admin/login").into_response();
    }
    let has_profile_fields = !form.root_mode.trim().is_empty()
        || !form.host_name.trim().is_empty()
        || !form.avatar_data_uri.trim().is_empty()
        || form.clear_avatar.trim() == "1";
    let res = state
        .db
        .lock()
        .map_err(|_| "DB lock".to_string())
        .and_then(|db| {
            db.update_appearance_v2(AppearanceV2Update {
                layout_theme: &form.layout_theme,
                brand_name: &form.brand_name,
                accent_color: &form.accent_color,
                secondary_color: &form.secondary_color,
                secondary_auto: form.secondary_auto.trim() != "0",
                bg_pattern: &form.bg_pattern,
                bg_opacity: form.bg_opacity,
                surface_tone: &form.surface_tone,
                corner_style: &form.corner_style,
                hide_powered_by: form.hide_powered_by.is_some(),
                monogram_fallback: form.monogram_fallback.is_some(),
                logo_data_uri: &form.logo_data_uri,
                logo_filename: &form.logo_filename,
                clear_logo: form.clear_logo.trim() == "1",
                bg_image_data_uri: &form.bg_image_data_uri,
                bg_image_filename: &form.bg_image_filename,
                clear_bg_image: form.clear_bg_image.trim() == "1",
            })?;
            if has_profile_fields {
                db.update_public_profile(PublicProfileUpdate {
                    host_name: &form.host_name,
                    root_mode: &form.root_mode,
                    host_headline: &form.host_headline,
                    welcome_message: &form.welcome_message,
                    avatar_data_uri: &form.avatar_data_uri,
                    avatar_filename: &form.avatar_filename,
                    clear_avatar: form.clear_avatar.trim() == "1",
                })?;
            }
            Ok(())
        });

    match res {
        Ok(()) => {
            if let Ok(mut guard) = state.wallpaper_cache.lock() {
                *guard = None;
            }
            if let Ok(mut guard) = state.avatar_cache.lock() {
                *guard = None;
            }
            Redirect::to("/admin/appearance?flash=Appearance+and+public+profile+settings+saved.")
                .into_response()
        }
        Err(err) => Redirect::to(&format!(
            "/admin/appearance?err={}",
            urlencoding::encode(&err)
        ))
        .into_response(),
    }
}

async fn admin_reset_appearance(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if !is_authenticated(&state, &headers) {
        return Redirect::to("/admin/login").into_response();
    }
    if let Ok(db) = state.db.lock() {
        let _ = db.reset_appearance();
    }
    if let Ok(mut guard) = state.wallpaper_cache.lock() {
        *guard = None;
    }
    Redirect::to("/admin/appearance?flash=Appearance+reset+to+Editorial+Split+default.")
        .into_response()
}

struct McpToolVm {
    name: &'static str,
    description: &'static str,
    example: &'static str,
}

#[derive(Template)]
#[template(path = "admin_mcp.html")]
struct AdminMcpTemplate {
    asset_v: &'static str,
    host_label: String,
    mcp_endpoint: String,
    new_token_raw: String,
    tokens: Vec<crate::db::McpToken>,
    snippet_claude: String,
    snippet_cursor: String,
    snippet_stdio: String,
    tools: Vec<McpToolVm>,
    version: &'static str,
    permitted_hosts: String,
    denied_outbound_count: i64,
}

async fn admin_mcp_page(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<AdminFlashQuery>,
) -> Response {
    if !is_authenticated(&state, &headers) {
        return Redirect::to("/admin/login").into_response();
    }
    let (settings, tokens, denied_count) = {
        let db = match state.db.lock() {
            Ok(d) => d,
            Err(_) => return (StatusCode::INTERNAL_SERVER_ERROR, "DB lock").into_response(),
        };
        (
            db.get_settings().expect("settings"),
            db.list_mcp_tokens().unwrap_or_default(),
            db.count_denied_outbound().unwrap_or(0),
        )
    };

    let endpoint = format!("{}/mcp", settings.public_base_url.trim_end_matches('/'));
    let display_tok = q
        .new_token
        .clone()
        .filter(|s| !s.is_empty())
        .or_else(|| tokens.first().map(|t| t.token_prefix.clone()))
        .unwrap_or_else(|| "rc_live_YOUR_TOKEN".to_string());

    let snippet_claude = serde_json::to_string_pretty(&json!({
        "mcpServers": {
            "rustcal": {
                "type": "http",
                "url": endpoint,
                "headers": {
                    "Authorization": format!("Bearer {display_tok}")
                }
            }
        }
    }))
    .unwrap_or_default();

    let snippet_cursor = serde_json::to_string_pretty(&json!({
        "mcpServers": {
            "rustcal": {
                "url": endpoint,
                "headers": {
                    "Authorization": format!("Bearer {display_tok}")
                }
            }
        }
    }))
    .unwrap_or_default();

    let snippet_stdio = serde_json::to_string_pretty(&json!({
        "mcpServers": {
            "rustcal": {
                "command": "/usr/local/bin/rustcal",
                "args": ["mcp", "--db", "/var/lib/rustcal/rustcal.db"]
            }
        }
    }))
    .unwrap_or_default();

    let tools = vec![
        McpToolVm {
            name: "list_free_slots",
            description: "Returns open booking slots for a date range in host timezone.",
            example: "\"Check my free slots next Thursday\"",
        },
        McpToolVm {
            name: "create_burn_link",
            description: "Creates a single-use personal invite link with optional evening hours.",
            example: "\"Create a personal invite for Emma Clarke with evening hours\"",
        },
        McpToolVm {
            name: "list_bookings",
            description: "Lists upcoming confirmed bookings.",
            example: "\"Who am I meeting on Jan 14?\"",
        },
        McpToolVm {
            name: "block_focus_time",
            description: "Blocks a time window to protect deep-work hours.",
            example: "\"Block Friday morning for deep work\"",
        },
        McpToolVm {
            name: "reschedule_booking",
            description: "Moves an existing booking and sends updated calendar invites.",
            example: "\"Move Jordan's call to 16:30\"",
        },
        McpToolVm {
            name: "upsert_meeting_type",
            description: "Creates or updates a meeting type (/15m, /60m, /intro).",
            example: "\"Create a 15-min Quick Intro meeting type at /15m\"",
        },
    ];

    let permitted_hosts = OutboundClient::permitted_hosts(&settings).join(", ");

    render_html(AdminMcpTemplate {
        asset_v: asset_version(),
        host_label: format_host_label(&settings),
        mcp_endpoint: endpoint,
        new_token_raw: q.new_token.unwrap_or_default(),
        tokens,
        snippet_claude,
        snippet_cursor,
        snippet_stdio,
        tools,
        version: state.version,
        permitted_hosts,
        denied_outbound_count: denied_count,
    })
}

#[derive(Deserialize)]
struct CreateTokenForm {
    name: String,
    scopes: String,
}

async fn admin_create_mcp_token(
    State(state): State<AppState>,
    headers: HeaderMap,
    Form(form): Form<CreateTokenForm>,
) -> Response {
    if !is_authenticated(&state, &headers) {
        return Redirect::to("/admin/login").into_response();
    }
    let created = state
        .db
        .lock()
        .ok()
        .and_then(|db| db.create_mcp_token(&form.name, &form.scopes).ok());
    match created {
        Some(tok) => Redirect::to(&format!(
            "/admin/mcp?new_token={}",
            urlencoding::encode(&tok.raw_token)
        ))
        .into_response(),
        None => Redirect::to("/admin/mcp").into_response(),
    }
}

async fn admin_revoke_mcp_token(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Response {
    if !is_authenticated(&state, &headers) {
        return Redirect::to("/admin/login").into_response();
    }
    if let Ok(db) = state.db.lock() {
        let _ = db.revoke_mcp_token(id);
    }
    Redirect::to("/admin/mcp").into_response()
}

// ---------- Remote Streamable HTTP MCP Endpoint ----------

async fn mcp_http_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(payload): Json<Value>,
) -> Response {
    let auth_header = headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let raw_token = match auth_header.strip_prefix("Bearer ") {
        Some(t) if !t.trim().is_empty() => t.trim(),
        _ => {
            return (
                StatusCode::UNAUTHORIZED,
                Json(json!({
                    "jsonrpc": "2.0",
                    "id": payload.get("id").cloned().unwrap_or(Value::Null),
                    "error": { "code": -32001, "message": "Missing Authorization: Bearer <token>" }
                })),
            )
                .into_response();
        }
    };

    let token_row = state
        .db
        .lock()
        .ok()
        .and_then(|db| db.verify_mcp_token(raw_token).ok().flatten());

    let Some(tok) = token_row else {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({
                "jsonrpc": "2.0",
                "id": payload.get("id").cloned().unwrap_or(Value::Null),
                "error": { "code": -32001, "message": "Invalid or revoked MCP token" }
            })),
        )
            .into_response();
    };

    let scopes = parse_scopes(&tok.scopes);
    match handle_jsonrpc(&state, &payload, &scopes) {
        Some(resp) => (StatusCode::OK, Json(resp)).into_response(),
        None => StatusCode::ACCEPTED.into_response(),
    }
}

// ---------- Helpers ----------

fn render_html<T: Template>(tpl: T) -> Response {
    match tpl.render() {
        Ok(html) => ([(CACHE_CONTROL, "no-cache")], Html(html)).into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Template render error: {err}"),
        )
            .into_response(),
    }
}

fn is_authenticated(state: &AppState, headers: &HeaderMap) -> bool {
    let Some(raw) = extract_cookie(headers, SESSION_COOKIE) else {
        return false;
    };
    state
        .db
        .lock()
        .ok()
        .and_then(|db| db.validate_admin_session(&raw).ok())
        .unwrap_or(false)
}

fn extract_cookie(headers: &HeaderMap, name: &str) -> Option<String> {
    let cookie_str = headers.get(COOKIE)?.to_str().ok()?;
    for part in cookie_str.split(';') {
        let trimmed = part.trim();
        if let Some(val) = trimmed.strip_prefix(&format!("{name}=")) {
            return Some(val.to_string());
        }
    }
    None
}

fn set_session_cookie(resp: &mut Response, token: &str) {
    let cookie = format!(
        "{SESSION_COOKIE}={token}; Path=/; HttpOnly; SameSite=Lax; Max-Age=1209600"
    );
    if let Ok(val) = HeaderValue::from_str(&cookie) {
        resp.headers_mut().append(SET_COOKIE, val);
    }
}

fn parse_year_month(s: &str) -> Option<(i32, u32)> {
    let (y, m) = s.split_once('-')?;
    let year: i32 = y.parse().ok()?;
    let month: u32 = m.parse().ok()?;
    if (1..=12).contains(&month) {
        Some((year, month))
    } else {
        None
    }
}

fn format_host_label(settings: &Settings) -> String {
    let domain = settings
        .public_base_url
        .trim_end_matches('/')
        .trim_start_matches("https://")
        .trim_start_matches("http://");
    format!("{} · {domain}", settings.host_name)
}

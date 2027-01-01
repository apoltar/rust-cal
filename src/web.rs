use std::sync::OnceLock;

use askama::Template;
use axum::extract::{Path, Query, State};
use axum::http::header::{CACHE_CONTROL, CONTENT_DISPOSITION, CONTENT_TYPE, COOKIE, SET_COOKIE};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Form, Json, Router};
use chrono::{DateTime, Datelike, Duration, NaiveDate, Utc};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::db::{AvailabilityRule, BookingError, NewBookingRequest, Settings};
use crate::ics::{generate_booking_ics, google_calendar_template_url};
use crate::mcp::{handle_jsonrpc, parse_scopes};
use crate::outbound::OutboundClient;
use crate::providers::{
    dispatch_notifications, ensure_external_busy_fresh, exchange_google_code,
    google_oauth_authorize_url, provision_meeting, refresh_google_busy_cache,
    refresh_ics_busy_cache, sync_existing_bookings_to_google,
};
use crate::slots::{build_month_grid, common_timezones, parse_tz, prev_next_month};
use crate::AppState;

const APP_CSS: &str = include_str!("../static/app.css");
const APP_JS: &str = include_str!("../static/app.js");
const SESSION_COOKIE: &str = "rustcal_session";

fn asset_version() -> &'static str {
    static VERSION: OnceLock<String> = OnceLock::new();
    VERSION
        .get_or_init(|| {
            let full = crate::db::sha256_hex(&format!("{APP_CSS}::{APP_JS}"));
            format!("v2-{}", &full[..10])
        })
        .as_str()
}

pub fn router(state: AppState) -> Router {
    Router::new()
        .route("/healthz", get(healthz))
        .route("/static/app.css", get(serve_css))
        .route("/static/app.js", get(serve_js))
        .route("/static/:ver/app.css", get(serve_css_versioned))
        .route("/static/:ver/app.js", get(serve_js_versioned))
        .route("/mcp", post(mcp_http_handler))
        .route("/", get(root_redirect))
        .route("/setup", get(setup_page).post(setup_submit))
        .route("/admin/login", get(login_page).post(login_submit))
        .route("/admin/logout", post(logout_submit))
        .route("/admin", get(admin_bookings_page))
        .route("/admin/links", post(admin_create_burn_link))
        .route("/admin/meeting-types", post(admin_upsert_meeting_type))
        .route("/admin/meeting-types/:id/toggle", post(admin_toggle_meeting_type))
        .route("/admin/meeting-types/:id/delete", post(admin_delete_meeting_type))
        .route("/admin/bookings/:id/cancel", post(admin_cancel_booking))
        .route("/admin/calendars", get(admin_calendars_page))
        .route("/admin/calendars/quick-connect", post(admin_quick_connect_ics))
        .route("/admin/calendars/video", post(admin_save_video))
        .route("/admin/calendars/notifications", post(admin_save_notifications))
        .route("/admin/calendars/simple", post(admin_save_simple))
        .route("/admin/calendars/advanced", post(admin_save_advanced))
        .route("/admin/calendars/google-refresh", post(admin_refresh_google_busy))
        .route("/admin/calendars/sync-existing", post(admin_sync_existing))
        .route("/admin/availability", post(admin_save_availability))
        .route("/admin/google/connect", get(admin_google_connect))
        .route("/admin/google/callback", get(admin_google_callback))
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

async fn serve_css_versioned(Path(_ver): Path<String>) -> impl IntoResponse {
    (
        [
            (CONTENT_TYPE, "text/css; charset=utf-8"),
            (CACHE_CONTROL, "public, max-age=31536000, immutable"),
        ],
        APP_CSS,
    )
}

async fn serve_js_versioned(Path(_ver): Path<String>) -> impl IntoResponse {
    (
        [
            (CONTENT_TYPE, "application/javascript; charset=utf-8"),
            (CACHE_CONTROL, "public, max-age=31536000, immutable"),
        ],
        APP_JS,
    )
}

async fn root_redirect(State(state): State<AppState>) -> Redirect {
    let (initialized, default_slug) = state
        .db
        .lock()
        .ok()
        .map(|db| {
            let init = db.get_settings().map(|s| s.initialized).unwrap_or(false);
            let slug = db
                .list_meeting_types()
                .ok()
                .and_then(|v| v.into_iter().next())
                .map(|m| m.slug)
                .unwrap_or_else(|| "30m".to_string());
            (init, slug)
        })
        .unwrap_or((false, "30m".to_string()));
    if !initialized {
        Redirect::to("/setup")
    } else {
        Redirect::to(&format!("/{default_slug}"))
    }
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
    url: String,
    is_empty: bool,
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

#[derive(Template)]
#[template(path = "guest_booking.html")]
struct GuestBookingTemplate {
    asset_v: &'static str,
    meeting_slug: String,
    meeting_title: String,
    duration_minutes: i64,
    location_label: String,
    meeting_description: String,
    host_name: String,
    host_initial: String,
    guest_timezone: String,
    timezones: Vec<TzOptionVm>,
    initial_tz_compare: String,
    month_label: String,
    prev_month_url: String,
    next_month_url: String,
    calendar_cells: Vec<CalCellVm>,
    selected_date_label: String,
    slots: Vec<SlotVm>,
    slots_count: usize,
    selected_slot_rfc: String,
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
    ensure_external_busy_fresh(&state, std::time::Duration::from_secs(60)).await;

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

    let (raw_cells, slot_map) = build_month_grid(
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

    render_html(GuestBookingTemplate {
        asset_v: asset_version(),
        meeting_slug: meeting.slug.clone(),
        meeting_title: meeting.title,
        duration_minutes: meeting.duration_minutes,
        location_label: meeting.location_label,
        meeting_description: meeting.description,
        host_name: settings.host_name,
        host_initial,
        guest_timezone: guest_tz_name.clone(),
        timezones: build_tz_options(&guest_tz_name),
        initial_tz_compare,
        month_label: month_first.format("%B %Y").to_string(),
        prev_month_url: build_query_url(None, Some((py, pm))),
        next_month_url: build_query_url(None, Some((ny, nm))),
        calendar_cells,
        selected_date_label: selected_date.format("%A, %b %d").to_string(),
        slots_count: slots.len(),
        slots,
        selected_slot_rfc,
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
                    false,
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
                false,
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

    render_html(BookingConfirmedTemplate {
        asset_v: asset_version(),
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
            true,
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
}

struct BurnLinkVm {
    short_url: String,
    full_url: String,
    guest_name: String,
    evening_override: bool,
    is_burned: bool,
}

struct BookingRowVm {
    id: i64,
    meeting_slug: String,
    manage_token: String,
    guest_name: String,
    guest_email: String,
    time_label: String,
    adapter_label: String,
}

struct MeetingTypeOptionVm {
    slug: String,
    title: String,
    duration_minutes: i64,
}

struct MeetingTypeRowVm {
    id: i64,
    slug: String,
    title: String,
    duration_minutes: i64,
    location_label: String,
    description: String,
    active: bool,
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
    meeting_types: Vec<MeetingTypeOptionVm>,
    all_meeting_types: Vec<MeetingTypeRowVm>,
    burn_links: Vec<BurnLinkVm>,
    bookings: Vec<BookingRowVm>,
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
            db.list_burn_links(20).unwrap_or_default(),
            db.list_bookings(false, 50).unwrap_or_default(),
        )
    };

    let host_tz = parse_tz(&settings.host_timezone);
    let base = settings.public_base_url.trim_end_matches('/');
    let host_domain = base
        .trim_start_matches("https://")
        .trim_start_matches("http://");

    let burn_links = links
        .into_iter()
        .map(|l| BurnLinkVm {
            short_url: format!("{host_domain}/{}?t={}", l.meeting_slug, l.token),
            full_url: format!("{base}/{}?t={}", l.meeting_slug, l.token),
            guest_name: l.guest_name,
            evening_override: l.evening_override,
            is_burned: l.status == "burned",
        })
        .collect();

    let booking_rows = bookings
        .into_iter()
        .map(|b| {
            let s = b.start_utc.with_timezone(&host_tz);
            let e = b.end_utc.with_timezone(&host_tz);
            let adapter_label = match b.sync_adapter.as_str() {
                "google_oauth" => "Google Meet (OAuth)".to_string(),
                "static_room" => "ICS + Static Room".to_string(),
                _ => "ICS + Jitsi".to_string(),
            };
            BookingRowVm {
                id: b.id,
                meeting_slug: b.meeting_slug,
                manage_token: b.manage_token,
                guest_name: b.guest_name,
                guest_email: b.guest_email,
                time_label: format!("{} · {}–{}", s.format("%a, %b %d"), s.format("%H:%M"), e.format("%H:%M")),
                adapter_label,
            }
        })
        .collect();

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
            duration_minutes: m.duration_minutes,
            location_label: m.location_label,
            description: m.description,
            active: m.active,
        })
        .collect();

    let default_slug = meeting_types
        .first()
        .map(|m| m.slug.as_str())
        .unwrap_or("30m");

    render_html(AdminBookingsTemplate {
        asset_v: asset_version(),
        host_label: format!("{} · {host_domain}", settings.host_name),
        flash: q.flash.unwrap_or_default(),
        flash_error: q.err.unwrap_or_default(),
        flash_copy_url: q.copy.unwrap_or_default(),
        public_booking_url: format!("{base}/{default_slug}"),
        show_new_mt: q.new_mt.is_some(),
        editing_id: q.edit_mt.unwrap_or(0),
        meeting_types,
        all_meeting_types,
        burn_links,
        bookings: booking_rows,
    })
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
    let res = {
        let mut db = match state.db.lock() {
            Ok(d) => d,
            Err(_) => return (StatusCode::INTERNAL_SERVER_ERROR, "DB lock").into_response(),
        };
        let settings = db.get_settings().expect("settings");
        let saved = match editing_id {
            Some(id) => db.update_meeting_type_by_id(
                id,
                &form.slug,
                &form.title,
                form.duration_minutes,
                &form.location_label,
                &form.description,
            ),
            None => db.upsert_meeting_type(
                &form.slug,
                &form.title,
                form.duration_minutes,
                &form.location_label,
                &form.description,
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
            urlencoding::encode("1-time burn link created and ready to share."),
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
            true,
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

#[derive(Template)]
#[template(path = "admin_calendars.html")]
struct AdminCalendarsTemplate {
    asset_v: &'static str,
    host_label: String,
    host_email: String,
    effective_email: String,
    host_timezone: String,
    public_domain: String,
    flash: String,
    flash_error: String,
    active_tab: String, // "quick" | "google"
    ics_busy_url: String,
    ics_connected: bool,
    ics_cached_count: i64,
    simple_video_mode: String,
    static_video_url: String,
    has_resend_key: bool,
    has_smtp_url: bool,
    email_status_label: String,
    email_configured: bool,
    smtp_from: String,
    has_telegram_token: bool,
    telegram_chat_id: String,
    telegram_enabled: bool,
    google_connected: bool,
    google_creds_saved: bool,
    google_account_email: String,
    google_cached_count: i64,
    google_client_id: String,
    has_google_secret: bool,
    google_calendar_id: String,
    agent_oauth_prompt: String,
    unsynced_count: usize,
    buffer_minutes: i64,
    daily_cap: i64,
    days: Vec<DayRuleVm>,
}

async fn admin_calendars_page(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<AdminFlashQuery>,
) -> Response {
    if !is_authenticated(&state, &headers) {
        return Redirect::to("/admin/login").into_response();
    }
    let (settings, rules, unsynced_count, ics_cached_count, google_cached_count) = {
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
            db.count_ics_cached_blocks().unwrap_or(0),
            db.count_google_cached_blocks().unwrap_or(0),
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

    let is_advanced = settings.calendar_mode == "advanced";
    let active_tab = match q.tab.as_deref() {
        Some("google") => "google".to_string(),
        Some("quick") => "quick".to_string(),
        _ => {
            if is_advanced {
                "google".to_string()
            } else {
                "quick".to_string()
            }
        }
    };

    let base = settings.public_base_url.trim_end_matches('/');
    let public_domain = base
        .trim_start_matches("https://")
        .trim_start_matches("http://")
        .to_string();
    let callback_url = format!("{base}/admin/google/callback");
    let agent_oauth_prompt = format!(
        "Help me set up Google Calendar OAuth for my self-hosted RustCal at {base}.\n\
         1. Enable Google Calendar API in Google Cloud.\n\
         2. Create an OAuth 2.0 Web Client with Authorized Redirect URI: {callback_url}\n\
         3. Add scopes: calendar.events, calendar.readonly, userinfo.email (and add my email as test user if in Testing mode).\n\
         4. Give me the Client ID and Client Secret so I can paste them at {base}/admin/calendars?tab=google and click Sign in with Google."
    );

    let effective_email = if !settings.host_email.trim().is_empty() {
        settings.host_email.clone()
    } else if !settings.google_account_email.trim().is_empty() {
        settings.google_account_email.clone()
    } else {
        "not set".to_string()
    };

    let (email_configured, email_status_label) = if !settings.resend_api_key.is_empty() {
        (true, "Resend active".to_string())
    } else if !settings.smtp_url.is_empty() {
        (true, "SMTP active".to_string())
    } else {
        (false, "Email not set".to_string())
    };

    render_html(AdminCalendarsTemplate {
        asset_v: asset_version(),
        host_label: format_host_label(&settings),
        host_email: settings.host_email,
        effective_email,
        host_timezone: settings.host_timezone,
        public_domain,
        flash: q.flash.unwrap_or_default(),
        flash_error: q.err.unwrap_or_default(),
        active_tab,
        ics_connected: !settings.ics_busy_url.trim().is_empty(),
        ics_busy_url: settings.ics_busy_url,
        ics_cached_count,
        simple_video_mode: settings.simple_video_mode,
        static_video_url: settings.static_video_url,
        has_resend_key: !settings.resend_api_key.is_empty(),
        has_smtp_url: !settings.smtp_url.is_empty(),
        email_status_label,
        email_configured,
        smtp_from: settings.smtp_from,
        has_telegram_token: !settings.telegram_bot_token.is_empty(),
        telegram_chat_id: settings.telegram_chat_id,
        telegram_enabled: settings.telegram_enabled,
        google_connected: !settings.google_refresh_token.is_empty(),
        google_creds_saved: !settings.google_client_id.is_empty()
            && !settings.google_client_secret.is_empty(),
        google_account_email: settings.google_account_email,
        google_cached_count,
        google_client_id: settings.google_client_id,
        has_google_secret: !settings.google_client_secret.is_empty(),
        google_calendar_id: settings.google_calendar_id,
        agent_oauth_prompt,
        unsynced_count,
        buffer_minutes: settings.buffer_minutes,
        daily_cap: settings.daily_cap,
        days,
    })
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
    if let Ok(db) = state.db.lock() {
        let _ = db.save_quick_connect_ics(trimmed);
    }
    if trimmed.is_empty() {
        return Redirect::to(
            "/admin/calendars?tab=quick&flash=Quick+Connect+cleared.+Using+SQLite+availability+only.",
        )
        .into_response();
    }
    match refresh_ics_busy_cache(&state).await {
        Ok(count) => Redirect::to(&format!(
            "/admin/calendars?tab=quick&flash={}",
            urlencoding::encode(&format!(
                "Calendar connected! Synced {count} busy events from your .ics feed."
            ))
        ))
        .into_response(),
        Err(err) => Redirect::to(&format!(
            "/admin/calendars?tab=quick&err={}",
            urlencoding::encode(&format!("Link saved, but sync check failed: {err}"))
        ))
        .into_response(),
    }
}

#[derive(Deserialize)]
struct VideoModeForm {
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
    if let Ok(db) = state.db.lock() {
        let _ = db.update_video_mode(&form.simple_video_mode, &form.static_video_url);
    }
    Redirect::to("/admin/calendars?flash=Video+room+preference+saved.").into_response()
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
    Redirect::to("/admin/calendars?flash=Email+and+Telegram+settings+saved.").into_response()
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
    Redirect::to("/admin/calendars?flash=Simple+Mode+saved.+All+SQLite+bookings+preserved.")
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
    Redirect::to("/admin/calendars?tab=google&flash=Google+OAuth+settings+saved.+Click+Sign+in+with+Google+to+connect.")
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
            "/admin/calendars?tab=google&err=Enter+and+save+Google+OAuth+Client+ID+%26+Secret+first+(or+copy+the+AI+Agent+setup+prompt+above).",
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
        Ok((refresh, email)) => {
            if let Ok(db) = state.db.lock() {
                let _ = db.save_google_oauth_tokens(&refresh, &email);
            }
            let sync_note = match refresh_google_busy_cache(&state).await {
                Ok(n) => format!("Google Calendar connected and synced {n} busy events."),
                Err(_) => "Google Calendar connected and Advanced Mode activated.".to_string(),
            };
            Redirect::to(&format!(
                "/admin/calendars?tab=google&flash={}",
                urlencoding::encode(&sync_note)
            ))
            .into_response()
        }
        Err(err) => Redirect::to(&format!(
            "/admin/calendars?flash={}",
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
            "/admin/calendars?tab=google&flash={}",
            urlencoding::encode(&format!(
                "Synced {count} busy events from Google Calendar."
            ))
        ))
        .into_response(),
        Err(err) => Redirect::to(&format!(
            "/admin/calendars?tab=google&err={}",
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
                "Synced {count} existing SQLite bookings to Google Calendar."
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

    if let Ok(mut db) = state.db.lock() {
        let _ = db.update_availability(&rules, buffer, cap);
    }
    Redirect::to("/admin/calendars?flash=Weekly+availability+saved.").into_response()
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
            description: "Mints a 1-time invite URL with optional evening override.",
            example: "\"Create 1-time link for Dmitry with evening slots\"",
        },
        McpToolVm {
            name: "list_bookings",
            description: "Lists upcoming confirmed bookings from SQLite.",
            example: "\"Who am I meeting on Jan 14?\"",
        },
        McpToolVm {
            name: "block_focus_time",
            description: "Inserts a local busy block to protect deep-work hours.",
            example: "\"Block Friday morning for deep work\"",
        },
        McpToolVm {
            name: "reschedule_booking",
            description: "Moves an existing booking and dispatches updated .ics invites.",
            example: "\"Move Dmitry's sync to 16:30\"",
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

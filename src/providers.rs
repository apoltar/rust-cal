use std::net::IpAddr;
use std::sync::atomic::Ordering;
use std::time::Instant;

use base64_mini::{encode_base64, encode_base64url_nopad};
use chrono::{DateTime, Duration, Utc};
use lettre::message::header::ContentType;
use lettre::message::{Attachment, Mailbox, MultiPart, SinglePart};
use lettre::{AsyncSmtpTransport, AsyncTransport, Message, Tokio1Executor};
use serde_json::json;

use crate::db::{random_hex, Booking, CalendarSource, MeetingType, Settings};
use crate::ics::{generate_booking_ics, parse_busy_intervals};
use crate::slots::parse_tz;
use crate::AppState;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotificationKind {
    Booked,
    Rescheduled,
    Cancelled,
}

pub struct ProvisionedMeeting {
    pub video_url: String,
    pub sync_adapter: String,
    pub google_event_id: Option<String>,
}

/// Provisions a video link & optional Google Calendar event according to the active Hybrid Mode.
/// Always gracefully falls back to local video provisioning so SQLite bookings never fail on network hiccups.
pub async fn provision_meeting(
    state: &AppState,
    settings: &Settings,
    meeting: &MeetingType,
    guest_name: &str,
    guest_email: &str,
    topic: &str,
    start_utc: DateTime<Utc>,
    end_utc: DateTime<Utc>,
) -> ProvisionedMeeting {
    let write_target = state
        .db
        .lock()
        .ok()
        .and_then(|db| db.get_write_target_google_source().ok().flatten());

    let (refresh_token, calendar_id, account_email) = match write_target {
        Some(src) => (
            src.google_refresh_token,
            src.google_calendar_id,
            src.account_email,
        ),
        None if settings.calendar_mode == "advanced" && !settings.google_refresh_token.is_empty() => (
            settings.google_refresh_token.clone(),
            settings.google_calendar_id.clone(),
            settings.google_account_email.clone(),
        ),
        _ => (String::new(), String::new(), String::new()),
    };

    if settings.google_write_sync
        && !refresh_token.is_empty()
        && !settings.google_client_id.is_empty()
        && !settings.google_client_secret.is_empty()
    {
        if let Ok((event_id, meet_link)) = create_google_event_for(
            state,
            settings,
            &refresh_token,
            &calendar_id,
            &account_email,
            meeting,
            guest_name,
            guest_email,
            topic,
            start_utc,
            end_utc,
        )
        .await
        {
            let video = meet_link.unwrap_or_else(|| fallback_video_url(settings));
            return ProvisionedMeeting {
                video_url: video,
                sync_adapter: "google_oauth".to_string(),
                google_event_id: Some(event_id),
            };
        }
    }

    let video_url = fallback_video_url(settings);
    let adapter = if settings.simple_video_mode == "static" && !settings.static_video_url.is_empty()
    {
        "static_room".to_string()
    } else {
        "ics_jitsi".to_string()
    };

    ProvisionedMeeting {
        video_url,
        sync_adapter: adapter,
        google_event_id: None,
    }
}

pub fn fallback_video_url(settings: &Settings) -> String {
    if settings.simple_video_mode == "static" && !settings.static_video_url.is_empty() {
        settings.static_video_url.clone()
    } else {
        format!("https://meet.jit.si/rustcal-{}", random_hex(5))
    }
}

/// Refreshes external `.ics` busy blocks in Simple Mode when configured.
pub async fn refresh_ics_busy_cache(state: &AppState) -> Result<usize, String> {
    let settings = {
        let db = state.db.lock().map_err(|_| "db lock poisoned".to_string())?;
        db.get_settings().map_err(|e| e.to_string())?
    };

    if settings.ics_busy_url.trim().is_empty() {
        return Ok(0);
    }

    let (status, body, host) = match state
        .outbound
        .get_text(&settings.ics_busy_url, &settings, "ics_busy_sync")
        .await
    {
        Ok(res) => res,
        Err(err) => {
            if let Ok(db) = state.db.lock() {
                let host_only = reqwest::Url::parse(&settings.ics_busy_url)
                    .ok()
                    .and_then(|u| u.host_str().map(str::to_lowercase))
                    .unwrap_or_else(|| "invalid-url".to_string());
                let _ = db.record_outbound_audit(&host_only, "ics_busy_sync", false, 0);
            }
            return Err(err.to_string());
        }
    };

    {
        if let Ok(db) = state.db.lock() {
            let _ = db.record_outbound_audit(&host, "ics_busy_sync", true, status);
        }
    }

    if !(200..300).contains(&status) {
        return Err(format!("ICS feed returned HTTP {status}"));
    }

    let tz = parse_tz(&settings.host_timezone);
    let intervals = parse_busy_intervals(&body, tz);
    let count = intervals.len();
    {
        let mut db = state.db.lock().map_err(|_| "db lock poisoned".to_string())?;
        db.replace_ics_cache(&intervals)
            .map_err(|e| e.to_string())?;
    }
    if let Ok(mut guard) = state.last_external_sync.lock() {
        *guard = Some(Instant::now());
    }
    Ok(count)
}

/// Parses a Google Calendar `freeBusy` JSON response into UTC `(start, end)` intervals.
/// Returns an error if Google reported per-calendar errors inside `calendars.<id>.errors`.
pub fn parse_google_freebusy_response(
    body: &str,
) -> Result<Vec<(DateTime<Utc>, DateTime<Utc>)>, String> {
    let v: serde_json::Value = serde_json::from_str(body).map_err(|e| e.to_string())?;
    let calendars = v
        .get("calendars")
        .and_then(|c| c.as_object())
        .ok_or_else(|| "Google freeBusy response missing 'calendars' object".to_string())?;

    let mut blocks = Vec::new();
    for (cal_id, cal_val) in calendars {
        if let Some(errors) = cal_val.get("errors").and_then(|e| e.as_array()) {
            if !errors.is_empty() {
                let reasons: Vec<String> = errors
                    .iter()
                    .map(|err| {
                        err.get("reason")
                            .and_then(|r| r.as_str())
                            .map(|s| s.to_string())
                            .unwrap_or_else(|| err.to_string())
                    })
                    .collect();
                return Err(format!(
                    "Google freeBusy error for calendar '{cal_id}': {}",
                    reasons.join(", ")
                ));
            }
        }
        if let Some(busy_arr) = cal_val.get("busy").and_then(|b| b.as_array()) {
            for item in busy_arr {
                let Some(start_s) = item.get("start").and_then(|x| x.as_str()) else {
                    continue;
                };
                let Some(end_s) = item.get("end").and_then(|x| x.as_str()) else {
                    continue;
                };
                if let (Ok(s), Ok(e)) = (
                    DateTime::parse_from_rfc3339(start_s),
                    DateTime::parse_from_rfc3339(end_s),
                ) {
                    let s_utc = s.with_timezone(&Utc);
                    let e_utc = e.with_timezone(&Utc);
                    if e_utc > s_utc {
                        blocks.push((s_utc, e_utc));
                    }
                }
            }
        }
    }
    Ok(blocks)
}

/// Refreshes busy intervals from Google Calendar `freeBusy` API into SQLite `busy_blocks` (`google_cache`).
/// Queries two 60-day windows (`[now-1d, now+59d]` and `[now+59d, now+119d]`) to stay safely within Google's 90-day span limit.
pub async fn refresh_google_busy_cache(state: &AppState) -> Result<usize, String> {
    let settings = {
        let db = state.db.lock().map_err(|_| "db lock poisoned".to_string())?;
        db.get_settings().map_err(|e| e.to_string())?
    };

    if settings.google_refresh_token.trim().is_empty()
        || settings.google_client_id.trim().is_empty()
        || settings.google_client_secret.trim().is_empty()
    {
        return Ok(0);
    }

    let access_token = refresh_google_access_token(state, &settings).await?;
    let calendar_id = if settings.google_calendar_id.trim().is_empty() {
        "primary"
    } else {
        settings.google_calendar_id.trim()
    };

    let now = Utc::now();
    let windows = [
        (now - Duration::days(1), now + Duration::days(59)),
        (now + Duration::days(59), now + Duration::days(119)),
    ];

    let mut all_blocks = Vec::new();
    for (w_start, w_end) in windows {
        let payload = json!({
            "timeMin": w_start.to_rfc3339(),
            "timeMax": w_end.to_rfc3339(),
            "items": [{ "id": calendar_id }]
        });
        let (status, body, host) = state
            .outbound
            .post_json(
                "https://www.googleapis.com/calendar/v3/freeBusy",
                &settings,
                Some(&access_token),
                &payload,
                "google_calendar_freebusy",
            )
            .await
            .map_err(|e| e.to_string())?;
        if let Ok(db) = state.db.lock() {
            let _ = db.record_outbound_audit(&host, "google_calendar_freebusy", true, status);
        }
        if !(200..300).contains(&status) {
            return Err(format!("Google freeBusy failed ({status}): {body}"));
        }
        let mut parsed = parse_google_freebusy_response(&body)?;
        all_blocks.append(&mut parsed);
    }

    all_blocks.sort_unstable();
    all_blocks.dedup();
    let count = all_blocks.len();

    {
        let mut db = state.db.lock().map_err(|_| "db lock poisoned".to_string())?;
        db.replace_google_cache(&all_blocks)
            .map_err(|e| e.to_string())?;
    }
    if let Ok(mut guard) = state.last_external_sync.lock() {
        *guard = Some(Instant::now());
    }
    Ok(count)
}

/// Syncs a single connected calendar source (`google_oauth` or `ics`) into `busy_blocks` (`cal:<id>`).
pub async fn refresh_single_calendar_source(
    state: &AppState,
    settings: &Settings,
    src: &CalendarSource,
) -> Result<usize, String> {
    if src.kind == "google_oauth" {
        if src.google_refresh_token.trim().is_empty()
            || settings.google_client_id.trim().is_empty()
            || settings.google_client_secret.trim().is_empty()
        {
            return Err("Google OAuth credentials are missing.".to_string());
        }
        let (access_token, granted_scopes) =
            refresh_google_access_token_with_scopes(state, settings, &src.google_refresh_token)
                .await?;
        if !granted_scopes.is_empty() && granted_scopes != src.oauth_scopes {
            if let Ok(db) = state.db.lock() {
                let _ = db.update_calendar_source_scopes(src.id, &granted_scopes);
            }
        }
        let calendar_id = if src.google_calendar_id.trim().is_empty() {
            "primary"
        } else {
            src.google_calendar_id.trim()
        };
        let now = Utc::now();
        let windows = [
            (now - Duration::days(1), now + Duration::days(59)),
            (now + Duration::days(59), now + Duration::days(119)),
        ];
        let mut all_blocks = Vec::new();
        for (w_start, w_end) in windows {
            let payload = json!({
                "timeMin": w_start.to_rfc3339(),
                "timeMax": w_end.to_rfc3339(),
                "items": [{ "id": calendar_id }]
            });
            let (status, body, host) = state
                .outbound
                .post_json(
                    "https://www.googleapis.com/calendar/v3/freeBusy",
                    settings,
                    Some(&access_token),
                    &payload,
                    "google_calendar_freebusy",
                )
                .await
                .map_err(|e| e.to_string())?;
            if let Ok(db) = state.db.lock() {
                let _ = db.record_outbound_audit(&host, "google_calendar_freebusy", true, status);
            }
            if !(200..300).contains(&status) {
                return Err(format!("Google freeBusy failed ({status})"));
            }
            let mut parsed = parse_google_freebusy_response(&body)?;
            all_blocks.append(&mut parsed);
        }
        all_blocks.sort_unstable();
        all_blocks.dedup();
        let count = all_blocks.len();
        let mut db = state.db.lock().map_err(|_| "db lock poisoned".to_string())?;
        db.replace_calendar_source_cache(src.id, &all_blocks)
            .map_err(|e| e.to_string())?;
        Ok(count)
    } else if src.kind == "ics" {
        if src.ics_url.trim().is_empty() {
            return Ok(0);
        }
        let (status, body, host) = match state
            .outbound
            .get_text(&src.ics_url, settings, "ics_busy_sync")
            .await
        {
            Ok(res) => res,
            Err(err) => {
                if let Ok(db) = state.db.lock() {
                    let host_only = reqwest::Url::parse(&src.ics_url)
                        .ok()
                        .and_then(|u| u.host_str().map(str::to_lowercase))
                        .unwrap_or_else(|| "invalid-url".to_string());
                    let _ = db.record_outbound_audit(&host_only, "ics_busy_sync", false, 0);
                }
                return Err(err.to_string());
            }
        };
        if let Ok(db) = state.db.lock() {
            let _ = db.record_outbound_audit(&host, "ics_busy_sync", true, status);
        }
        if !(200..300).contains(&status) {
            return Err(format!("Calendar feed returned HTTP {status}"));
        }
        let tz = parse_tz(&settings.host_timezone);
        let intervals = parse_busy_intervals(&body, tz);
        let count = intervals.len();
        let mut db = state.db.lock().map_err(|_| "db lock poisoned".to_string())?;
        db.replace_calendar_source_cache(src.id, &intervals)
            .map_err(|e| e.to_string())?;
        Ok(count)
    } else {
        Ok(0)
    }
}

/// Refreshes every enabled calendar source in `calendar_sources` (up to 5).
/// Errors on one calendar are recorded on that source without aborting sibling calendars.
pub async fn refresh_all_calendar_sources(state: &AppState) -> Result<(usize, usize), String> {
    let (settings, sources) = {
        let db = state.db.lock().map_err(|_| "db lock poisoned".to_string())?;
        let settings = db.get_settings().map_err(|e| e.to_string())?;
        let sources = db.list_calendar_sources().map_err(|e| e.to_string())?;
        if !sources.is_empty() {
            let _ = db.clear_legacy_external_caches();
        }
        (settings, sources)
    };

    let mut synced_calendars = 0usize;
    let mut total_events = 0usize;
    let mut first_err: Option<String> = None;

    for src in sources.into_iter().filter(|s| s.check_conflicts) {
        match refresh_single_calendar_source(state, &settings, &src).await {
            Ok(n) => {
                synced_calendars += 1;
                total_events += n;
            }
            Err(err) => {
                if let Ok(db) = state.db.lock() {
                    let _ = db.set_calendar_source_error(src.id, &err);
                }
                if first_err.is_none() {
                    first_err = Some(format!("{}: {err}", src.label));
                }
            }
        }
    }

    if let Ok(mut guard) = state.last_external_sync.lock() {
        *guard = Some(Instant::now());
    }

    if synced_calendars == 0 {
        if let Some(err) = first_err {
            return Err(err);
        }
    }
    Ok((synced_calendars, total_events))
}

/// Triggers a non-blocking background refresh of external busy blocks when the cache is older than `max_age`.
/// Never stalls `GET /:slug` renders on external Google/iCal HTTPS latency; deduplicates concurrent refreshes.
pub fn trigger_external_busy_refresh_background(state: &AppState, max_age: std::time::Duration) {
    if !max_age.is_zero() {
        if let Ok(guard) = state.last_external_sync.lock() {
            if let Some(last) = *guard {
                if last.elapsed() < max_age {
                    return;
                }
            }
        }
    }

    if state
        .external_sync_in_flight
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return;
    }

    let state_clone = state.clone();
    tokio::spawn(async move {
        struct ResetGuard(std::sync::Arc<std::sync::atomic::AtomicBool>);
        impl Drop for ResetGuard {
            fn drop(&mut self) {
                self.0.store(false, Ordering::Release);
            }
        }
        let _guard = ResetGuard(state_clone.external_sync_in_flight.clone());
        ensure_external_busy_fresh(&state_clone, std::time::Duration::ZERO).await;
    });
}

/// Ensures external calendar busy blocks are refreshed if older than `max_age`.
/// Uses a single-flight async lock so concurrent booking requests coalesce instead of flooding external APIs.
pub async fn ensure_external_busy_fresh(state: &AppState, max_age: std::time::Duration) {
    if !max_age.is_zero() {
        if let Ok(guard) = state.last_external_sync.lock() {
            if let Some(last) = *guard {
                if last.elapsed() < max_age {
                    return;
                }
            }
        }
    }

    let _sync_guard = state.external_sync_lock.lock().await;

    if !max_age.is_zero() {
        if let Ok(guard) = state.last_external_sync.lock() {
            if let Some(last) = *guard {
                if last.elapsed() < max_age {
                    return;
                }
            }
        }
    }

    let has_multi_sources = state
        .db
        .lock()
        .ok()
        .and_then(|db| db.list_calendar_sources().ok())
        .map(|v| v.iter().any(|s| s.check_conflicts))
        .unwrap_or(false);

    if has_multi_sources {
        if let Err(err) = refresh_all_calendar_sources(state).await {
            eprintln!("[rustcal] multi-calendar sync warning: {err}");
        }
        return;
    }

    let sync_target = state.db.lock().ok().and_then(|db| {
        let s = db.get_settings().ok()?;
        if s.calendar_mode == "advanced"
            && !s.google_refresh_token.trim().is_empty()
            && !s.google_client_id.trim().is_empty()
            && !s.google_client_secret.trim().is_empty()
        {
            Some("google")
        } else if s.calendar_mode == "simple" && !s.ics_busy_url.trim().is_empty() {
            Some("ics")
        } else {
            None
        }
    });

    match sync_target {
        Some("google") => {
            if let Err(err) = refresh_google_busy_cache(state).await {
                eprintln!("[rustcal] google freeBusy sync warning: {err}");
            }
        }
        Some("ics") => {
            if let Err(err) = refresh_ics_busy_cache(state).await {
                eprintln!("[rustcal] ics busy sync warning: {err}");
            }
        }
        _ => {}
    }
}

/// Auto-discovers `telegram_chat_id` via `getUpdates` when blank and sends a live test ping.
pub async fn verify_and_test_telegram(state: &AppState) -> Result<String, String> {
    let settings = {
        let db = state.db.lock().map_err(|_| "db lock poisoned".to_string())?;
        db.get_settings().map_err(|e| e.to_string())?
    };

    let token = settings.telegram_bot_token.trim();
    if token.is_empty() {
        return Err("Save a Telegram Bot Token first.".to_string());
    }

    let chat_id = if !settings.telegram_chat_id.trim().is_empty() {
        settings.telegram_chat_id.trim().to_string()
    } else {
        let updates_url = format!("https://api.telegram.org/bot{token}/getUpdates");
        let (status, body, host) = state
            .outbound
            .get_text(&updates_url, &settings, "telegram_get_updates")
            .await
            .map_err(|e| e.to_string())?;
        if let Ok(db) = state.db.lock() {
            let _ = db.record_outbound_audit(&host, "telegram_get_updates", true, status);
        }
        if !(200..300).contains(&status) {
            return Err(format!("Telegram getUpdates failed ({status}). Check your Bot Token."));
        }
        let v: serde_json::Value = serde_json::from_str(&body).map_err(|e| e.to_string())?;
        let found = v
            .get("result")
            .and_then(|r| r.as_array())
            .and_then(|arr| {
                arr.iter().rev().find_map(|item| {
                    let chat_val = item
                        .pointer("/message/chat/id")
                        .or_else(|| item.pointer("/my_chat_member/chat/id"))
                        .or_else(|| item.pointer("/edited_message/chat/id"))?;
                    chat_val
                        .as_i64()
                        .map(|n| n.to_string())
                        .or_else(|| chat_val.as_str().map(str::to_string))
                })
            });

        let Some(detected_id) = found else {
            return Err(
                "No chat found yet — open your bot in Telegram, press Start (/start), and click Auto-Detect & Test again."
                    .to_string(),
            );
        };

        if let Ok(db) = state.db.lock() {
            let _ = db.update_notification_channels(
                "",
                "",
                "",
                &settings.smtp_from,
                "",
                &detected_id,
                true,
            );
        }
        detected_id
    };

    let send_url = format!("https://api.telegram.org/bot{token}/sendMessage");
    let payload = json!({
        "chat_id": chat_id,
        "text": format!("[RustCal] Telegram alerts connected for {}.", settings.public_base_url)
    });
    let (status, body, host) = state
        .outbound
        .post_json(&send_url, &settings, None, &payload, "telegram_test_ping")
        .await
        .map_err(|e| e.to_string())?;
    if let Ok(db) = state.db.lock() {
        let _ = db.record_outbound_audit(&host, "telegram_test_ping", true, status);
    }
    if !(200..300).contains(&status) {
        return Err(format!("Telegram sendMessage failed ({status}): {body}"));
    }
    Ok(chat_id)
}

/// Resolves the effective owner email (`host_email` -> write-target calendar email -> legacy `google_account_email`).
pub fn effective_owner_email(settings: &Settings, write_target_email: Option<&str>) -> String {
    if !settings.host_email.trim().is_empty() {
        settings.host_email.trim().to_string()
    } else if let Some(wt) = write_target_email.map(str::trim).filter(|s| !s.is_empty()) {
        wt.to_string()
    } else {
        settings.google_account_email.trim().to_string()
    }
}

/// Resolves recipient emails (guest + effective owner email, falling back to connected Google account email).
pub fn resolve_notification_recipients(settings: &Settings, guest_email: &str) -> Vec<String> {
    resolve_notification_recipients_with_write_target(settings, None, guest_email)
}

/// Resolves recipient emails including multi-calendar write-target Google account email as owner fallback.
pub fn resolve_notification_recipients_with_write_target(
    settings: &Settings,
    write_target_email: Option<&str>,
    guest_email: &str,
) -> Vec<String> {
    let mut recipients = Vec::new();
    let guest = guest_email.trim();
    if !guest.is_empty() {
        recipients.push(guest.to_string());
    }
    let owner = effective_owner_email(settings, write_target_email);
    if !owner.is_empty() && !owner.eq_ignore_ascii_case(guest) {
        recipients.push(owner);
    }
    recipients
}

/// Selects which recipients RustCal itself should email (Resend / SMTP / Gmail OAuth).
/// When Google Calendar (`sendUpdates=all`) already emailed the guest, RustCal skips the guest so
/// they never receive two conflicting `.ics` invites with different UIDs.
pub fn select_rustcal_email_targets(
    recipients: &[String],
    owner_email: &str,
    write_target_email: &str,
    google_emailed_guest: bool,
    is_gmail_oauth_fallback: bool,
) -> Vec<String> {
    if !google_emailed_guest {
        return recipients.to_vec();
    }
    let owner = owner_email.trim();
    if owner.is_empty() {
        return Vec::new();
    }
    let wt = write_target_email.trim();
    if is_gmail_oauth_fallback && !wt.is_empty() && !owner.eq_ignore_ascii_case(wt) {
        // Google Calendar already invited external owner_email as an attendee on the event.
        return Vec::new();
    }
    vec![owner.to_string()]
}

/// Computes the proper `Reply-To` address per recipient:
/// - Owner alerts get `Reply-To: <guest>` so hitting Reply emails the guest.
/// - Guest emails get `Reply-To: <owner>` so hitting Reply emails the host (never guest-to-guest).
pub fn reply_to_for_recipient<'a>(
    recipient: &str,
    owner_email: &'a str,
    guest_email: &'a str,
) -> Option<&'a str> {
    let rec = recipient.trim();
    let owner = owner_email.trim();
    let guest = guest_email.trim();
    if !owner.is_empty() && rec.eq_ignore_ascii_case(owner) {
        if !guest.is_empty() && !guest.eq_ignore_ascii_case(rec) {
            Some(guest)
        } else {
            None
        }
    } else if !owner.is_empty() && !owner.eq_ignore_ascii_case(rec) {
        Some(owner)
    } else {
        None
    }
}

/// Decides whether to attach RustCal's `.ics` file to an email.
/// When Google Calendar already created the native event directly on `write_target_email`,
/// omitting the separate `RC-...` `.ics` from the owner's alert avoids a duplicate calendar entry.
pub fn should_attach_ics(
    recipient: &str,
    write_target_email: &str,
    google_emailed_guest: bool,
) -> bool {
    if !google_emailed_guest {
        return true;
    }
    let wt = write_target_email.trim();
    wt.is_empty() || !recipient.trim().eq_ignore_ascii_case(wt)
}

pub fn ics_mime_type(cancelled: bool) -> &'static str {
    if cancelled {
        "text/calendar; method=CANCEL; charset=utf-8"
    } else {
        "text/calendar; method=REQUEST; charset=utf-8"
    }
}

fn escape_html_text(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
    out
}

/// Minimal, zero-tracker HTML rendering of a plain-text booking notification for `multipart/alternative`.
fn render_plain_as_clean_html(text_body: &str) -> String {
    let mut lines_html = String::new();
    for line in text_body.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            lines_html.push_str("<div style=\"height:10px;\"></div>");
            continue;
        }
        let mut rendered_line = String::new();
        for (i, token) in line.split(' ').enumerate() {
            if i > 0 {
                rendered_line.push(' ');
            }
            if (token.starts_with("https://") || token.starts_with("http://")) && token.len() > 10 {
                let esc = escape_html_text(token);
                rendered_line.push_str(&format!(
                    "<a href=\"{esc}\" style=\"color:#903f00;\">{esc}</a>"
                ));
            } else {
                rendered_line.push_str(&escape_html_text(token));
            }
        }
        lines_html.push_str(&format!("<p style=\"margin:0 0 6px;\">{rendered_line}</p>"));
    }
    format!(
        "<!DOCTYPE html><html><body style=\"font-family:-apple-system,BlinkMacSystemFont,'Segoe UI',Roboto,sans-serif;font-size:14px;line-height:1.5;color:#111827;\">{lines_html}</body></html>"
    )
}

fn sender_message_id_domain(from: &Mailbox) -> String {
    let dom = from.email.domain().trim().to_ascii_lowercase();
    if dom.contains('.')
        && !dom.starts_with('.')
        && !dom.ends_with('.')
        && dom
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.')
    {
        dom
    } else {
        "rustcal.invalid".to_string()
    }
}

/// Builds a standards-compliant RFC 5322 email message with explicit sender-domain `Message-ID`,
/// optional `Reply-To`, `multipart/alternative` (`text/plain` + `text/html` + inline iMIP `text/calendar`),
/// and downloadable `invite.ics` attachment.
pub fn build_rfc5322_notification_email(
    from_addr: &str,
    to_addr: &str,
    reply_to_addr: Option<&str>,
    subject: &str,
    text_body: &str,
    ics_opt: Option<(&str, &str)>,
) -> Result<Message, String> {
    let from: Mailbox = from_addr
        .parse()
        .map_err(|e| format!("invalid from address: {e}"))?;
    let to: Mailbox = to_addr
        .parse()
        .map_err(|e| format!("invalid recipient address: {e}"))?;

    let msg_domain = sender_message_id_domain(&from);
    let msg_id = format!("<{}.{}@{msg_domain}>", Utc::now().timestamp_millis(), random_hex(8));

    let mut builder = Message::builder()
        .from(from)
        .to(to)
        .subject(subject)
        .message_id(Some(msg_id));
    if let Some(rt) = reply_to_addr.map(str::trim).filter(|s| !s.is_empty()) {
        if let Ok(mb) = rt.parse::<Mailbox>() {
            builder = builder.reply_to(mb);
        }
    }

    let html_body = render_plain_as_clean_html(text_body);

    if let Some((ics_content, ics_ct)) = ics_opt {
        let cal_ct: ContentType = ics_ct.parse().map_err(|e| format!("invalid ics mime: {e}"))?;
        let cal_inline = SinglePart::builder()
            .header(cal_ct)
            .body(ics_content.to_string());
        let alt = MultiPart::alternative()
            .singlepart(SinglePart::plain(text_body.to_string()))
            .singlepart(SinglePart::html(html_body))
            .singlepart(cal_inline);
        let attachment = Attachment::new("invite.ics".to_string()).body(
            ics_content.to_string(),
            "application/ics".parse().expect("valid application/ics"),
        );
        builder
            .multipart(MultiPart::mixed().multipart(alt).singlepart(attachment))
            .map_err(|e| e.to_string())
    } else {
        builder
            .multipart(
                MultiPart::alternative()
                    .singlepart(SinglePart::plain(text_body.to_string()))
                    .singlepart(SinglePart::html(html_body)),
            )
            .map_err(|e| e.to_string())
    }
}

fn format_gmail_from_header(host_name: &str, sender_email: &str) -> String {
    let clean_email = sender_email.trim();
    let clean_name: String = host_name
        .trim()
        .chars()
        .filter(|c| !matches!(c, '"' | '<' | '>' | '\r' | '\n'))
        .collect();
    if clean_name.is_empty() {
        clean_email.to_string()
    } else {
        format!("\"{clean_name} via RustCal\" <{clean_email}>")
    }
}

#[allow(clippy::too_many_arguments)]
async fn send_gmail_api_email(
    state: &AppState,
    settings: &Settings,
    source_id: Option<i64>,
    refresh_token: &str,
    sender_email: &str,
    to_addr: &str,
    reply_to_addr: Option<&str>,
    subject: &str,
    text_body: &str,
    ics_opt: Option<(&str, &str)>,
) -> Result<(), String> {
    let (access_token, granted_scopes) =
        refresh_google_access_token_with_scopes(state, settings, refresh_token).await?;
    if let Some(sid) = source_id {
        if !granted_scopes.is_empty() {
            if let Ok(db) = state.db.lock() {
                let _ = db.update_calendar_source_scopes(sid, &granted_scopes);
            }
        }
    }
    if !granted_scopes.is_empty() && !granted_scopes.contains("gmail.send") {
        return Err(
            "Google account needs Gmail Send permission — click Enable Owner Gmail Alerts (Reconnect Google) in Calendars & Mode."
                .to_string(),
        );
    }

    let from_header = if !sender_email.trim().is_empty() {
        format_gmail_from_header(&settings.host_name, sender_email)
    } else {
        format_gmail_from_header(&settings.host_name, to_addr)
    };
    let msg = build_rfc5322_notification_email(
        &from_header,
        to_addr,
        reply_to_addr,
        subject,
        text_body,
        ics_opt,
    )?;
    let raw_b64url = encode_base64url_nopad(&msg.formatted());
    let payload = json!({ "raw": raw_b64url });

    let (status, body, host) = state
        .outbound
        .post_json(
            "https://gmail.googleapis.com/gmail/v1/users/me/messages/send",
            settings,
            Some(&access_token),
            &payload,
            "gmail_send_notification",
        )
        .await
        .map_err(|e| e.to_string())?;
    if let Ok(db) = state.db.lock() {
        let _ = db.record_outbound_audit(&host, "gmail_send_notification", true, status);
    }
    if !(200..300).contains(&status) {
        if status == 403 && (body.contains("accessNotConfigured") || body.contains("SERVICE_DISABLED")) {
            return Err(
                "Gmail API is not enabled in your Google Cloud project yet — enable Gmail API in Google Cloud Console and try again."
                    .to_string(),
            );
        }
        if status == 403
            && (body.contains("insufficientPermissions")
                || body.contains("ACCESS_TOKEN_SCOPE_INSUFFICIENT"))
        {
            return Err(
                "Google account needs Gmail Send permission — click Enable Owner Gmail Alerts (Reconnect Google) in Calendars & Mode."
                    .to_string(),
            );
        }
        return Err(format!("Gmail API send failed ({status}): {body}"));
    }
    Ok(())
}

/// Sends `.ics` email notifications to both guest and owner (Resend API / SMTP / Gmail OAuth),
/// updates/cancels Google Calendar events (`sendUpdates=all`),
/// and dispatches optional Telegram Bot ping to the owner.
pub async fn dispatch_notifications(
    state: AppState,
    settings: Settings,
    booking: Booking,
    meeting: MeetingType,
    kind: NotificationKind,
) {
    let cancelled = kind == NotificationKind::Cancelled;

    // 0. Sync reschedule/cancel to Google Calendar write target when connected
    let write_target = state
        .db
        .lock()
        .ok()
        .and_then(|db| db.get_write_target_google_source().ok().flatten());
    let (wt_id, wt_token, wt_cal_id, wt_email) = match write_target {
        Some(src) => (
            Some(src.id),
            src.google_refresh_token,
            src.google_calendar_id,
            src.account_email,
        ),
        None if settings.calendar_mode == "advanced" && !settings.google_refresh_token.is_empty() => (
            None,
            settings.google_refresh_token.clone(),
            settings.google_calendar_id.clone(),
            settings.google_account_email.clone(),
        ),
        _ => (None, String::new(), String::new(), String::new()),
    };

    if kind != NotificationKind::Booked && settings.google_write_sync && !wt_token.is_empty() {
        if let Some(ref event_id) = booking.google_event_id {
            let _ = update_or_cancel_google_event_for(
                &state,
                &settings,
                &wt_token,
                &wt_cal_id,
                event_id,
                &booking,
                &meeting,
                cancelled,
            )
            .await;
        }
    }

    let ics_content = generate_booking_ics(&booking, &meeting, &settings, cancelled);
    let ics_ct = ics_mime_type(cancelled);
    let subject = match kind {
        NotificationKind::Booked => {
            format!("New Booking: {} with {}", meeting.title, booking.guest_name)
        }
        NotificationKind::Rescheduled => {
            format!("Rescheduled: {} with {}", meeting.title, booking.guest_name)
        }
        NotificationKind::Cancelled => format!(
            "Cancelled: {} with {} ({})",
            meeting.title, booking.guest_name, booking.reference
        ),
    };

    let host_tz = parse_tz(&settings.host_timezone);
    let guest_tz = parse_tz(&booking.guest_timezone);
    let host_time_str = format!(
        "{} – {} {}",
        booking
            .start_utc
            .with_timezone(&host_tz)
            .format("%a, %b %d %Y %H:%M"),
        booking.end_utc.with_timezone(&host_tz).format("%H:%M"),
        settings.host_timezone
    );
    let guest_time_str = format!(
        "{} – {} {}",
        booking
            .start_utc
            .with_timezone(&guest_tz)
            .format("%a, %b %d %Y %H:%M"),
        booking.end_utc.with_timezone(&guest_tz).format("%H:%M"),
        booking.guest_timezone
    );
    let manage_url = format!(
        "{}/b/{}",
        settings.public_base_url.trim_end_matches('/'),
        booking.manage_token
    );

    let time_block = if settings.host_timezone == booking.guest_timezone {
        format!("Time: {host_time_str}")
    } else {
        format!("Guest time: {guest_time_str}\nHost time:  {host_time_str}")
    };

    let intro = match kind {
        NotificationKind::Booked => "A new meeting has been scheduled.",
        NotificationKind::Rescheduled => "This meeting has been rescheduled.",
        NotificationKind::Cancelled => "This meeting has been cancelled.",
    };
    let notes_line = if booking.topic.trim().is_empty() {
        String::new()
    } else {
        format!("Agenda / Notes: {}\n", booking.topic.trim())
    };

    let text_body = format!(
        "{intro}\n\nSession: {} ({} min)\n{}\nHost: {}\nGuest: {} <{}>\n{}Join: {}\nManage / Reschedule / Cancel: {}\n",
        meeting.title,
        meeting.duration_minutes,
        time_block,
        settings.host_name,
        booking.guest_name,
        booking.guest_email,
        notes_line,
        booking.video_url,
        manage_url
    );

    let wt_email_opt = (!wt_email.trim().is_empty()).then_some(wt_email.as_str());
    let owner_email = effective_owner_email(&settings, wt_email_opt);
    let recipients =
        resolve_notification_recipients_with_write_target(&settings, wt_email_opt, &booking.guest_email);
    let google_emailed_guest = settings.google_write_sync && booking.google_event_id.is_some();

    // 1. Resend HTTP API (per-recipient so Reply-To and .ics attachment match each recipient)
    if !settings.resend_api_key.is_empty() && !recipients.is_empty() {
        let from = if settings.smtp_from.is_empty() {
            "RustCal <onboarding@resend.dev>".to_string()
        } else {
            settings.smtp_from.clone()
        };
        let html_body = render_plain_as_clean_html(&text_body);
        let targets = select_rustcal_email_targets(
            &recipients,
            &owner_email,
            &wt_email,
            google_emailed_guest,
            false,
        );
        for addr in &targets {
            let mut payload = json!({
                "from": from,
                "to": [addr],
                "subject": subject,
                "text": text_body,
                "html": html_body,
            });
            if let Some(rt) = reply_to_for_recipient(addr, &owner_email, &booking.guest_email) {
                payload["reply_to"] = json!(rt);
            }
            if should_attach_ics(addr, &wt_email, google_emailed_guest) {
                payload["attachments"] = json!([{
                    "filename": "invite.ics",
                    "content": encode_base64(ics_content.as_bytes()),
                    "content_type": ics_ct
                }]);
            }
            if let Ok((status, _, host)) = state
                .outbound
                .post_json(
                    "https://api.resend.com/emails",
                    &settings,
                    Some(&settings.resend_api_key),
                    &payload,
                    "resend_email",
                )
                .await
            {
                if let Ok(db) = state.db.lock() {
                    let _ = db.record_outbound_audit(&host, "resend_email", true, status);
                }
            }
        }
    } else if !settings.smtp_url.is_empty() {
        // 2. Standard SMTP (e.g. Gmail App Password / Fastmail)
        let targets = select_rustcal_email_targets(
            &recipients,
            &owner_email,
            &wt_email,
            google_emailed_guest,
            false,
        );
        for addr in &targets {
            let reply_to = reply_to_for_recipient(addr, &owner_email, &booking.guest_email);
            let ics_part = should_attach_ics(addr, &wt_email, google_emailed_guest)
                .then_some((ics_content.as_str(), ics_ct));
            let _ = send_smtp_invite(
                &state,
                &settings,
                wt_email_opt,
                addr,
                reply_to,
                &subject,
                &text_body,
                ics_part,
            )
            .await;
        }
    } else if !wt_token.is_empty()
        && !settings.google_client_id.is_empty()
        && !settings.google_client_secret.is_empty()
    {
        // 2b. Native Gmail API delivery using the connected Google OAuth account.
        // Google Calendar `sendUpdates=all` emails external guests (and external owner emails),
        // but silently skips emailing the calendar organizer themselves.
        let gmail_targets = select_rustcal_email_targets(
            &recipients,
            &owner_email,
            &wt_email,
            google_emailed_guest,
            true,
        );

        for addr in gmail_targets {
            let reply_to = reply_to_for_recipient(&addr, &owner_email, &booking.guest_email);
            let ics_part = should_attach_ics(&addr, &wt_email, google_emailed_guest)
                .then_some((ics_content.as_str(), ics_ct));
            if let Err(err) = send_gmail_api_email(
                &state,
                &settings,
                wt_id,
                &wt_token,
                &wt_email,
                &addr,
                reply_to,
                &subject,
                &text_body,
                ics_part,
            )
            .await
            {
                eprintln!("[rustcal] gmail notification warning: {err}");
            }
        }
    }

    // 3. Telegram Bot Ping to Host
    if settings.telegram_enabled
        && !settings.telegram_bot_token.is_empty()
        && !settings.telegram_chat_id.is_empty()
    {
        let tg_url = format!(
            "https://api.telegram.org/bot{}/sendMessage",
            settings.telegram_bot_token
        );
        let tg_tag = match kind {
            NotificationKind::Booked => "[New Booking]",
            NotificationKind::Rescheduled => "[Rescheduled]",
            NotificationKind::Cancelled => "[Cancelled]",
        };
        let tg_notes = if booking.topic.trim().is_empty() {
            String::new()
        } else {
            format!("\nNotes: {}", booking.topic.trim())
        };
        let msg = format!(
            "{} {}\nGuest: {} ({})\nWhen: {}{}\nLink: {}",
            tg_tag,
            meeting.title,
            booking.guest_name,
            booking.guest_email,
            host_time_str,
            tg_notes,
            booking.video_url
        );
        let payload = json!({
            "chat_id": settings.telegram_chat_id,
            "text": msg
        });
        if let Ok((status, _, host)) = state
            .outbound
            .post_json(&tg_url, &settings, None, &payload, "telegram_ping")
            .await
        {
            if let Ok(db) = state.db.lock() {
                let _ = db.record_outbound_audit(&host, "telegram_ping", true, status);
            }
        }
    }
}

/// Sends a live test email to the owner using whichever channel is active (Resend -> SMTP -> Gmail OAuth).
pub async fn send_test_owner_email(state: &AppState) -> Result<String, String> {
    let (settings, write_target) = {
        let db = state.db.lock().map_err(|_| "db lock poisoned".to_string())?;
        let settings = db.get_settings().map_err(|e| e.to_string())?;
        let wt = db
            .get_write_target_google_source()
            .map_err(|e| e.to_string())?;
        (settings, wt)
    };

    let wt_email = write_target
        .as_ref()
        .map(|s| s.account_email.as_str())
        .filter(|s| !s.trim().is_empty());
    let owner_email = effective_owner_email(&settings, wt_email);
    if owner_email.is_empty() {
        return Err("Enter an Owner Email first (or connect a Google account).".to_string());
    }

    let subject = format!(
        "[RustCal] Test booking alert for {}",
        settings.public_base_url.trim_end_matches('/')
    );
    let body = format!(
        "Owner email alerts are working for {}.\n\nWhenever a guest books, reschedules, or cancels a meeting, RustCal will email this inbox immediately.\n",
        settings.public_base_url.trim_end_matches('/')
    );

    if !settings.resend_api_key.is_empty() {
        let from = if settings.smtp_from.is_empty() {
            "RustCal <onboarding@resend.dev>".to_string()
        } else {
            settings.smtp_from.clone()
        };
        let payload = json!({
            "from": from,
            "to": [owner_email],
            "subject": subject,
            "text": body
        });
        let (status, resp_body, host) = state
            .outbound
            .post_json(
                "https://api.resend.com/emails",
                &settings,
                Some(&settings.resend_api_key),
                &payload,
                "resend_test_email",
            )
            .await
            .map_err(|e| e.to_string())?;
        if let Ok(db) = state.db.lock() {
            let _ = db.record_outbound_audit(&host, "resend_test_email", true, status);
        }
        if !(200..300).contains(&status) {
            return Err(format!("Resend test failed ({status}): {resp_body}"));
        }
        return Ok(format!("Test email sent to {owner_email} via Resend."));
    }

    if !settings.smtp_url.is_empty() {
        send_smtp_invite(
            state,
            &settings,
            wt_email,
            &owner_email,
            None,
            &subject,
            &body,
            None,
        )
        .await?;
        return Ok(format!("Test email sent to {owner_email} via SMTP."));
    }

    let (wt_id, wt_token, sender_email) = match write_target {
        Some(src) => (Some(src.id), src.google_refresh_token, src.account_email),
        None if !settings.google_refresh_token.is_empty() => (
            None,
            settings.google_refresh_token.clone(),
            settings.google_account_email.clone(),
        ),
        _ => (None, String::new(), String::new()),
    };
    if !wt_token.is_empty()
        && !settings.google_client_id.is_empty()
        && !settings.google_client_secret.is_empty()
    {
        send_gmail_api_email(
            state,
            &settings,
            wt_id,
            &wt_token,
            &sender_email,
            &owner_email,
            None,
            &subject,
            &body,
            None,
        )
        .await?;
        return Ok(format!("Test email sent to {owner_email} via Gmail OAuth."));
    }

    Err(
        "No email sender configured yet. Connect Google with Gmail Send permission, or add a Resend API Key / SMTP URL."
            .to_string(),
    )
}

/// Canonical Cloudflare Turnstile server-side Siteverify verification.
/// Fails closed on network errors, non-2xx responses, invalid JSON, action/hostname mismatches, or replays.
pub async fn verify_turnstile_token(
    state: &AppState,
    settings: &Settings,
    token: &str,
    remote_ip: Option<IpAddr>,
    expected_action: &str,
) -> Result<(), String> {
    let trimmed = token.trim();
    if trimmed.is_empty() || trimmed.len() > 2048 {
        return Err("Missing or invalid Turnstile token".to_string());
    }
    let expected_hostnames = settings.expected_turnstile_hostnames();
    if expected_hostnames.is_empty() {
        return Err("No expected Turnstile hostnames configured".to_string());
    }
    if state.security.is_turnstile_token_used(trimmed) {
        return Err("Turnstile token already redeemed".to_string());
    }

    let secret = settings.turnstile_secret_key.trim();
    let ip_str = remote_ip.map(|ip| ip.to_string());
    let mut form: Vec<(&str, &str)> = vec![("secret", secret), ("response", trimmed)];
    if let Some(ref ip_s) = ip_str {
        form.push(("remoteip", ip_s.as_str()));
    }

    let (status, body, host) = state
        .outbound
        .post_form(
            "https://challenges.cloudflare.com/turnstile/v0/siteverify",
            settings,
            &form,
            "turnstile_siteverify",
        )
        .await
        .map_err(|e| format!("Turnstile siteverify request failed: {e}"))?;

    if let Ok(db) = state.db.lock() {
        let _ = db.record_outbound_audit(&host, "turnstile_siteverify", true, status);
    }

    if !(200..300).contains(&status) {
        return Err(format!("Turnstile siteverify HTTP {status}"));
    }

    crate::security::validate_turnstile_siteverify_response(
        &body,
        expected_action,
        &expected_hostnames,
    )?;

    if !state.security.mark_turnstile_token_used(trimmed) {
        return Err("Turnstile token already redeemed".to_string());
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn send_smtp_invite(
    state: &AppState,
    settings: &Settings,
    write_target_email: Option<&str>,
    to_addr: &str,
    reply_to_addr: Option<&str>,
    subject: &str,
    text_body: &str,
    ics_opt: Option<(&str, &str)>,
) -> Result<(), String> {
    let parsed_smtp = reqwest::Url::parse(settings.smtp_url.trim())
        .map_err(|_| "Invalid SMTP URL".to_string())?;
    let scheme = parsed_smtp.scheme();
    if scheme != "smtp" && scheme != "smtps" {
        return Err("SMTP URL must use smtp:// or smtps://".to_string());
    }
    let smtp_host = parsed_smtp
        .host_str()
        .ok_or_else(|| "SMTP URL missing host".to_string())?
        .to_ascii_lowercase();
    let smtp_port = parsed_smtp
        .port()
        .unwrap_or(if scheme == "smtps" { 465 } else { 587 });
    if let Err(err) = crate::outbound::resolve_and_verify_public_host(&smtp_host, smtp_port).await {
        if let Ok(db) = state.db.lock() {
            let _ = db.record_outbound_audit(&smtp_host, "smtp_email", false, 0);
        }
        return Err(format!("SMTP host denied by security policy: {err}"));
    }

    let fallback_from = effective_owner_email(settings, write_target_email);
    let from_str = if settings.smtp_from.trim().is_empty() {
        fallback_from.as_str()
    } else {
        settings.smtp_from.trim()
    };
    let email = build_rfc5322_notification_email(
        from_str,
        to_addr,
        reply_to_addr,
        subject,
        text_body,
        ics_opt,
    )?;

    let mailer: AsyncSmtpTransport<Tokio1Executor> =
        AsyncSmtpTransport::<Tokio1Executor>::from_url(&settings.smtp_url)
            .map_err(|e| e.to_string())?
            .build();
    match mailer.send(email).await {
        Ok(_) => {
            if let Ok(db) = state.db.lock() {
                let _ = db.record_outbound_audit(&smtp_host, "smtp_email", true, 250);
            }
            Ok(())
        }
        Err(e) => {
            if let Ok(db) = state.db.lock() {
                let _ = db.record_outbound_audit(&smtp_host, "smtp_email", true, 550);
            }
            Err(e.to_string())
        }
    }
}

pub fn google_oauth_authorize_url(settings: &Settings, state_nonce: &str) -> String {
    let redirect = format!(
        "{}/admin/google/callback",
        settings.public_base_url.trim_end_matches('/')
    );
    let scopes = "https://www.googleapis.com/auth/calendar.events https://www.googleapis.com/auth/calendar.readonly https://www.googleapis.com/auth/gmail.send https://www.googleapis.com/auth/userinfo.email";
    format!(
        "https://accounts.google.com/o/oauth2/v2/auth?client_id={}&redirect_uri={}&response_type=code&scope={}&access_type=offline&prompt={}&state={}",
        urlencoding::encode(&settings.google_client_id),
        urlencoding::encode(&redirect),
        urlencoding::encode(scopes),
        urlencoding::encode("consent select_account"),
        urlencoding::encode(state_nonce),
    )
}

pub async fn exchange_google_code(
    state: &AppState,
    settings: &Settings,
    code: &str,
) -> Result<(String, String, String), String> {
    let redirect = format!(
        "{}/admin/google/callback",
        settings.public_base_url.trim_end_matches('/')
    );
    let form = [
        ("code", code),
        ("client_id", settings.google_client_id.as_str()),
        ("client_secret", settings.google_client_secret.as_str()),
        ("redirect_uri", redirect.as_str()),
        ("grant_type", "authorization_code"),
    ];
    let (status, body, host) = state
        .outbound
        .post_form(
            "https://oauth2.googleapis.com/token",
            settings,
            &form,
            "google_oauth_exchange",
        )
        .await
        .map_err(|e| e.to_string())?;
    if let Ok(db) = state.db.lock() {
        let _ = db.record_outbound_audit(&host, "google_oauth_exchange", true, status);
    }
    if !(200..300).contains(&status) {
        return Err(format!("Google token exchange failed ({status}): {body}"));
    }
    let v: serde_json::Value = serde_json::from_str(&body).map_err(|e| e.to_string())?;
    let refresh_token = v
        .get("refresh_token")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();
    let access_token = v
        .get("access_token")
        .and_then(|x| x.as_str())
        .unwrap_or("");
    let granted_scopes = v
        .get("scope")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();

    let mut email = settings.host_email.clone();
    if !access_token.is_empty() {
        if let Ok((st, info_body, info_host)) = state
            .outbound
            .get_json_bearer(
                "https://www.googleapis.com/oauth2/v2/userinfo",
                settings,
                access_token,
                "google_userinfo",
            )
            .await
        {
            if let Ok(db) = state.db.lock() {
                let _ = db.record_outbound_audit(&info_host, "google_userinfo", true, st);
            }
            if let Ok(info) = serde_json::from_str::<serde_json::Value>(&info_body) {
                if let Some(em) = info.get("email").and_then(|e| e.as_str()) {
                    email = em.to_string();
                }
            }
        }
    }

    if refresh_token.is_empty() {
        return Err("Google did not return a refresh_token; re-consent required".to_string());
    }
    Ok((refresh_token, email, granted_scopes))
}

async fn refresh_google_access_token(
    state: &AppState,
    settings: &Settings,
) -> Result<String, String> {
    refresh_google_access_token_for(state, settings, &settings.google_refresh_token).await
}

async fn refresh_google_access_token_for(
    state: &AppState,
    settings: &Settings,
    refresh_token: &str,
) -> Result<String, String> {
    refresh_google_access_token_with_scopes(state, settings, refresh_token)
        .await
        .map(|(token, _)| token)
}

async fn refresh_google_access_token_with_scopes(
    state: &AppState,
    settings: &Settings,
    refresh_token: &str,
) -> Result<(String, String), String> {
    let form = [
        ("client_id", settings.google_client_id.as_str()),
        ("client_secret", settings.google_client_secret.as_str()),
        ("refresh_token", refresh_token),
        ("grant_type", "refresh_token"),
    ];
    let (status, body, host) = state
        .outbound
        .post_form(
            "https://oauth2.googleapis.com/token",
            settings,
            &form,
            "google_token_refresh",
        )
        .await
        .map_err(|e| e.to_string())?;
    if let Ok(db) = state.db.lock() {
        let _ = db.record_outbound_audit(&host, "google_token_refresh", true, status);
    }
    if !(200..300).contains(&status) {
        return Err(format!("Google token refresh failed ({status})"));
    }
    let v: serde_json::Value = serde_json::from_str(&body).map_err(|e| e.to_string())?;
    let token = v
        .get("access_token")
        .and_then(|x| x.as_str())
        .map(|s| s.to_string())
        .ok_or_else(|| "missing access_token".to_string())?;
    let scopes = v
        .get("scope")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();
    Ok((token, scopes))
}

#[allow(clippy::too_many_arguments)]
async fn create_google_event_for(
    state: &AppState,
    settings: &Settings,
    refresh_token: &str,
    google_calendar_id: &str,
    account_email: &str,
    meeting: &MeetingType,
    guest_name: &str,
    guest_email: &str,
    topic: &str,
    start_utc: DateTime<Utc>,
    end_utc: DateTime<Utc>,
) -> Result<(String, Option<String>), String> {
    let access_token = refresh_google_access_token_for(state, settings, refresh_token).await?;
    let cal_str = if google_calendar_id.trim().is_empty() {
        "primary"
    } else {
        google_calendar_id.trim()
    };
    let cal_id = urlencoding::encode(cal_str);
    let url = if settings.google_auto_meet {
        format!(
            "https://www.googleapis.com/calendar/v3/calendars/{cal_id}/events?conferenceDataVersion=1&sendUpdates=all"
        )
    } else {
        format!(
            "https://www.googleapis.com/calendar/v3/calendars/{cal_id}/events?sendUpdates=all"
        )
    };

    let mut attendees = vec![json!({ "email": guest_email, "displayName": guest_name })];
    let owner_email = effective_owner_email(
        settings,
        (!account_email.trim().is_empty()).then_some(account_email),
    );
    if !owner_email.is_empty()
        && !owner_email.eq_ignore_ascii_case(guest_email)
        && !owner_email.eq_ignore_ascii_case(account_email.trim())
    {
        attendees.push(json!({
            "email": owner_email,
            "displayName": settings.host_name,
            "responseStatus": "accepted"
        }));
    }

    let mut payload = json!({
        "summary": format!("{} — {}", meeting.title, guest_name),
        "description": topic,
        "start": { "dateTime": start_utc.to_rfc3339() },
        "end": { "dateTime": end_utc.to_rfc3339() },
        "attendees": attendees,
    });

    if settings.google_auto_meet {
        payload["conferenceData"] = json!({
            "createRequest": {
                "requestId": format!("rustcal-{}", random_hex(8)),
                "conferenceSolutionKey": { "type": "hangoutsMeet" }
            }
        });
    }

    let (status, body, host) = state
        .outbound
        .post_json(
            &url,
            settings,
            Some(&access_token),
            &payload,
            "google_calendar_create_event",
        )
        .await
        .map_err(|e| e.to_string())?;
    if let Ok(db) = state.db.lock() {
        let _ = db.record_outbound_audit(&host, "google_calendar_create_event", true, status);
    }
    if !(200..300).contains(&status) {
        return Err(format!("Google Calendar insert failed ({status}): {body}"));
    }

    let v: serde_json::Value = serde_json::from_str(&body).map_err(|e| e.to_string())?;
    let event_id = v
        .get("id")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();
    let meet_link = v
        .get("hangoutLink")
        .and_then(|x| x.as_str())
        .map(|s| s.to_string());
    Ok((event_id, meet_link))
}

#[allow(clippy::too_many_arguments)]
async fn update_or_cancel_google_event_for(
    state: &AppState,
    settings: &Settings,
    refresh_token: &str,
    google_calendar_id: &str,
    event_id: &str,
    booking: &Booking,
    meeting: &MeetingType,
    cancelled: bool,
) -> Result<(), String> {
    let access_token = refresh_google_access_token_for(state, settings, refresh_token).await?;
    let cal_str = if google_calendar_id.trim().is_empty() {
        "primary"
    } else {
        google_calendar_id.trim()
    };
    let cal_id = urlencoding::encode(cal_str);
    let ev_id = urlencoding::encode(event_id);
    let url = format!(
        "https://www.googleapis.com/calendar/v3/calendars/{cal_id}/events/{ev_id}?sendUpdates=all"
    );

    if cancelled {
        let (status, _, host) = state
            .outbound
            .delete_bearer(&url, settings, &access_token, "google_calendar_cancel_event")
            .await
            .map_err(|e| e.to_string())?;
        if let Ok(db) = state.db.lock() {
            let _ = db.record_outbound_audit(&host, "google_calendar_cancel_event", true, status);
        }
    } else {
        let payload = json!({
            "summary": format!("{} — {}", meeting.title, booking.guest_name),
            "start": { "dateTime": booking.start_utc.to_rfc3339() },
            "end": { "dateTime": booking.end_utc.to_rfc3339() }
        });
        let (status, _, host) = state
            .outbound
            .patch_json(
                &url,
                settings,
                &access_token,
                &payload,
                "google_calendar_update_event",
            )
            .await
            .map_err(|e| e.to_string())?;
        if let Ok(db) = state.db.lock() {
            let _ = db.record_outbound_audit(&host, "google_calendar_update_event", true, status);
        }
    }
    Ok(())
}

/// Pushes upcoming confirmed bookings that have no `google_event_id` into the write-target Google Calendar.
pub async fn sync_existing_bookings_to_google(state: &AppState) -> Result<usize, String> {
    let (settings, write_target, unsynced, meetings) = {
        let db = state.db.lock().map_err(|_| "db lock poisoned".to_string())?;
        let settings = db.get_settings().map_err(|e| e.to_string())?;
        let write_target = db
            .get_write_target_google_source()
            .map_err(|e| e.to_string())?;
        let unsynced = db
            .list_unsynced_upcoming_bookings()
            .map_err(|e| e.to_string())?;
        let meetings = db.list_meeting_types().map_err(|e| e.to_string())?;
        (settings, write_target, unsynced, meetings)
    };

    let (refresh_token, cal_id, account_email) = match write_target {
        Some(src) => (
            src.google_refresh_token,
            src.google_calendar_id,
            src.account_email,
        ),
        None if !settings.google_refresh_token.is_empty() => (
            settings.google_refresh_token.clone(),
            settings.google_calendar_id.clone(),
            settings.google_account_email.clone(),
        ),
        _ => return Err("Google Calendar is not connected yet".to_string()),
    };

    let mut synced = 0usize;
    for booking in unsynced {
        let meeting = meetings
            .iter()
            .find(|m| m.slug == booking.meeting_slug)
            .cloned()
            .unwrap_or(MeetingType {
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
        if let Ok((event_id, meet_link)) = create_google_event_for(
            state,
            &settings,
            &refresh_token,
            &cal_id,
            &account_email,
            &meeting,
            &booking.guest_name,
            &booking.guest_email,
            &booking.topic,
            booking.start_utc,
            booking.end_utc,
        )
        .await
        {
            if let Ok(db) = state.db.lock() {
                let _ = db.update_booking_google_sync(
                    booking.id,
                    &event_id,
                    meet_link.as_deref(),
                );
            }
            synced += 1;
        }
    }

    Ok(synced)
}

mod base64_mini {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

    pub fn encode_base64(input: &[u8]) -> String {
        let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
        for chunk in input.chunks(3) {
            let b0 = chunk[0] as u32;
            let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
            let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
            let n = (b0 << 16) | (b1 << 8) | b2;
            out.push(TABLE[((n >> 18) & 63) as usize] as char);
            out.push(TABLE[((n >> 12) & 63) as usize] as char);
            if chunk.len() > 1 {
                out.push(TABLE[((n >> 6) & 63) as usize] as char);
            } else {
                out.push('=');
            }
            if chunk.len() > 2 {
                out.push(TABLE[(n & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
        out
    }

    pub fn encode_base64url_nopad(input: &[u8]) -> String {
        encode_base64(input)
            .trim_end_matches('=')
            .replace('+', "-")
            .replace('/', "_")
    }
}

use std::time::Instant;

use base64_mini::encode_base64;
use chrono::{DateTime, Duration, Utc};
use lettre::message::{Attachment, MultiPart, SinglePart};
use lettre::{AsyncSmtpTransport, AsyncTransport, Message, Tokio1Executor};
use serde_json::json;

use crate::db::{random_hex, Booking, MeetingType, Settings};
use crate::ics::{generate_booking_ics, parse_busy_intervals};
use crate::slots::parse_tz;
use crate::AppState;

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
    if settings.calendar_mode == "advanced"
        && settings.google_write_sync
        && !settings.google_refresh_token.is_empty()
        && !settings.google_client_id.is_empty()
        && !settings.google_client_secret.is_empty()
    {
        if let Ok((event_id, meet_link)) = create_google_event(
            state,
            settings,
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
                let _ = db.record_outbound_audit(&settings.ics_busy_url, "ics_busy_sync", false, 0);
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

/// Ensures external calendar busy blocks (`google_cache` in Advanced Mode or `ics_cache` in Simple Mode)
/// are refreshed if older than `max_age`. Fails soft on network hiccups, falling back to cached SQLite blocks.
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

/// Resolves recipient emails (guest + effective owner email, falling back to connected Google account email).
pub fn resolve_notification_recipients(settings: &Settings, guest_email: &str) -> Vec<String> {
    let mut recipients = Vec::new();
    let guest = guest_email.trim();
    if !guest.is_empty() {
        recipients.push(guest.to_string());
    }
    let owner = if !settings.host_email.trim().is_empty() {
        settings.host_email.trim()
    } else {
        settings.google_account_email.trim()
    };
    if !owner.is_empty() && !owner.eq_ignore_ascii_case(guest) {
        recipients.push(owner.to_string());
    }
    recipients
}

pub fn ics_mime_type(cancelled: bool) -> &'static str {
    if cancelled {
        "text/calendar; method=CANCEL; charset=utf-8"
    } else {
        "text/calendar; method=REQUEST; charset=utf-8"
    }
}

/// Sends `.ics` email notifications to both guest and owner (Resend API / SMTP),
/// updates/cancels Google Calendar events in Advanced Mode (`sendUpdates=all`),
/// and dispatches optional Telegram Bot ping to the owner.
pub async fn dispatch_notifications(
    state: AppState,
    settings: Settings,
    booking: Booking,
    meeting: MeetingType,
    cancelled: bool,
) {
    // 0. In Advanced Mode, sync reschedule/cancel to Google Calendar so Google also updates/cancels invites
    if settings.calendar_mode == "advanced"
        && settings.google_write_sync
        && !settings.google_refresh_token.is_empty()
    {
        if let Some(ref event_id) = booking.google_event_id {
            let _ = update_or_cancel_google_event(
                &state,
                &settings,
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
    let subject = if cancelled {
        format!("Cancelled: {} ({})", meeting.title, booking.reference)
    } else {
        format!("Confirmed: {} with {}", meeting.title, settings.host_name)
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

    let text_body = format!(
        "{}\n\nSession: {} ({} min)\n{}\nHost: {}\nGuest: {} <{}>\nJoin: {}\nManage / Reschedule / Cancel: {}\n",
        if cancelled {
            "This meeting has been cancelled."
        } else {
            "Your meeting is confirmed."
        },
        meeting.title,
        meeting.duration_minutes,
        time_block,
        settings.host_name,
        booking.guest_name,
        booking.guest_email,
        booking.video_url,
        manage_url
    );

    let recipients = resolve_notification_recipients(&settings, &booking.guest_email);

    // 1. Resend HTTP API (sends to both invitee and owner)
    if !settings.resend_api_key.is_empty() && !recipients.is_empty() {
        let from = if settings.smtp_from.is_empty() {
            "RustCal <onboarding@resend.dev>".to_string()
        } else {
            settings.smtp_from.clone()
        };
        let payload = json!({
            "from": from,
            "to": recipients,
            "subject": subject,
            "text": text_body,
            "attachments": [{
                "filename": "invite.ics",
                "content": encode_base64(ics_content.as_bytes()),
                "content_type": ics_ct
            }]
        });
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
    } else if !settings.smtp_url.is_empty() {
        // 2. Standard SMTP (e.g. Gmail App Password / Fastmail) — sends to both invitee and owner
        for addr in &recipients {
            let _ = send_smtp_invite(
                &settings,
                addr,
                &subject,
                &text_body,
                &ics_content,
                ics_ct,
            )
            .await;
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
        let msg = format!(
            "{} {}\nGuest: {} ({})\nWhen: {}\nLink: {}",
            if cancelled {
                "[Cancelled]"
            } else {
                "[New Booking]"
            },
            meeting.title,
            booking.guest_name,
            booking.guest_email,
            host_time_str,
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

async fn send_smtp_invite(
    settings: &Settings,
    to_addr: &str,
    subject: &str,
    text_body: &str,
    ics_content: &str,
    ics_ct: &str,
) -> Result<(), String> {
    let from_str = if settings.smtp_from.is_empty() {
        &settings.host_email
    } else {
        &settings.smtp_from
    };
    let from = from_str.parse().map_err(|e| format!("invalid from: {e}"))?;
    let to = to_addr.parse().map_err(|e| format!("invalid to: {e}"))?;

    let attachment = Attachment::new("invite.ics".to_string()).body(
        ics_content.to_string(),
        ics_ct.parse().expect("valid content type"),
    );

    let email = Message::builder()
        .from(from)
        .to(to)
        .subject(subject)
        .multipart(
            MultiPart::mixed()
                .singlepart(SinglePart::plain(text_body.to_string()))
                .singlepart(attachment),
        )
        .map_err(|e| e.to_string())?;

    let mailer: AsyncSmtpTransport<Tokio1Executor> =
        AsyncSmtpTransport::<Tokio1Executor>::from_url(&settings.smtp_url)
            .map_err(|e| e.to_string())?
            .build();
    mailer.send(email).await.map_err(|e| e.to_string())?;
    Ok(())
}

pub fn google_oauth_authorize_url(settings: &Settings, state_nonce: &str) -> String {
    let redirect = format!(
        "{}/admin/google/callback",
        settings.public_base_url.trim_end_matches('/')
    );
    let scopes = "https://www.googleapis.com/auth/calendar.events https://www.googleapis.com/auth/calendar.readonly https://www.googleapis.com/auth/userinfo.email";
    format!(
        "https://accounts.google.com/o/oauth2/v2/auth?client_id={}&redirect_uri={}&response_type=code&scope={}&access_type=offline&prompt=consent&state={}",
        urlencoding::encode(&settings.google_client_id),
        urlencoding::encode(&redirect),
        urlencoding::encode(scopes),
        urlencoding::encode(state_nonce),
    )
}

pub async fn exchange_google_code(
    state: &AppState,
    settings: &Settings,
    code: &str,
) -> Result<(String, String), String> {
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
    Ok((refresh_token, email))
}

async fn refresh_google_access_token(
    state: &AppState,
    settings: &Settings,
) -> Result<String, String> {
    let form = [
        ("client_id", settings.google_client_id.as_str()),
        ("client_secret", settings.google_client_secret.as_str()),
        ("refresh_token", settings.google_refresh_token.as_str()),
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
    v.get("access_token")
        .and_then(|x| x.as_str())
        .map(|s| s.to_string())
        .ok_or_else(|| "missing access_token".to_string())
}

#[allow(clippy::too_many_arguments)]
async fn create_google_event(
    state: &AppState,
    settings: &Settings,
    meeting: &MeetingType,
    guest_name: &str,
    guest_email: &str,
    topic: &str,
    start_utc: DateTime<Utc>,
    end_utc: DateTime<Utc>,
) -> Result<(String, Option<String>), String> {
    let access_token = refresh_google_access_token(state, settings).await?;
    let cal_id = urlencoding::encode(&settings.google_calendar_id);
    let url = if settings.google_auto_meet {
        format!(
            "https://www.googleapis.com/calendar/v3/calendars/{cal_id}/events?conferenceDataVersion=1&sendUpdates=all"
        )
    } else {
        format!(
            "https://www.googleapis.com/calendar/v3/calendars/{cal_id}/events?sendUpdates=all"
        )
    };

    let mut payload = json!({
        "summary": format!("{} — {}", meeting.title, guest_name),
        "description": topic,
        "start": { "dateTime": start_utc.to_rfc3339() },
        "end": { "dateTime": end_utc.to_rfc3339() },
        "attendees": [{ "email": guest_email, "displayName": guest_name }],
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

async fn update_or_cancel_google_event(
    state: &AppState,
    settings: &Settings,
    event_id: &str,
    booking: &Booking,
    meeting: &MeetingType,
    cancelled: bool,
) -> Result<(), String> {
    let access_token = refresh_google_access_token(state, settings).await?;
    let cal_id = urlencoding::encode(&settings.google_calendar_id);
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

/// Pushes upcoming confirmed SQLite bookings that have no `google_event_id` into Google Calendar.
pub async fn sync_existing_bookings_to_google(state: &AppState) -> Result<usize, String> {
    let (settings, unsynced, meetings) = {
        let db = state.db.lock().map_err(|_| "db lock poisoned".to_string())?;
        let settings = db.get_settings().map_err(|e| e.to_string())?;
        let unsynced = db
            .list_unsynced_upcoming_bookings()
            .map_err(|e| e.to_string())?;
        let meetings = db.list_meeting_types().map_err(|e| e.to_string())?;
        (settings, unsynced, meetings)
    };

    if settings.google_refresh_token.is_empty() {
        return Err("Google OAuth is not connected yet".to_string());
    }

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
            });
        if let Ok((event_id, meet_link)) = create_google_event(
            state,
            &settings,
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
}

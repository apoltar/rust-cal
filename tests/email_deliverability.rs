//! Regression tests for email deliverability:
//! 1. Sender-domain Message-ID (no bare container hostname / @localhost)
//! 2. iMIP multipart/mixed -> multipart/alternative (text/plain, text/html, inline text/calendar) + invite.ics
//! 3. Domain-qualified ICS UID & ORGANIZER fallback from public_base_url
//! 4. Deduplicated guest invites & correct per-recipient Reply-To when Google Calendar is active

use chrono::{Duration, TimeZone, Utc};
use rustcal::db::{Database, NewBookingRequest};
use rustcal::ics::{generate_booking_ics, ics_domain_from_settings};
use rustcal::providers::{
    build_rfc5322_notification_email, ics_mime_type, reply_to_for_recipient,
    select_rustcal_email_targets, should_attach_ics,
};

#[test]
fn rfc5322_email_sets_sender_domain_message_id_and_multipart_alternative_calendar() {
    let ics = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nMETHOD:REQUEST\r\nBEGIN:VEVENT\r\nUID:RC-1@cal.killrate.wiki\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
    let msg = build_rfc5322_notification_email(
        "\"Alexey via RustCal\" <apoltar@gmail.com>",
        "guest@company.com",
        Some("apoltar@gmail.com"),
        "New Booking: Architecture Sync with Guest",
        "A new meeting has been scheduled.\nJoin: https://meet.google.com/abc-defg-hij\n",
        Some((ics, ics_mime_type(false))),
    )
    .expect("valid RFC 5322 message");

    let raw = String::from_utf8(msg.formatted()).expect("valid utf8");

    // 1. Message-ID must be explicitly set using the sender's domain (not bare Docker hostname)
    let msg_id_line = raw
        .lines()
        .find(|l| l.to_ascii_lowercase().starts_with("message-id:"))
        .expect("Message-ID header present");
    assert!(
        msg_id_line.contains("@gmail.com>"),
        "Message-ID must use sender domain @gmail.com, got: {msg_id_line}"
    );

    // 2. MIME structure: multipart/mixed wrapping multipart/alternative (plain + html + inline text/calendar) + invite.ics
    let lower = raw.to_ascii_lowercase();
    assert!(lower.contains("multipart/mixed"), "expected multipart/mixed:\n{raw}");
    assert!(
        lower.contains("multipart/alternative"),
        "expected multipart/alternative for text/html/calendar:\n{raw}"
    );
    assert!(lower.contains("text/plain"), "expected text/plain part:\n{raw}");
    assert!(lower.contains("text/html"), "expected text/html part:\n{raw}");
    assert!(
        lower.contains("text/calendar") && lower.contains("method=request"),
        "expected inline text/calendar; method=REQUEST part:\n{raw}"
    );
    assert!(
        raw.contains("invite.ics"),
        "expected downloadable invite.ics attachment:\n{raw}"
    );

    // Plain notification without .ics must still carry sender-domain Message-ID + text/html alternative
    let plain_msg = build_rfc5322_notification_email(
        "\"Alexey via RustCal\" <owner@killrate.wiki>",
        "owner@killrate.wiki",
        Some("guest@company.com"),
        "New Booking: Sync",
        "A new meeting has been scheduled.\nManage: https://cal.killrate.wiki/b/abc\n",
        None,
    )
    .expect("valid notification without ics");
    let plain_raw = String::from_utf8(plain_msg.formatted()).expect("valid utf8");
    let plain_mid = plain_raw
        .lines()
        .find(|l| l.to_ascii_lowercase().starts_with("message-id:"))
        .expect("Message-ID header present");
    assert!(
        plain_mid.contains("@killrate.wiki>"),
        "expected @killrate.wiki Message-ID, got: {plain_mid}"
    );
    assert!(
        plain_raw.to_ascii_lowercase().contains("text/html"),
        "expected multipart/alternative text/html even without .ics"
    );
}

#[test]
fn ics_uid_and_organizer_use_public_base_url_domain_instead_of_invalid_rustcal_tld() {
    let mut db = Database::open_in_memory().unwrap();
    db.ensure_public_url("https://cal.killrate.wiki").unwrap();
    let mut settings = db.get_settings().unwrap();
    settings.host_email = String::new();
    settings.google_account_email = "apoltar@gmail.com".to_string();

    assert_eq!(ics_domain_from_settings(&settings), "cal.killrate.wiki");

    let meeting = db.get_meeting_type_by_slug("30m").unwrap().unwrap();
    let start = Utc.with_ymd_and_hms(2027, 4, 10, 14, 0, 0).unwrap();
    let booking = db
        .create_booking_atomic(
            NewBookingRequest {
                meeting_slug: "30m".to_string(),
                guest_name: "Elena".to_string(),
                guest_email: "elena@example.com".to_string(),
                guest_timezone: "UTC".to_string(),
                topic: "Review".to_string(),
                start_utc: start,
                end_utc: start + Duration::minutes(30),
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
    assert!(
        ics.contains(&format!("UID:{}@cal.killrate.wiki\r\n", booking.reference)),
        "UID must use public_base_url domain, got:\n{ics}"
    );
    assert!(
        !ics.contains("@rustcal\r\n"),
        "UID must not use bare @rustcal TLD"
    );
    assert!(
        ics.contains("mailto:apoltar@gmail.com\r\n"),
        "ORGANIZER should fall back to google_account_email before noreply@..., got:\n{ics}"
    );

    // When both host_email and google_account_email are empty, organizer uses noreply@<public_domain>
    settings.google_account_email.clear();
    let ics_noreply = generate_booking_ics(&booking, &meeting, &settings, false);
    assert!(
        ics_noreply.contains("mailto:noreply@cal.killrate.wiki\r\n"),
        "expected noreply@cal.killrate.wiki fallback, got:\n{ics_noreply}"
    );
}

#[test]
fn email_target_selection_skips_duplicate_guest_invite_when_google_calendar_sent_it() {
    let recipients = vec![
        "guest@company.com".to_string(),
        "owner@gmail.com".to_string(),
    ];

    // Simple Mode (Google Calendar did NOT email guest): send to both guest and owner
    assert_eq!(
        select_rustcal_email_targets(&recipients, "owner@gmail.com", "", false, false),
        recipients
    );
    assert!(should_attach_ics("guest@company.com", "", false));
    assert!(should_attach_ics("owner@gmail.com", "", false));

    // Google Calendar sent official invite (`google_emailed_guest = true`):
    // Resend/SMTP must NOT duplicate invite to guest; only alert owner
    assert_eq!(
        select_rustcal_email_targets(
            &recipients,
            "owner@gmail.com",
            "owner@gmail.com",
            true,
            false
        ),
        vec!["owner@gmail.com".to_string()]
    );
    // And when event is already on owner's write-target Google Calendar, omit conflicting RC-... .ics
    assert!(!should_attach_ics(
        "owner@gmail.com",
        "owner@gmail.com",
        true
    ));
    // If owner_email differs from write-target calendar email, owner still benefits from .ics on Resend/SMTP
    assert!(should_attach_ics(
        "alerts@company.com",
        "owner@gmail.com",
        true
    ));

    // Gmail OAuth fallback with different owner_email: Google Calendar already invited external owner_email as attendee
    assert_eq!(
        select_rustcal_email_targets(
            &[
                "guest@company.com".to_string(),
                "alerts@company.com".to_string()
            ],
            "alerts@company.com",
            "owner@gmail.com",
            true,
            true
        ),
        Vec::<String>::new()
    );

    // Reply-To mapping: owner replies to guest; guest replies to owner (never guest-to-guest!)
    assert_eq!(
        reply_to_for_recipient("owner@gmail.com", "owner@gmail.com", "guest@company.com"),
        Some("guest@company.com")
    );
    assert_eq!(
        reply_to_for_recipient("guest@company.com", "owner@gmail.com", "guest@company.com"),
        Some("owner@gmail.com")
    );
    // If guest booked with owner's own address, no self Reply-To needed
    assert_eq!(
        reply_to_for_recipient("owner@gmail.com", "owner@gmail.com", "owner@gmail.com"),
        None
    );
}

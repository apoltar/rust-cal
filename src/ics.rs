use chrono::{DateTime, Duration, NaiveDate, NaiveDateTime, TimeZone, Utc};
use chrono_tz::Tz;

use crate::db::{Booking, MeetingType, Settings};

pub fn generate_booking_ics(
    booking: &Booking,
    meeting: &MeetingType,
    settings: &Settings,
    cancelled: bool,
) -> String {
    let method = if cancelled { "CANCEL" } else { "REQUEST" };
    let status = if cancelled { "CANCELLED" } else { "CONFIRMED" };
    let uid = format!("{}@rustcal", booking.reference);
    let dtstamp = Utc::now().format("%Y%m%dT%H%M%SZ");
    let dtstart = booking.start_utc.format("%Y%m%dT%H%M%SZ");
    let dtend = booking.end_utc.format("%Y%m%dT%H%M%SZ");

    let summary = escape_ics(&format!("{} — {}", meeting.title, booking.guest_name));
    let mut desc = format!("Meeting with {}", settings.host_name);
    if !booking.video_url.is_empty() {
        desc.push_str(&format!("\\nJoin: {}", booking.video_url));
    }
    if !booking.topic.is_empty() {
        desc.push_str(&format!("\\nTopic: {}", escape_ics(&booking.topic)));
    }
    let manage_url = format!(
        "{}/b/{}",
        settings.public_base_url.trim_end_matches('/'),
        booking.manage_token
    );
    desc.push_str(&format!("\\nManage: {manage_url}"));

    let location = escape_ics(&booking.video_url);
    let organizer_email = if settings.host_email.is_empty() {
        "noreply@rustcal.local"
    } else {
        settings.host_email.as_str()
    };

    format!(
        "BEGIN:VCALENDAR\r\n\
         VERSION:2.0\r\n\
         PRODID:-//RustCal//Self-Hosted Scheduler//EN\r\n\
         CALSCALE:GREGORIAN\r\n\
         METHOD:{method}\r\n\
         BEGIN:VEVENT\r\n\
         UID:{uid}\r\n\
         DTSTAMP:{dtstamp}\r\n\
         DTSTART:{dtstart}\r\n\
         DTEND:{dtend}\r\n\
         SUMMARY:{summary}\r\n\
         DESCRIPTION:{desc}\r\n\
         LOCATION:{location}\r\n\
         ORGANIZER;CN={}:mailto:{organizer_email}\r\n\
         ATTENDEE;CN={};RSVP=TRUE:mailto:{}\r\n\
         STATUS:{status}\r\n\
         SEQUENCE:{}\r\n\
         END:VEVENT\r\n\
         END:VCALENDAR\r\n",
        escape_ics(&settings.host_name),
        escape_ics(&booking.guest_name),
        booking.guest_email,
        if cancelled { 2 } else { 1 }
    )
}

pub fn google_calendar_template_url(
    booking: &Booking,
    meeting: &MeetingType,
    settings: &Settings,
) -> String {
    let dates = format!(
        "{}/{}",
        booking.start_utc.format("%Y%m%dT%H%M%SZ"),
        booking.end_utc.format("%Y%m%dT%H%M%SZ")
    );
    let text_raw = format!("{} with {}", meeting.title, settings.host_name);
    let text = urlencoding::encode(&text_raw);
    let details_raw = format!(
        "Join: {}\nRef: {}",
        booking.video_url, booking.reference
    );
    let details = urlencoding::encode(&details_raw);
    let location = urlencoding::encode(&booking.video_url);
    format!(
        "https://calendar.google.com/calendar/render?action=TEMPLATE&text={text}&dates={dates}&details={details}&location={location}"
    )
}

/// Lightweight RFC 5545 VEVENT busy-interval parser for Simple Mode (.ics feeds).
pub fn parse_busy_intervals(ics_text: &str, default_tz: Tz) -> Vec<(DateTime<Utc>, DateTime<Utc>)> {
    // Unfold RFC 5545 continuation lines (CRLF + space/tab)
    let unfolded = ics_text
        .replace("\r\n ", "")
        .replace("\r\n\t", "")
        .replace("\n ", "")
        .replace("\n\t", "");

    let mut intervals = Vec::new();
    let mut in_event = false;
    let mut dtstart: Option<DateTime<Utc>> = None;
    let mut dtend: Option<DateTime<Utc>> = None;
    let mut transparent = false;
    let mut cancelled = false;

    for raw_line in unfolded.lines() {
        let line = raw_line.trim();
        if line == "BEGIN:VEVENT" {
            in_event = true;
            dtstart = None;
            dtend = None;
            transparent = false;
            cancelled = false;
        } else if line == "END:VEVENT" {
            if in_event && !transparent && !cancelled {
                if let Some(start) = dtstart {
                    let end = dtend.unwrap_or_else(|| start + Duration::minutes(30));
                    if end > start {
                        intervals.push((start, end));
                    }
                }
            }
            in_event = false;
        } else if in_event {
            if line.eq_ignore_ascii_case("TRANSP:TRANSPARENT") {
                transparent = true;
            } else if line.eq_ignore_ascii_case("STATUS:CANCELLED") {
                cancelled = true;
            } else if line.starts_with("DTSTART") {
                dtstart = parse_ics_datetime(line, default_tz);
            } else if line.starts_with("DTEND") {
                dtend = parse_ics_datetime(line, default_tz);
            }
        }
    }

    intervals
}

fn parse_ics_datetime(line: &str, default_tz: Tz) -> Option<DateTime<Utc>> {
    let (meta, value) = line.split_once(':')?;
    let val = value.trim();

    if val.ends_with('Z') && val.len() == 16 {
        let naive = NaiveDateTime::parse_from_str(val, "%Y%m%dT%H%M%SZ").ok()?;
        return Some(Utc.from_utc_datetime(&naive));
    }

    if val.len() == 8 && val.chars().all(|c| c.is_ascii_digit()) {
        let date = NaiveDate::parse_from_str(val, "%Y%m%d").ok()?;
        let naive = date.and_hms_opt(0, 0, 0)?;
        return default_tz
            .from_local_datetime(&naive)
            .earliest()
            .map(|dt| dt.with_timezone(&Utc));
    }

    if val.len() == 15 && val.contains('T') {
        let naive = NaiveDateTime::parse_from_str(val, "%Y%m%dT%H%M%S").ok()?;
        let tz = extract_tzid(meta)
            .and_then(|name| name.parse::<Tz>().ok())
            .unwrap_or(default_tz);
        return tz
            .from_local_datetime(&naive)
            .earliest()
            .map(|dt| dt.with_timezone(&Utc));
    }

    None
}

fn extract_tzid(meta: &str) -> Option<&str> {
    for part in meta.split(';') {
        if let Some(tz) = part.strip_prefix("TZID=") {
            return Some(tz.trim_matches('"'));
        }
    }
    None
}

fn escape_ics(s: &str) -> String {
    s.replace('\\', "\\\\")
        .replace('\n', "\\n")
        .replace(',', "\\,")
        .replace(';', "\\;")
}

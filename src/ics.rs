use std::collections::{HashMap, HashSet};

use chrono::{
    DateTime, Datelike, Duration, NaiveDate, NaiveDateTime, NaiveTime, TimeZone, Utc, Weekday,
};
use chrono_tz::Tz;

use crate::db::{Booking, MeetingType, Settings};

const MAX_RRULE_PERIODS: usize = 25_000;
const MAX_ICS_VEVENTS: usize = 2_500;

/// Extracts a valid RFC 5545 domain for `UID` and `ORGANIZER` fallback from `public_base_url`
/// (preferring a real public hostname with a dot over IPs/localhost), falling back to the owner's
/// email domain before `rustcal.local`.
pub fn ics_domain_from_settings(settings: &Settings) -> String {
    let valid_domain = |raw: &str| -> Option<String> {
        let host = raw.trim().trim_end_matches('.').to_ascii_lowercase();
        if host.is_empty()
            || !host.contains('.')
            || host == "localhost"
            || host.ends_with(".localhost")
            || host.parse::<std::net::IpAddr>().is_ok()
        {
            return None;
        }
        let clean = sanitize_ics_mailto(&host);
        if clean.contains('.') && !clean.starts_with('.') && !clean.ends_with('.') {
            Some(clean)
        } else {
            None
        }
    };

    if let Ok(parsed) = reqwest::Url::parse(settings.public_base_url.trim()) {
        if let Some(host) = parsed.host_str() {
            if let Some(d) = valid_domain(host) {
                return d;
            }
        }
    }
    for email in [&settings.host_email, &settings.google_account_email] {
        if let Some((_, dom)) = email.trim().rsplit_once('@') {
            if let Some(d) = valid_domain(dom) {
                return d;
            }
        }
    }
    "rustcal.local".to_string()
}

pub fn generate_booking_ics(
    booking: &Booking,
    meeting: &MeetingType,
    settings: &Settings,
    cancelled: bool,
) -> String {
    let method = if cancelled { "CANCEL" } else { "REQUEST" };
    let status = if cancelled { "CANCELLED" } else { "CONFIRMED" };
    let safe_ref = sanitize_ics_mailto(&booking.reference);
    let ics_domain = ics_domain_from_settings(settings);
    let uid = format!("{safe_ref}@{ics_domain}");
    let dtstamp = Utc::now().format("%Y%m%dT%H%M%SZ");
    let dtstart = booking.start_utc.format("%Y%m%dT%H%M%SZ");
    let dtend = booking.end_utc.format("%Y%m%dT%H%M%SZ");

    let summary = escape_ics(&format!("{} — {}", meeting.title, booking.guest_name));
    let mut desc = format!("Meeting with {}", escape_ics(&settings.host_name));
    if !booking.video_url.is_empty() {
        desc.push_str(&format!("\\nJoin: {}", escape_ics(&booking.video_url)));
    }
    if !booking.topic.is_empty() {
        desc.push_str(&format!("\\nTopic: {}", escape_ics(&booking.topic)));
    }
    let manage_url = format!(
        "{}/b/{}",
        settings.public_base_url.trim_end_matches('/'),
        sanitize_ics_mailto(&booking.manage_token)
    );
    desc.push_str(&format!("\\nManage: {}", escape_ics(&manage_url)));

    let location = escape_ics(&booking.video_url);
    let organizer_email = if !settings.host_email.trim().is_empty() {
        sanitize_ics_mailto(&settings.host_email)
    } else if !settings.google_account_email.trim().is_empty() {
        sanitize_ics_mailto(&settings.google_account_email)
    } else {
        format!("noreply@{ics_domain}")
    };
    let attendee_email = sanitize_ics_mailto(&booking.guest_email);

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
         ATTENDEE;CN={};RSVP=TRUE:mailto:{attendee_email}\r\n\
         STATUS:{status}\r\n\
         SEQUENCE:{}\r\n\
         END:VEVENT\r\n\
         END:VCALENDAR\r\n",
        escape_ics(&settings.host_name),
        escape_ics(&booking.guest_name),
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

/// RFC 5545 VEVENT busy-interval parser for Simple Mode (.ics feeds),
/// expanding recurring events (`RRULE`, `RDATE`), exceptions (`EXDATE`, `RECURRENCE-ID`),
/// and `DURATION` over the rolling `[now - 32d, now + 366d]` horizon.
pub fn parse_busy_intervals(ics_text: &str, default_tz: Tz) -> Vec<(DateTime<Utc>, DateTime<Utc>)> {
    let now = Utc::now();
    parse_busy_intervals_window(
        ics_text,
        default_tz,
        now - Duration::days(32),
        now + Duration::days(366),
    )
}

#[derive(Clone, Copy)]
struct ParsedIcsDt {
    utc: DateTime<Utc>,
    local_date: NaiveDate,
    local_time: NaiveTime,
    tz: Tz,
    is_date_only: bool,
}

#[derive(Default)]
struct RawVEvent {
    uid: String,
    recurrence_id: Option<ParsedIcsDt>,
    dtstart: Option<ParsedIcsDt>,
    dtend: Option<ParsedIcsDt>,
    duration: Option<Duration>,
    rrule: Option<String>,
    exdates_ts: HashSet<i64>,
    exdates_date: HashSet<NaiveDate>,
    rdates: Vec<ParsedIcsDt>,
    transparent: bool,
    cancelled: bool,
}

#[derive(Clone, Copy)]
enum EventSpan {
    DateOnly(i64),
    Timed(Duration),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Freq {
    Daily,
    Weekly,
    Monthly,
    Yearly,
}

struct RRule {
    freq: Freq,
    interval: u32,
    count: Option<usize>,
    until: Option<DateTime<Utc>>,
    byday: Vec<(Option<i8>, Weekday)>,
    bymonthday: Vec<i8>,
    bymonth: Vec<u32>,
    bysetpos: Vec<i32>,
    wkst: Weekday,
}

/// Parses RFC 5545 busy intervals overlapping `[window_start, window_end]`, including
/// `RRULE` expansion, `EXDATE` exclusions, `RECURRENCE-ID` overrides, `RDATE`, and `DURATION`.
pub fn parse_busy_intervals_window(
    ics_text: &str,
    default_tz: Tz,
    window_start: DateTime<Utc>,
    window_end: DateTime<Utc>,
) -> Vec<(DateTime<Utc>, DateTime<Utc>)> {
    // Unfold RFC 5545 continuation lines (CRLF or LF followed by space/tab)
    let unfolded = ics_text
        .replace("\r\n ", "")
        .replace("\r\n\t", "")
        .replace("\n ", "")
        .replace("\n\t", "");

    // Pass 1: Parse all VEVENT blocks and collect RECURRENCE-ID overrides per UID
    let mut events = Vec::new();
    let mut in_event = false;
    let mut current = RawVEvent::default();

    for raw_line in unfolded.lines() {
        let line = raw_line.trim();
        if line.eq_ignore_ascii_case("BEGIN:VEVENT") {
            in_event = true;
            current = RawVEvent::default();
        } else if line.eq_ignore_ascii_case("END:VEVENT") {
            if in_event {
                if events.len() < MAX_ICS_VEVENTS {
                    events.push(std::mem::take(&mut current));
                } else {
                    current = RawVEvent::default();
                }
            }
            in_event = false;
        } else if in_event {
            let Some((meta, value)) = line.split_once(':') else {
                continue;
            };
            let prop = meta.split(';').next().unwrap_or("").to_ascii_uppercase();
            let val = value.trim();
            match prop.as_str() {
                "UID" => current.uid = val.to_string(),
                "TRANSP" => {
                    if val.eq_ignore_ascii_case("TRANSPARENT") {
                        current.transparent = true;
                    }
                }
                "STATUS" => {
                    if val.eq_ignore_ascii_case("CANCELLED") {
                        current.cancelled = true;
                    }
                }
                "DTSTART" => current.dtstart = parse_ics_dt_value(meta, val, default_tz),
                "DTEND" => current.dtend = parse_ics_dt_value(meta, val, default_tz),
                "RECURRENCE-ID" => {
                    current.recurrence_id = parse_ics_dt_value(meta, val, default_tz)
                }
                "DURATION" => current.duration = parse_ics_duration(val),
                "RRULE" => current.rrule = Some(val.to_string()),
                "EXDATE" => {
                    for part in val.split(',') {
                        if let Some(dt) = parse_ics_dt_value(meta, part.trim(), default_tz) {
                            current.exdates_ts.insert(dt.utc.timestamp());
                            if dt.is_date_only {
                                current.exdates_date.insert(dt.local_date);
                            }
                        }
                    }
                }
                "RDATE" => {
                    for part in val.split(',') {
                        if let Some(dt) = parse_ics_dt_value(meta, part.trim(), default_tz) {
                            current.rdates.push(dt);
                        }
                    }
                }
                _ => {}
            }
        }
    }

    // Collect overridden instance timestamps/dates by UID across ALL VEVENTs (including CANCELLED/TRANSPARENT overrides)
    let mut overridden_ts: HashMap<String, HashSet<i64>> = HashMap::new();
    let mut overridden_dates: HashMap<String, HashSet<NaiveDate>> = HashMap::new();
    for ev in &events {
        if !ev.uid.is_empty() {
            if let Some(rec_id) = ev.recurrence_id {
                overridden_ts
                    .entry(ev.uid.clone())
                    .or_default()
                    .insert(rec_id.utc.timestamp());
                if rec_id.is_date_only {
                    overridden_dates
                        .entry(ev.uid.clone())
                        .or_default()
                        .insert(rec_id.local_date);
                }
            }
        }
    }

    // Pass 2: Emit single events, RECURRENCE-ID overrides, and expanded RRULE occurrences
    let mut intervals = Vec::new();
    for ev in &events {
        if ev.transparent || ev.cancelled {
            continue;
        }
        let Some(dtstart) = ev.dtstart else {
            continue;
        };
        let span = compute_event_span(dtstart, ev.dtend, ev.duration);
        let ov_ts = if ev.uid.is_empty() {
            None
        } else {
            overridden_ts.get(&ev.uid)
        };
        let ov_dates = if ev.uid.is_empty() {
            None
        } else {
            overridden_dates.get(&ev.uid)
        };

        let is_excluded = |occ_start: DateTime<Utc>, occ_date: NaiveDate, check_overrides: bool| {
            if ev.exdates_ts.contains(&occ_start.timestamp()) || ev.exdates_date.contains(&occ_date)
            {
                return true;
            }
            if check_overrides {
                if ov_ts.is_some_and(|s| s.contains(&occ_start.timestamp()))
                    || ov_dates.is_some_and(|s| s.contains(&occ_date))
                {
                    return true;
                }
            }
            false
        };

        if let Some(ref rrule_str) = ev.rrule {
            if let Some(rule) = parse_rrule(rrule_str, dtstart.tz) {
                expand_rrule(
                    dtstart,
                    span,
                    &rule,
                    window_start,
                    window_end,
                    |occ_start, occ_date| is_excluded(occ_start, occ_date, ev.recurrence_id.is_none()),
                    &mut intervals,
                );
            } else if let Some((s, e)) = occurrence_interval(dtstart, dtstart.local_date, span) {
                if !is_excluded(s, dtstart.local_date, ev.recurrence_id.is_none()) {
                    push_if_in_window(&mut intervals, s, e, window_start, window_end);
                }
            }
        } else if let Some((s, e)) = occurrence_interval(dtstart, dtstart.local_date, span) {
            push_if_in_window(&mut intervals, s, e, window_start, window_end);
        }

        // Emit any additional RDATE instances on the event
        for rdt in &ev.rdates {
            if let Some((s, e)) = occurrence_interval(*rdt, rdt.local_date, span) {
                if !is_excluded(s, rdt.local_date, ev.recurrence_id.is_none()) {
                    push_if_in_window(&mut intervals, s, e, window_start, window_end);
                }
            }
        }
    }

    intervals.sort_unstable();
    intervals.dedup();
    intervals
}

fn push_if_in_window(
    out: &mut Vec<(DateTime<Utc>, DateTime<Utc>)>,
    start: DateTime<Utc>,
    end: DateTime<Utc>,
    window_start: DateTime<Utc>,
    window_end: DateTime<Utc>,
) {
    if end > start && end > window_start && start < window_end {
        out.push((start, end));
    }
}

fn compute_event_span(
    dtstart: ParsedIcsDt,
    dtend: Option<ParsedIcsDt>,
    duration: Option<Duration>,
) -> EventSpan {
    if dtstart.is_date_only {
        let days = if let Some(end) = dtend {
            (end.local_date - dtstart.local_date).num_days().max(1)
        } else if let Some(dur) = duration {
            dur.num_days().max(1)
        } else {
            1
        };
        EventSpan::DateOnly(days)
    } else {
        let dur = if let Some(end) = dtend {
            end.utc - dtstart.utc
        } else if let Some(dur) = duration {
            dur
        } else {
            Duration::minutes(30)
        };
        EventSpan::Timed(dur)
    }
}

fn occurrence_interval(
    base: ParsedIcsDt,
    occ_date: NaiveDate,
    span: EventSpan,
) -> Option<(DateTime<Utc>, DateTime<Utc>)> {
    match span {
        EventSpan::DateOnly(days) => {
            let start = local_to_utc(base.tz, occ_date.and_hms_opt(0, 0, 0)?)?;
            let end_date = occ_date + Duration::days(days);
            let end = local_to_utc(base.tz, end_date.and_hms_opt(0, 0, 0)?)?;
            Some((start, end))
        }
        EventSpan::Timed(dur) => {
            let start = local_to_utc(base.tz, occ_date.and_time(base.local_time))?;
            Some((start, start + dur))
        }
    }
}

fn local_to_utc(tz: Tz, naive: NaiveDateTime) -> Option<DateTime<Utc>> {
    tz.from_local_datetime(&naive)
        .earliest()
        .or_else(|| {
            tz.from_local_datetime(&(naive + Duration::hours(1)))
                .earliest()
        })
        .map(|dt| dt.with_timezone(&Utc))
}

fn parse_ics_dt_value(meta: &str, val: &str, default_tz: Tz) -> Option<ParsedIcsDt> {
    let val = val.trim();
    if val.ends_with('Z') && val.len() == 16 {
        let naive = NaiveDateTime::parse_from_str(val, "%Y%m%dT%H%M%SZ").ok()?;
        let utc = Utc.from_utc_datetime(&naive);
        return Some(ParsedIcsDt {
            utc,
            local_date: naive.date(),
            local_time: naive.time(),
            tz: Tz::UTC,
            is_date_only: false,
        });
    }

    if val.len() == 8 && val.chars().all(|c| c.is_ascii_digit()) {
        let date = NaiveDate::parse_from_str(val, "%Y%m%d").ok()?;
        let tz = extract_tzid(meta)
            .and_then(|name| name.parse::<Tz>().ok())
            .unwrap_or(default_tz);
        let time = NaiveTime::from_hms_opt(0, 0, 0)?;
        let utc = local_to_utc(tz, date.and_time(time))?;
        return Some(ParsedIcsDt {
            utc,
            local_date: date,
            local_time: time,
            tz,
            is_date_only: true,
        });
    }

    if val.len() == 15 && val.contains('T') {
        let naive = NaiveDateTime::parse_from_str(val, "%Y%m%dT%H%M%S").ok()?;
        let tz = extract_tzid(meta)
            .and_then(|name| name.parse::<Tz>().ok())
            .unwrap_or(default_tz);
        let utc = local_to_utc(tz, naive)?;
        return Some(ParsedIcsDt {
            utc,
            local_date: naive.date(),
            local_time: naive.time(),
            tz,
            is_date_only: false,
        });
    }

    None
}

fn parse_ics_duration(raw: &str) -> Option<Duration> {
    let s = raw.trim();
    if s.starts_with('-') {
        return None;
    }
    let s = s.strip_prefix('+').unwrap_or(s);
    let rest = s.strip_prefix('P')?;

    let mut total_secs: i64 = 0;
    let mut num_buf: i64 = 0;
    let mut has_num = false;
    let mut in_time = false;

    for ch in rest.chars() {
        if ch == 'T' {
            in_time = true;
            continue;
        }
        if let Some(d) = ch.to_digit(10) {
            num_buf = num_buf.checked_mul(10)?.checked_add(i64::from(d))?;
            has_num = true;
            continue;
        }
        if !has_num {
            return None;
        }
        let mult = match (in_time, ch) {
            (false, 'W') => 7 * 86_400,
            (false, 'D') => 86_400,
            (true, 'H') => 3_600,
            (true, 'M') => 60,
            (true, 'S') => 1,
            _ => return None,
        };
        total_secs = total_secs.checked_add(num_buf.checked_mul(mult)?)?;
        num_buf = 0;
        has_num = false;
    }

    if total_secs > 0 {
        Some(Duration::seconds(total_secs))
    } else {
        None
    }
}

fn parse_rrule(raw: &str, tz: Tz) -> Option<RRule> {
    let mut freq: Option<Freq> = None;
    let mut interval: u32 = 1;
    let mut count: Option<usize> = None;
    let mut until: Option<DateTime<Utc>> = None;
    let mut byday: Vec<(Option<i8>, Weekday)> = Vec::new();
    let mut bymonthday: Vec<i8> = Vec::new();
    let mut bymonth: Vec<u32> = Vec::new();
    let mut bysetpos: Vec<i32> = Vec::new();
    let mut wkst = Weekday::Mon;

    for part in raw.split(';') {
        let Some((k, v)) = part.split_once('=') else {
            continue;
        };
        let key = k.trim().to_ascii_uppercase();
        let val = v.trim();
        match key.as_str() {
            "FREQ" => {
                freq = match val.to_ascii_uppercase().as_str() {
                    "DAILY" => Some(Freq::Daily),
                    "WEEKLY" => Some(Freq::Weekly),
                    "MONTHLY" => Some(Freq::Monthly),
                    "YEARLY" => Some(Freq::Yearly),
                    _ => None,
                };
            }
            "INTERVAL" => {
                if let Ok(n) = val.parse::<u32>() {
                    if n >= 1 {
                        interval = n;
                    }
                }
            }
            "COUNT" => {
                if let Ok(n) = val.parse::<usize>() {
                    count = Some(n);
                }
            }
            "UNTIL" => {
                until = parse_rrule_until(val, tz);
            }
            "BYDAY" => {
                for tok in val.split(',') {
                    if let Some(parsed) = parse_byday_token(tok.trim()) {
                        byday.push(parsed);
                    }
                }
            }
            "BYMONTHDAY" => {
                for tok in val.split(',') {
                    if let Ok(d) = tok.trim().parse::<i8>() {
                        if (-31..=31).contains(&d) && d != 0 {
                            bymonthday.push(d);
                        }
                    }
                }
            }
            "BYMONTH" => {
                for tok in val.split(',') {
                    if let Ok(m) = tok.trim().parse::<u32>() {
                        if (1..=12).contains(&m) {
                            bymonth.push(m);
                        }
                    }
                }
                bymonth.sort_unstable();
                bymonth.dedup();
            }
            "BYSETPOS" => {
                for tok in val.split(',') {
                    if let Ok(p) = tok.trim().parse::<i32>() {
                        if p != 0 {
                            bysetpos.push(p);
                        }
                    }
                }
            }
            "WKST" => {
                if let Some(wd) = parse_weekday(val) {
                    wkst = wd;
                }
            }
            _ => {}
        }
    }

    Some(RRule {
        freq: freq?,
        interval,
        count,
        until,
        byday,
        bymonthday,
        bymonth,
        bysetpos,
        wkst,
    })
}

fn parse_rrule_until(val: &str, tz: Tz) -> Option<DateTime<Utc>> {
    let val = val.trim();
    if val.ends_with('Z') && val.len() == 16 {
        let naive = NaiveDateTime::parse_from_str(val, "%Y%m%dT%H%M%SZ").ok()?;
        return Some(Utc.from_utc_datetime(&naive));
    }
    if val.len() == 15 && val.contains('T') {
        let naive = NaiveDateTime::parse_from_str(val, "%Y%m%dT%H%M%S").ok()?;
        return local_to_utc(tz, naive);
    }
    if val.len() == 8 && val.chars().all(|c| c.is_ascii_digit()) {
        let date = NaiveDate::parse_from_str(val, "%Y%m%d").ok()?;
        return local_to_utc(tz, date.and_hms_opt(23, 59, 59)?);
    }
    None
}

fn parse_weekday(s: &str) -> Option<Weekday> {
    match s.trim().to_ascii_uppercase().as_str() {
        "MO" => Some(Weekday::Mon),
        "TU" => Some(Weekday::Tue),
        "WE" => Some(Weekday::Wed),
        "TH" => Some(Weekday::Thu),
        "FR" => Some(Weekday::Fri),
        "SA" => Some(Weekday::Sat),
        "SU" => Some(Weekday::Sun),
        _ => None,
    }
}

fn parse_byday_token(tok: &str) -> Option<(Option<i8>, Weekday)> {
    let up = tok.trim().to_ascii_uppercase();
    if up.len() < 2 {
        return None;
    }
    let (prefix, wd_str) = up.split_at(up.len() - 2);
    let wd = parse_weekday(wd_str)?;
    if prefix.is_empty() {
        return Some((None, wd));
    }
    let ord = prefix.parse::<i8>().ok()?;
    if ord == 0 || !(-53..=53).contains(&ord) {
        return None;
    }
    Some((Some(ord), wd))
}

fn expand_rrule<F>(
    dtstart: ParsedIcsDt,
    span: EventSpan,
    rule: &RRule,
    window_start: DateTime<Utc>,
    window_end: DateTime<Utc>,
    is_excluded: F,
    out: &mut Vec<(DateTime<Utc>, DateTime<Utc>)>,
) where
    F: Fn(DateTime<Utc>, NaiveDate) -> bool,
{
    let effective_end = rule
        .until
        .map(|u| u.min(window_end))
        .unwrap_or(window_end);
    let stop_date = effective_end.date_naive() + Duration::days(2);
    let start_date = dtstart.local_date;
    let mut produced_count: usize = 0;

    'outer: for period_idx in 0..MAX_RRULE_PERIODS {
        let Some((period_floor, mut candidates)) = period_candidates(start_date, rule, period_idx)
        else {
            break;
        };
        if period_floor > stop_date {
            break;
        }

        if period_idx == 0 && !candidates.contains(&start_date) {
            candidates.insert(0, start_date);
        }

        for d in candidates {
            if d < start_date {
                continue;
            }
            let Some((occ_start, occ_end)) = occurrence_interval(dtstart, d, span) else {
                continue;
            };
            if let Some(until) = rule.until {
                if occ_start > until {
                    break 'outer;
                }
            }
            if occ_start >= window_end {
                break 'outer;
            }
            produced_count += 1;
            if let Some(max_c) = rule.count {
                if produced_count > max_c {
                    break 'outer;
                }
            }
            if !is_excluded(occ_start, d) {
                push_if_in_window(out, occ_start, occ_end, window_start, window_end);
            }
        }
    }
}

fn period_candidates(
    start_date: NaiveDate,
    rule: &RRule,
    period_idx: usize,
) -> Option<(NaiveDate, Vec<NaiveDate>)> {
    let step = i64::try_from(period_idx).ok()?.checked_mul(i64::from(rule.interval))?;
    match rule.freq {
        Freq::Daily => {
            let d = start_date.checked_add_signed(Duration::days(step))?;
            let mut dates = Vec::new();
            let month_ok = rule.bymonth.is_empty() || rule.bymonth.contains(&d.month());
            let mday_ok = rule.bymonthday.is_empty()
                || matches_bymonthday(d, &rule.bymonthday);
            let day_ok = rule.byday.is_empty()
                || rule.byday.iter().any(|(_, wd)| *wd == d.weekday());
            if month_ok && mday_ok && day_ok {
                dates.push(d);
            }
            Some((d, dates))
        }
        Freq::Weekly => {
            let offset_from_wkst = days_from_wkst(start_date.weekday(), rule.wkst);
            let week0_start = start_date - Duration::days(offset_from_wkst);
            let w_start = week0_start.checked_add_signed(Duration::days(step.checked_mul(7)?))?;
            let target_wds: Vec<Weekday> = if rule.byday.is_empty() {
                vec![start_date.weekday()]
            } else {
                let mut wds: Vec<Weekday> = rule.byday.iter().map(|(_, wd)| *wd).collect();
                wds.sort_by_key(|wd| days_from_wkst(*wd, rule.wkst));
                wds.dedup();
                wds
            };
            let mut dates = Vec::new();
            for wd in target_wds {
                let d = w_start + Duration::days(days_from_wkst(wd, rule.wkst));
                let month_ok = rule.bymonth.is_empty() || rule.bymonth.contains(&d.month());
                let mday_ok = rule.bymonthday.is_empty()
                    || matches_bymonthday(d, &rule.bymonthday);
                if month_ok && mday_ok {
                    dates.push(d);
                }
            }
            dates.sort_unstable();
            dates.dedup();
            let dates = apply_bysetpos(dates, &rule.bysetpos);
            Some((w_start, dates))
        }
        Freq::Monthly => {
            let total_months = i64::from(start_date.year()) * 12
                + i64::from(start_date.month() - 1)
                + step;
            let year = i32::try_from(total_months.div_euclid(12)).ok()?;
            if year > 9999 {
                return None;
            }
            let month = (total_months.rem_euclid(12) + 1) as u32;
            let floor = NaiveDate::from_ymd_opt(year, month, 1)?;
            if !rule.bymonth.is_empty() && !rule.bymonth.contains(&month) {
                return Some((floor, Vec::new()));
            }
            let dates = month_candidates(year, month, start_date.day(), &rule.byday, &rule.bymonthday);
            let dates = apply_bysetpos(dates, &rule.bysetpos);
            Some((floor, dates))
        }
        Freq::Yearly => {
            let year = start_date.year().checked_add(i32::try_from(step).ok()?)?;
            if year > 9999 {
                return None;
            }
            let floor = NaiveDate::from_ymd_opt(year, 1, 1)?;
            let mut dates = Vec::new();
            if rule.bymonth.is_empty() && rule.bymonthday.is_empty() && !rule.byday.is_empty() {
                // Year-wide BYDAY (e.g. FREQ=YEARLY;BYDAY=20MO or -1SU)
                dates = year_byday_candidates(year, &rule.byday);
            } else {
                let months: Vec<u32> = if !rule.bymonth.is_empty() {
                    rule.bymonth.clone()
                } else {
                    vec![start_date.month()]
                };
                for m in months {
                    dates.extend(month_candidates(
                        year,
                        m,
                        start_date.day(),
                        &rule.byday,
                        &rule.bymonthday,
                    ));
                }
            }
            dates.sort_unstable();
            dates.dedup();
            let dates = apply_bysetpos(dates, &rule.bysetpos);
            Some((floor, dates))
        }
    }
}

fn month_candidates(
    year: i32,
    month: u32,
    default_day: u32,
    byday: &[(Option<i8>, Weekday)],
    bymonthday: &[i8],
) -> Vec<NaiveDate> {
    let dim = days_in_month(year, month);
    let mday_dates: Vec<NaiveDate> = if bymonthday.is_empty() {
        Vec::new()
    } else {
        let mut out = Vec::new();
        for &md in bymonthday {
            let resolved = if md > 0 {
                md as i32
            } else {
                dim as i32 + 1 + i32::from(md)
            };
            if resolved >= 1 && resolved <= dim as i32 {
                if let Some(d) = NaiveDate::from_ymd_opt(year, month, resolved as u32) {
                    out.push(d);
                }
            }
        }
        out.sort_unstable();
        out.dedup();
        out
    };

    let byday_dates: Vec<NaiveDate> = if byday.is_empty() {
        Vec::new()
    } else {
        let mut out = Vec::new();
        for &(ord_opt, target_wd) in byday {
            let matching: Vec<NaiveDate> = (1..=dim)
                .filter_map(|day| NaiveDate::from_ymd_opt(year, month, day))
                .filter(|d| d.weekday() == target_wd)
                .collect();
            match ord_opt {
                None => out.extend(matching),
                Some(k) if k > 0 => {
                    if let Some(&d) = matching.get((k - 1) as usize) {
                        out.push(d);
                    }
                }
                Some(k) if k < 0 => {
                    let rev = (-k) as usize;
                    if rev <= matching.len() {
                        out.push(matching[matching.len() - rev]);
                    }
                }
                _ => {}
            }
        }
        out.sort_unstable();
        out.dedup();
        out
    };

    match (!bymonthday.is_empty(), !byday.is_empty()) {
        (true, false) => mday_dates,
        (false, true) => byday_dates,
        (true, true) => mday_dates
            .into_iter()
            .filter(|d| byday_dates.contains(d))
            .collect(),
        (false, false) => NaiveDate::from_ymd_opt(year, month, default_day)
            .into_iter()
            .collect(),
    }
}

fn year_byday_candidates(year: i32, byday: &[(Option<i8>, Weekday)]) -> Vec<NaiveDate> {
    let mut out = Vec::new();
    let Some(first) = NaiveDate::from_ymd_opt(year, 1, 1) else {
        return out;
    };
    let Some(last) = NaiveDate::from_ymd_opt(year, 12, 31) else {
        return out;
    };
    let total_days = (last - first).num_days();
    for &(ord_opt, target_wd) in byday {
        let matching: Vec<NaiveDate> = (0..=total_days)
            .map(|offset| first + Duration::days(offset))
            .filter(|d| d.weekday() == target_wd)
            .collect();
        match ord_opt {
            None => out.extend(matching),
            Some(k) if k > 0 => {
                if let Some(&d) = matching.get((k - 1) as usize) {
                    out.push(d);
                }
            }
            Some(k) if k < 0 => {
                let rev = (-k) as usize;
                if rev <= matching.len() {
                    out.push(matching[matching.len() - rev]);
                }
            }
            _ => {}
        }
    }
    out.sort_unstable();
    out.dedup();
    out
}

fn matches_bymonthday(d: NaiveDate, bymonthday: &[i8]) -> bool {
    let dim = days_in_month(d.year(), d.month()) as i32;
    let day = d.day() as i32;
    bymonthday.iter().any(|&md| {
        if md > 0 {
            i32::from(md) == day
        } else {
            dim + 1 + i32::from(md) == day
        }
    })
}

fn apply_bysetpos(dates: Vec<NaiveDate>, bysetpos: &[i32]) -> Vec<NaiveDate> {
    if bysetpos.is_empty() || dates.is_empty() {
        return dates;
    }
    let len = dates.len() as i32;
    let mut out = Vec::new();
    for &pos in bysetpos {
        let idx = if pos > 0 {
            pos - 1
        } else if pos < 0 {
            len + pos
        } else {
            continue;
        };
        if idx >= 0 && idx < len {
            out.push(dates[idx as usize]);
        }
    }
    out.sort_unstable();
    out.dedup();
    out
}

fn days_from_wkst(wd: Weekday, wkst: Weekday) -> i64 {
    (i64::from(wd.num_days_from_monday()) - i64::from(wkst.num_days_from_monday())).rem_euclid(7)
}

fn days_in_month(year: i32, month: u32) -> u32 {
    let (next_y, next_m) = if month == 12 {
        (year + 1, 1)
    } else {
        (year, month + 1)
    };
    let first = NaiveDate::from_ymd_opt(year, month, 1).expect("valid month start");
    let next_first = NaiveDate::from_ymd_opt(next_y, next_m, 1).expect("valid next month start");
    (next_first - first).num_days() as u32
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
    let normalized = s.replace("\r\n", "\n").replace('\r', "\n");
    let stripped: String = normalized
        .chars()
        .filter(|&c| c == '\n' || c == '\t' || !c.is_control())
        .collect();
    stripped
        .replace('\\', "\\\\")
        .replace('\n', "\\n")
        .replace(',', "\\,")
        .replace(';', "\\;")
}

fn sanitize_ics_mailto(s: &str) -> String {
    s.trim()
        .chars()
        .filter(|&c| {
            !c.is_whitespace()
                && !c.is_control()
                && !matches!(c, ';' | ':' | ',' | '"' | '<' | '>')
        })
        .collect()
}

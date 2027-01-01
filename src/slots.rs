use std::collections::HashMap;

use chrono::{DateTime, Datelike, Duration, NaiveDate, NaiveTime, TimeZone, Utc};
use chrono_tz::Tz;
use serde::Serialize;

use crate::db::{AvailabilityRule, Booking, BusyBlock};

#[derive(Debug, Clone, Serialize)]
pub struct ComputedSlot {
    pub start_utc: DateTime<Utc>,
    pub end_utc: DateTime<Utc>,
    pub start_rfc3339: String,
    pub guest_label: String, // e.g. "14:00"
    pub host_label: String,  // e.g. "14:00"
    pub is_override: bool,
}

#[derive(Debug, Clone)]
pub struct CalendarCell {
    pub day_num: String,
    pub date_iso: String,
    pub is_empty: bool,
    pub is_available: bool,
    pub is_selected: bool,
}

pub fn parse_tz(name: &str) -> Tz {
    name.parse::<Tz>().unwrap_or(chrono_tz::Europe::Berlin)
}

pub fn common_timezones() -> &'static [&'static str] {
    &[
        "Europe/Berlin",
        "Europe/London",
        "Europe/Moscow",
        "UTC",
        "America/New_York",
        "America/Chicago",
        "America/Denver",
        "America/Los_Angeles",
        "Asia/Dubai",
        "Asia/Singapore",
        "Asia/Tokyo",
        "Australia/Sydney",
    ]
}

#[allow(clippy::too_many_arguments)]
pub fn compute_slots_for_date(
    date: NaiveDate,
    host_tz: Tz,
    guest_tz: Tz,
    rules: &[AvailabilityRule],
    bookings: &[Booking],
    busy_blocks: &[BusyBlock],
    duration_minutes: i64,
    buffer_minutes: i64,
    daily_cap: i64,
    evening_override: bool,
    now: DateTime<Utc>,
    ignore_booking_id: Option<i64>,
) -> Vec<ComputedSlot> {
    let weekday_idx = date.weekday().num_days_from_monday() as u8;
    let rule = rules.iter().find(|r| r.weekday == weekday_idx);

    // Count confirmed bookings on this host calendar day
    let confirmed_today = bookings
        .iter()
        .filter(|b| {
            b.status == "confirmed"
                && Some(b.id) != ignore_booking_id
                && b.start_utc.with_timezone(&host_tz).date_naive() == date
        })
        .count() as i64;
    if confirmed_today >= daily_cap {
        return Vec::new();
    }

    let mut windows: Vec<(NaiveTime, NaiveTime, bool)> = Vec::new();
    if let Some(r) = rule {
        if r.enabled {
            if let (Ok(s), Ok(e)) = (
                NaiveTime::parse_from_str(&r.start_time, "%H:%M"),
                NaiveTime::parse_from_str(&r.end_time, "%H:%M"),
            ) {
                if e > s {
                    windows.push((s, e, false));
                }
            }
        }
    }

    if evening_override {
        let ov_start = NaiveTime::from_hms_opt(18, 0, 0).expect("valid time");
        let ov_end = NaiveTime::from_hms_opt(21, 0, 0).expect("valid time");
        windows.push((ov_start, ov_end, true));
    }

    let duration = Duration::minutes(duration_minutes.max(15));
    let step = Duration::minutes(30.min(duration_minutes.max(15)));
    let buffer = Duration::minutes(buffer_minutes.max(0));
    let mut results = Vec::new();

    for (win_start, win_end, is_override) in windows {
        let Some(start_local) = host_tz
            .from_local_datetime(&date.and_time(win_start))
            .earliest()
        else {
            continue;
        };
        let Some(end_local) = host_tz
            .from_local_datetime(&date.and_time(win_end))
            .earliest()
        else {
            continue;
        };

        let mut cursor = start_local.with_timezone(&Utc);
        let limit = end_local.with_timezone(&Utc);

        while cursor + duration <= limit {
            let slot_end = cursor + duration;
            if cursor > now {
                let conflict_booking = bookings.iter().any(|b| {
                    b.status == "confirmed"
                        && Some(b.id) != ignore_booking_id
                        && (b.end_utc + buffer) > cursor
                        && (b.start_utc - buffer) < slot_end
                });
                let conflict_busy = busy_blocks
                    .iter()
                    .any(|blk| blk.end_utc > cursor && blk.start_utc < slot_end);

                if !conflict_booking
                    && !conflict_busy
                    && !results
                        .iter()
                        .any(|s: &ComputedSlot| s.start_utc == cursor)
                {
                    let guest_dt = cursor.with_timezone(&guest_tz);
                    let host_dt = cursor.with_timezone(&host_tz);
                    results.push(ComputedSlot {
                        start_utc: cursor,
                        end_utc: slot_end,
                        start_rfc3339: cursor.to_rfc3339(),
                        guest_label: guest_dt.format("%H:%M").to_string(),
                        host_label: host_dt.format("%H:%M").to_string(),
                        is_override,
                    });
                }
            }
            cursor += step;
        }
    }

    results.sort_by_key(|s| s.start_utc);
    results
}

#[allow(clippy::too_many_arguments)]
pub fn build_month_grid(
    year: i32,
    month: u32,
    selected_date: NaiveDate,
    host_tz: Tz,
    guest_tz: Tz,
    rules: &[AvailabilityRule],
    bookings: &[Booking],
    busy_blocks: &[BusyBlock],
    duration_minutes: i64,
    buffer_minutes: i64,
    daily_cap: i64,
    evening_override: bool,
    now: DateTime<Utc>,
    ignore_booking_id: Option<i64>,
) -> (Vec<CalendarCell>, HashMap<NaiveDate, Vec<ComputedSlot>>) {
    let first_day = NaiveDate::from_ymd_opt(year, month, 1).expect("valid month");
    let leading_blanks = first_day.weekday().num_days_from_monday() as usize;
    let days_in_month = days_in_month(year, month);

    let mut cells = Vec::new();
    for _ in 0..leading_blanks {
        cells.push(CalendarCell {
            day_num: String::new(),
            date_iso: String::new(),
            is_empty: true,
            is_available: false,
            is_selected: false,
        });
    }

    let mut slot_map = HashMap::new();
    for day in 1..=days_in_month {
        let d = NaiveDate::from_ymd_opt(year, month, day).expect("valid day");
        let slots = compute_slots_for_date(
            d,
            host_tz,
            guest_tz,
            rules,
            bookings,
            busy_blocks,
            duration_minutes,
            buffer_minutes,
            daily_cap,
            evening_override,
            now,
            ignore_booking_id,
        );
        let is_available = !slots.is_empty();
        slot_map.insert(d, slots);
        cells.push(CalendarCell {
            day_num: day.to_string(),
            date_iso: d.format("%Y-%m-%d").to_string(),
            is_empty: false,
            is_available,
            is_selected: d == selected_date,
        });
    }

    (cells, slot_map)
}

pub fn days_in_month(year: i32, month: u32) -> u32 {
    let (next_year, next_month) = if month == 12 {
        (year + 1, 1)
    } else {
        (year, month + 1)
    };
    let next_first = NaiveDate::from_ymd_opt(next_year, next_month, 1).expect("valid next month");
    (next_first - Duration::days(1)).day()
}

pub fn prev_next_month(year: i32, month: u32) -> ((i32, u32), (i32, u32)) {
    let prev = if month == 1 {
        (year - 1, 12)
    } else {
        (year, month - 1)
    };
    let next = if month == 12 {
        (year + 1, 1)
    } else {
        (year, month + 1)
    };
    (prev, next)
}

use chrono::{DateTime, Duration, NaiveDate, Utc};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

use crate::slots::{compute_slots_for_date, parse_tz};
use crate::AppState;

const ALL_SCOPES: &[&str] = &[
    "read:slots",
    "read:bookings",
    "write:burn_links",
    "write:bookings",
];

pub fn has_scope(granted: &[String], required: &str) -> bool {
    granted
        .iter()
        .any(|s| s == "*" || s.eq_ignore_ascii_case(required))
}

pub fn parse_scopes(csv: &str) -> Vec<String> {
    csv.split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

pub fn handle_jsonrpc(state: &AppState, request: &Value, granted_scopes: &[String]) -> Option<Value> {
    let id = request.get("id").cloned();
    let method = request.get("method").and_then(|m| m.as_str()).unwrap_or("");
    let params = request.get("params").cloned().unwrap_or_else(|| json!({}));

    // Notifications have no id and expect no response
    if method == "notifications/initialized" && id.is_none() {
        return None;
    }

    let req_id = id.unwrap_or(Value::Null);

    let response = match method {
        "initialize" => json!({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {
                "protocolVersion": "2024-11-05",
                "capabilities": {
                    "tools": {}
                },
                "serverInfo": {
                    "name": "rustcal",
                    "version": state.version
                }
            }
        }),
        "ping" => json!({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {}
        }),
        "tools/list" => json!({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {
                "tools": tool_definitions()
            }
        }),
        "tools/call" => {
            let tool_name = params.get("name").and_then(|n| n.as_str()).unwrap_or("");
            let args = params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            match execute_tool(state, tool_name, &args, granted_scopes) {
                Ok(text) => json!({
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "result": {
                        "content": [{ "type": "text", "text": text }],
                        "isError": false
                    }
                }),
                Err((code, msg)) => json!({
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "error": { "code": code, "message": msg }
                }),
            }
        }
        _ => json!({
            "jsonrpc": "2.0",
            "id": req_id,
            "error": { "code": -32601, "message": format!("Method not found: {method}") }
        }),
    };

    Some(response)
}

pub fn tool_definitions() -> Value {
    json!([
        {
            "name": "list_free_slots",
            "description": "Returns open booking slots for a date range in host and requested timezone.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "from_date": { "type": "string", "description": "Start date YYYY-MM-DD" },
                    "to_date": { "type": "string", "description": "End date YYYY-MM-DD (inclusive, max 14 days)" },
                    "meeting_slug": { "type": "string", "description": "Meeting slug, defaults to '30m'" },
                    "timezone": { "type": "string", "description": "IANA timezone, defaults to host timezone" },
                    "evening_override": { "type": "boolean", "description": "Include 18:00-21:00 evening override slots" }
                },
                "required": ["from_date"]
            }
        },
        {
            "name": "create_burn_link",
            "description": "Mints a 1-time invite URL stored in SQLite that expires immediately after booking.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "guest_name": { "type": "string", "description": "Invitee name shown on the personal banner" },
                    "meeting_slug": { "type": "string", "description": "Meeting slug, defaults to '30m'" },
                    "evening_override": { "type": "boolean", "description": "Unlock 18:00-21:00 evening slots for this link" }
                },
                "required": ["guest_name"]
            }
        },
        {
            "name": "list_bookings",
            "description": "Lists upcoming confirmed bookings from SQLite.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "include_cancelled": { "type": "boolean" },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 100 }
                }
            }
        },
        {
            "name": "block_focus_time",
            "description": "Inserts a local busy block into SQLite to protect deep-work hours.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "start_rfc3339": { "type": "string", "description": "Start timestamp in RFC3339 format" },
                    "end_rfc3339": { "type": "string", "description": "End timestamp in RFC3339 format" },
                    "title": { "type": "string", "description": "Short reason, e.g. 'Deep work'" }
                },
                "required": ["start_rfc3339", "end_rfc3339"]
            }
        },
        {
            "name": "reschedule_booking",
            "description": "Moves an existing confirmed booking to a new RFC3339 start timestamp.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "reference_or_id": { "type": "string", "description": "Booking reference (e.g. RC-2027-0114-AB12) or numeric ID" },
                    "new_start_rfc3339": { "type": "string", "description": "New start time in RFC3339 format" }
                },
                "required": ["reference_or_id", "new_start_rfc3339"]
            }
        },
        {
            "name": "upsert_meeting_type",
            "description": "Creates or updates a meeting type (e.g. /15m, /60m, /intro) with custom duration and title.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "slug": { "type": "string", "description": "URL slug like '15m', '60m', or 'intro'" },
                    "title": { "type": "string", "description": "Display title shown to invitees" },
                    "duration_minutes": { "type": "integer", "minimum": 10, "maximum": 240 },
                    "location_label": { "type": "string", "description": "Badge label, defaults to 'Google Meet / Auto-Jitsi'" },
                    "description": { "type": "string", "description": "Optional meeting description" },
                    "topic_color": { "type": "string", "description": "Optional hex color dot for the topic directory, e.g. '#F97316'" },
                    "show_on_directory": { "type": "boolean", "description": "Whether to list this topic on the public home page (/); defaults to true" }
                },
                "required": ["slug", "title", "duration_minutes"]
            }
        }
    ])
}

fn execute_tool(
    state: &AppState,
    name: &str,
    args: &Value,
    granted_scopes: &[String],
) -> Result<String, (i64, String)> {
    match name {
        "list_free_slots" => {
            if !has_scope(granted_scopes, "read:slots") {
                return Err((-32003, "Missing required scope: read:slots".to_string()));
            }
            let from_s = args
                .get("from_date")
                .and_then(|v| v.as_str())
                .ok_or((-32602, "from_date (YYYY-MM-DD) is required".to_string()))?;
            let from_date = NaiveDate::parse_from_str(from_s, "%Y-%m-%d")
                .map_err(|_| (-32602, "Invalid from_date format; expected YYYY-MM-DD".to_string()))?;
            let to_date = args
                .get("to_date")
                .and_then(|v| v.as_str())
                .and_then(|s| NaiveDate::parse_from_str(s, "%Y-%m-%d").ok())
                .unwrap_or(from_date);
            let max_days = ((to_date - from_date).num_days() + 1).clamp(1, 14);
            let slug = args
                .get("meeting_slug")
                .and_then(|v| v.as_str())
                .unwrap_or("30m");
            let evening_override = args
                .get("evening_override")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);

            let db = state
                .db
                .lock()
                .map_err(|_| (-32603, "db lock error".to_string()))?;
            let settings = db
                .get_settings()
                .map_err(|e| (-32603, e.to_string()))?;
            let meeting = db
                .get_meeting_type_by_slug(slug)
                .map_err(|e| (-32603, e.to_string()))?
                .ok_or((-32602, format!("Meeting type '{slug}' not found")))?;
            let rules = db
                .list_availability_rules()
                .map_err(|e| (-32603, e.to_string()))?;

            let range_start = Utc::now() - Duration::days(1);
            let range_end = Utc::now() + Duration::days(365);
            let bookings = db
                .list_confirmed_bookings_in_range(range_start, range_end)
                .map_err(|e| (-32603, e.to_string()))?;
            let busy_blocks = db
                .list_busy_blocks_in_range(range_start, range_end)
                .map_err(|e| (-32603, e.to_string()))?;

            let host_tz = parse_tz(&settings.host_timezone);
            let guest_tz = args
                .get("timezone")
                .and_then(|v| v.as_str())
                .map(parse_tz)
                .unwrap_or(host_tz);

            let mut days_out = Vec::new();
            let now = Utc::now();
            for offset in 0..max_days {
                let d = from_date + Duration::days(offset);
                let slots = compute_slots_for_date(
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
                    None,
                );
                days_out.push(json!({
                    "date": d.format("%Y-%m-%d").to_string(),
                    "slots": slots
                }));
            }

            Ok(serde_json::to_string_pretty(&json!({
                "meeting_slug": slug,
                "duration_minutes": meeting.duration_minutes,
                "host_timezone": settings.host_timezone,
                "days": days_out
            }))
            .unwrap_or_default())
        }
        "create_burn_link" => {
            if !has_scope(granted_scopes, "write:burn_links") {
                return Err((
                    -32003,
                    "Missing required scope: write:burn_links".to_string(),
                ));
            }
            let guest_name = args
                .get("guest_name")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or((-32602, "guest_name is required".to_string()))?;
            let slug = args
                .get("meeting_slug")
                .and_then(|v| v.as_str())
                .unwrap_or("30m");
            let evening_override = args
                .get("evening_override")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);

            let db = state
                .db
                .lock()
                .map_err(|_| (-32603, "db lock error".to_string()))?;
            let settings = db
                .get_settings()
                .map_err(|e| (-32603, e.to_string()))?;
            let link = db
                .create_burn_link(slug, guest_name, evening_override)
                .map_err(|e| (-32603, e.to_string()))?;
            let full_url = format!(
                "{}/{}?t={}",
                settings.public_base_url.trim_end_matches('/'),
                link.meeting_slug,
                link.token
            );

            Ok(serde_json::to_string_pretty(&json!({
                "url": full_url,
                "token": link.token,
                "guest_name": link.guest_name,
                "evening_override": link.evening_override,
                "status": link.status
            }))
            .unwrap_or_default())
        }
        "list_bookings" => {
            if !has_scope(granted_scopes, "read:bookings") {
                return Err((-32003, "Missing required scope: read:bookings".to_string()));
            }
            let include_cancelled = args
                .get("include_cancelled")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let limit = args
                .get("limit")
                .and_then(|v| v.as_i64())
                .unwrap_or(25)
                .clamp(1, 100);
            let db = state
                .db
                .lock()
                .map_err(|_| (-32603, "db lock error".to_string()))?;
            let bookings = db
                .list_bookings(include_cancelled, limit)
                .map_err(|e| (-32603, e.to_string()))?;
            Ok(serde_json::to_string_pretty(&bookings).unwrap_or_default())
        }
        "block_focus_time" => {
            if !has_scope(granted_scopes, "write:bookings") {
                return Err((-32003, "Missing required scope: write:bookings".to_string()));
            }
            let start_s = args
                .get("start_rfc3339")
                .and_then(|v| v.as_str())
                .ok_or((-32602, "start_rfc3339 is required".to_string()))?;
            let end_s = args
                .get("end_rfc3339")
                .and_then(|v| v.as_str())
                .ok_or((-32602, "end_rfc3339 is required".to_string()))?;
            let title = args
                .get("title")
                .and_then(|v| v.as_str())
                .unwrap_or("Focus time");
            let start = DateTime::parse_from_rfc3339(start_s)
                .map_err(|_| (-32602, "Invalid start_rfc3339".to_string()))?
                .with_timezone(&Utc);
            let end = DateTime::parse_from_rfc3339(end_s)
                .map_err(|_| (-32602, "Invalid end_rfc3339".to_string()))?
                .with_timezone(&Utc);
            if end <= start {
                return Err((-32602, "end_rfc3339 must be after start_rfc3339".to_string()));
            }
            let db = state
                .db
                .lock()
                .map_err(|_| (-32603, "db lock error".to_string()))?;
            let block = db
                .add_busy_block("focus", title, start, end)
                .map_err(|e| (-32603, e.to_string()))?;
            Ok(serde_json::to_string_pretty(&block).unwrap_or_default())
        }
        "reschedule_booking" => {
            if !has_scope(granted_scopes, "write:bookings") {
                return Err((-32003, "Missing required scope: write:bookings".to_string()));
            }
            let key = args
                .get("reference_or_id")
                .and_then(|v| v.as_str())
                .ok_or((-32602, "reference_or_id is required".to_string()))?;
            let new_start_s = args
                .get("new_start_rfc3339")
                .and_then(|v| v.as_str())
                .ok_or((-32602, "new_start_rfc3339 is required".to_string()))?;
            let new_start = DateTime::parse_from_rfc3339(new_start_s)
                .map_err(|_| (-32602, "Invalid new_start_rfc3339".to_string()))?
                .with_timezone(&Utc);
            if new_start <= Utc::now() {
                return Err((
                    -32602,
                    "new_start_rfc3339 must be in the future".to_string(),
                ));
            }

            let (updated, settings, meeting) = {
                let mut db = state
                    .db
                    .lock()
                    .map_err(|_| (-32603, "db lock error".to_string()))?;
                let settings = db
                    .get_settings()
                    .map_err(|e| (-32603, e.to_string()))?;
                let existing = db
                    .get_booking_by_ref_or_id(key)
                    .map_err(|e| (-32603, e.to_string()))?
                    .ok_or((-32602, format!("Booking '{key}' not found")))?;
                let duration = existing.end_utc - existing.start_utc;
                let new_end = new_start + duration;
                let updated = db
                    .reschedule_booking_atomic(
                        existing.id,
                        new_start,
                        new_end,
                        settings.buffer_minutes,
                    )
                    .map_err(|e| (-32000, e.to_string()))?;
                let meeting = db
                    .get_meeting_type_by_slug(&updated.meeting_slug)
                    .ok()
                    .flatten()
                    .unwrap_or(crate::db::MeetingType {
                        id: 0,
                        slug: updated.meeting_slug.clone(),
                        title: "Scheduled Meeting".to_string(),
                        duration_minutes: duration.num_minutes(),
                        description: String::new(),
                        location_label: String::new(),
                        active: true,
                        topic_color: "#F97316".to_string(),
                        show_on_directory: true,
                    });
                (updated, settings, meeting)
            };

            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                let state_clone = state.clone();
                let updated_clone = updated.clone();
                handle.spawn(crate::providers::dispatch_notifications(
                    state_clone,
                    settings,
                    updated_clone,
                    meeting,
                    crate::providers::NotificationKind::Rescheduled,
                ));
            }

            Ok(serde_json::to_string_pretty(&updated).unwrap_or_default())
        }
        "upsert_meeting_type" => {
            if !has_scope(granted_scopes, "write:bookings") {
                return Err((-32003, "Missing required scope: write:bookings".to_string()));
            }
            let slug = args
                .get("slug")
                .and_then(|v| v.as_str())
                .ok_or((-32602, "slug is required".to_string()))?;
            let title = args
                .get("title")
                .and_then(|v| v.as_str())
                .ok_or((-32602, "title is required".to_string()))?;
            let duration = args
                .get("duration_minutes")
                .and_then(|v| v.as_i64())
                .ok_or((-32602, "duration_minutes is required".to_string()))?;
            let location_label = args
                .get("location_label")
                .and_then(|v| v.as_str())
                .unwrap_or("Google Meet / Auto-Jitsi");
            let description = args
                .get("description")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let topic_color_opt = args.get("topic_color").and_then(|v| v.as_str());
            let show_dir_opt = args.get("show_on_directory").and_then(|v| v.as_bool());

            let db = state
                .db
                .lock()
                .map_err(|_| (-32603, "db lock error".to_string()))?;
            let settings = db
                .get_settings()
                .map_err(|e| (-32603, e.to_string()))?;
            let mt = if topic_color_opt.is_some() || show_dir_opt.is_some() {
                let existing = db.get_meeting_type_by_slug(slug).ok().flatten();
                let color = topic_color_opt
                    .or_else(|| existing.as_ref().map(|m| m.topic_color.as_str()))
                    .unwrap_or("#F97316");
                let show_dir = show_dir_opt
                    .or_else(|| existing.as_ref().map(|m| m.show_on_directory))
                    .unwrap_or(true);
                db.upsert_meeting_type_full(
                    slug,
                    title,
                    duration,
                    location_label,
                    description,
                    color,
                    show_dir,
                )
            } else {
                db.upsert_meeting_type(slug, title, duration, location_label, description)
            }
            .map_err(|e| (-32602, e))?;
            let public_url = format!(
                "{}/{}",
                settings.public_base_url.trim_end_matches('/'),
                mt.slug
            );
            Ok(serde_json::to_string_pretty(&json!({
                "id": mt.id,
                "slug": mt.slug,
                "title": mt.title,
                "duration_minutes": mt.duration_minutes,
                "location_label": mt.location_label,
                "description": mt.description,
                "topic_color": mt.topic_color,
                "show_on_directory": mt.show_on_directory,
                "public_url": public_url
            }))
            .unwrap_or_default())
        }
        _ => Err((-32601, format!("Unknown tool: {name}"))),
    }
}

pub async fn run_stdio(state: AppState) -> Result<(), String> {
    let stdin = tokio::io::stdin();
    let mut stdout = tokio::io::stdout();
    let mut reader = BufReader::new(stdin).lines();
    let full_scopes: Vec<String> = ALL_SCOPES.iter().map(|s| s.to_string()).collect();

    while let Some(line) = reader.next_line().await.map_err(|e| e.to_string())? {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let req: Value = match serde_json::from_str(trimmed) {
            Ok(v) => v,
            Err(err) => {
                let err_resp = json!({
                    "jsonrpc": "2.0",
                    "id": Value::Null,
                    "error": { "code": -32700, "message": format!("Parse error: {err}") }
                });
                let mut out = serde_json::to_string(&err_resp).unwrap_or_default();
                out.push('\n');
                stdout
                    .write_all(out.as_bytes())
                    .await
                    .map_err(|e| e.to_string())?;
                stdout.flush().await.map_err(|e| e.to_string())?;
                continue;
            }
        };

        if let Some(resp) = handle_jsonrpc(&state, &req, &full_scopes) {
            let mut out = serde_json::to_string(&resp).unwrap_or_default();
            out.push('\n');
            stdout
                .write_all(out.as_bytes())
                .await
                .map_err(|e| e.to_string())?;
            stdout.flush().await.map_err(|e| e.to_string())?;
        }
    }

    Ok(())
}

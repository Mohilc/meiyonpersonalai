//! Proactive Reminder Scheduler, Natural-Language IST Time Parser & Delivery.

use crate::db::Db;
use crate::models::{ReminderCreate, ReminderResponse};
use chrono::{DateTime, Duration, FixedOffset, NaiveDateTime, NaiveTime, Utc};
use regex::Regex;
use rusqlite::{params, OptionalExtension};
use uuid::Uuid;

pub fn ist_offset() -> FixedOffset {
    FixedOffset::east_opt(5 * 3600 + 1800).unwrap()
}

pub fn format_ist_timestamp(utc_iso: &str) -> String {
    if let Ok(dt) = DateTime::parse_from_rfc3339(&utc_iso.replace('Z', "+00:00")) {
        return dt.with_timezone(&ist_offset()).format("%a, %b %d at %I:%M %p IST").to_string();
    }
    utc_iso.to_string()
}

pub fn parse_flexible_remind_time(when_str: &str) -> String {
    let raw = when_str.trim();
    if raw.is_empty() {
        return (Utc::now() + Duration::minutes(30)).to_rfc3339();
    }
    if let Ok(dt) = DateTime::parse_from_rfc3339(&raw.replace('Z', "+00:00")) {
        return dt.with_timezone(&Utc).to_rfc3339();
    }
    if let Ok(ndt) = NaiveDateTime::parse_from_str(raw, "%Y-%m-%d %H:%M") {
        let local = ndt.and_local_timezone(ist_offset()).unwrap();
        return local.with_timezone(&Utc).to_rfc3339();
    }

    let low = raw.to_lowercase();
    let rel_re = Regex::new(r"(?i)(?:in\s+)?(\d+(?:\.\d+)?)\s*(s|sec|secs|second|seconds|m|min|mins|minute|minutes|h|hr|hrs|hour|hours|d|day|days)\b").unwrap();
    if let Some(c) = rel_re.captures(&low) {
        let qty: f64 = c[1].parse().unwrap_or(30.0);
        let u = &c[2];
        let secs = if u.starts_with('s') {
            qty as i64
        } else if u.starts_with('m') {
            (qty * 60.0) as i64
        } else if u.starts_with('h') {
            (qty * 3600.0) as i64
        } else {
            (qty * 86400.0) as i64
        };
        return (Utc::now() + Duration::seconds(secs.max(1))).to_rfc3339();
    }

    let now_ist = Utc::now().with_timezone(&ist_offset());
    let mut target_date = now_ist.date_naive();
    if low.contains("tomorrow") || low.contains("tmrw") {
        target_date = target_date + Duration::days(1);
    }
    let tm_re = Regex::new(r"\b(\d{1,2})(?::(\d{2}))?\s*(am|pm)?\b").unwrap();
    if let Some(c) = tm_re.captures(&low) {
        let mut h: u32 = c[1].parse().unwrap_or(9);
        let m: u32 = c.get(2).and_then(|x| x.as_str().parse().ok()).unwrap_or(0);
        if let Some(ap) = c.get(3).map(|x| x.as_str()) {
            if ap == "pm" && h < 12 { h += 12; }
            if ap == "am" && h == 12 { h = 0; }
        }
        if h <= 23 && m <= 59 {
            let nt = NaiveTime::from_hms_opt(h, m, 0).unwrap();
            let mut cand = target_date.and_time(nt).and_local_timezone(ist_offset()).unwrap();
            if cand <= now_ist && !low.contains("today") && !low.contains("tomorrow") && !low.contains("tmrw") {
                cand = cand + Duration::days(1);
            }
            return cand.with_timezone(&Utc).to_rfc3339();
        }
    }
    (Utc::now() + Duration::hours(1)).to_rfc3339()
}

pub fn create_reminder(db: &Db, data: &ReminderCreate) -> Result<ReminderResponse, String> {
    let id = Uuid::new_v4().to_string();
    let now = Utc::now().to_rfc3339();
    let conn = db.open().map_err(|e| e.to_string())?;
    conn.execute(
        "INSERT INTO reminders (id, task_id, remind_at, status, channel, delivery_message, created_at)
         VALUES (?1, ?2, ?3, 'SCHEDULED', ?4, ?5, ?6);",
        params![id, data.task_id, data.remind_at, data.channel, data.delivery_message, now],
    )
    .map_err(|e| e.to_string())?;
    get_reminder(db, &id)?.ok_or_else(|| "Reminder creation failed.".into())
}

pub fn get_reminder(db: &Db, id: &str) -> Result<Option<ReminderResponse>, String> {
    let conn = db.open().map_err(|e| e.to_string())?;
    conn.query_row(
        "SELECT id, task_id, remind_at, status, channel, delivery_message, delivery_timestamp, snooze_count, created_at
         FROM reminders WHERE id = ?1;",
        params![id],
        map_rem,
    )
    .optional()
    .map_err(|e| e.to_string())
}

pub fn list_reminders(db: &Db, status: Option<&str>) -> Vec<ReminderResponse> {
    let Ok(conn) = db.open() else { return Vec::new(); };
    if let Some(st) = status {
        let Ok(mut stmt) = conn.prepare(
            "SELECT id, task_id, remind_at, status, channel, delivery_message, delivery_timestamp, snooze_count, created_at
             FROM reminders WHERE status = ?1 ORDER BY remind_at ASC;"
        ) else { return Vec::new(); };
        let Ok(rows) = stmt.query_map(params![st], map_rem) else { return Vec::new(); };
        return rows.filter_map(|x| x.ok()).collect();
    }
    let Ok(mut stmt) = conn.prepare(
        "SELECT id, task_id, remind_at, status, channel, delivery_message, delivery_timestamp, snooze_count, created_at
         FROM reminders ORDER BY remind_at ASC;"
    ) else { return Vec::new(); };
    let Ok(rows) = stmt.query_map([], map_rem) else { return Vec::new(); };
    rows.filter_map(|x| x.ok()).collect()
}

pub fn resolve_reminder_by_prefix(db: &Db, target: &str) -> Option<ReminderResponse> {
    let clean = target.trim();
    let active = [list_reminders(db, Some("SCHEDULED")), list_reminders(db, Some("DELIVERED"))].concat();
    if let Some(stripped) = clean.strip_prefix('r').or_else(|| clean.strip_prefix('R')) {
        if let Ok(idx) = stripped.parse::<usize>() {
            if idx >= 1 && idx <= active.len() {
                return Some(active[idx - 1].clone());
            }
        }
    }
    if let Ok(idx) = clean.parse::<usize>() {
        if idx >= 1 && idx <= active.len() {
            return Some(active[idx - 1].clone());
        }
    }
    let low = clean.to_lowercase();
    active.into_iter().find(|r| {
        r.id.to_lowercase().starts_with(&low)
            || r.delivery_message.as_ref().map(|m| m.to_lowercase().contains(&low)).unwrap_or(false)
    })
}

pub fn snooze_reminder(db: &Db, remind_id: &str, minutes: i64) -> Result<Option<ReminderResponse>, String> {
    let Some(cur) = get_reminder(db, remind_id)? else { return Ok(None); };
    let new_at = (Utc::now() + Duration::minutes(minutes.max(1))).to_rfc3339();
    let conn = db.open().map_err(|e| e.to_string())?;
    conn.execute(
        "UPDATE reminders SET remind_at = ?1, status = 'SCHEDULED', snooze_count = snooze_count + 1 WHERE id = ?2;",
        params![new_at, cur.id],
    )
    .map_err(|e| e.to_string())?;
    get_reminder(db, &cur.id)
}

pub fn dismiss_reminder(db: &Db, remind_id: &str) -> Result<Option<ReminderResponse>, String> {
    let Some(cur) = get_reminder(db, remind_id)? else { return Ok(None); };
    let conn = db.open().map_err(|e| e.to_string())?;
    conn.execute("UPDATE reminders SET status = 'DISMISSED' WHERE id = ?1;", params![cur.id])
        .map_err(|e| e.to_string())?;
    get_reminder(db, &cur.id)
}

pub fn process_due_reminders(db: &Db) -> Vec<ReminderResponse> {
    let now = Utc::now().to_rfc3339();
    let scheduled = list_reminders(db, Some("SCHEDULED"));
    let mut delivered = Vec::new();
    let Ok(conn) = db.open() else { return delivered; };
    for r in scheduled {
        if r.remind_at <= now {
            if conn.execute(
                "UPDATE reminders SET status = 'DELIVERED', delivery_timestamp = ?1 WHERE id = ?2;",
                params![now, r.id],
            ).is_ok() {
                if let Ok(Some(updated)) = get_reminder(db, &r.id) {
                    delivered.push(updated);
                }
            }
        }
    }
    delivered
}

fn map_rem(r: &rusqlite::Row<'_>) -> rusqlite::Result<ReminderResponse> {
    Ok(ReminderResponse {
        id: r.get(0)?,
        task_id: r.get(1)?,
        remind_at: r.get(2)?,
        status: r.get(3)?,
        channel: r.get(4)?,
        delivery_message: r.get(5)?,
        delivery_timestamp: r.get(6)?,
        snooze_count: r.get(7)?,
        created_at: r.get(8)?,
    })
}

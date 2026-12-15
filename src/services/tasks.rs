//! Task CRUD & Priority Commitment Persistence Service.

use crate::db::Db;
use crate::models::{ReminderResponse, TaskCreate, TaskResponse, TaskUpdate};
use chrono::{DateTime, Duration, Utc};
use rusqlite::{params, OptionalExtension};
use uuid::Uuid;

fn get_reminders_for_task(conn: &rusqlite::Connection, task_id: &str) -> Vec<ReminderResponse> {
    let Ok(mut stmt) = conn.prepare(
        "SELECT id, task_id, remind_at, status, channel, delivery_message, delivery_timestamp, snooze_count, created_at
         FROM reminders WHERE task_id = ?1 ORDER BY remind_at ASC;"
    ) else { return Vec::new(); };
    let Ok(rows) = stmt.query_map(params![task_id], |r| {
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
    }) else { return Vec::new(); };
    rows.filter_map(|x| x.ok()).collect()
}

fn map_task(conn: &rusqlite::Connection, r: &rusqlite::Row<'_>) -> rusqlite::Result<TaskResponse> {
    let id: String = r.get(0)?;
    let rems = get_reminders_for_task(conn, &id);
    Ok(TaskResponse {
        id,
        title: r.get(1)?,
        description: r.get(2)?,
        due_date: r.get(3)?,
        priority: r.get(4)?,
        status: r.get(5)?,
        category: r.get(6)?,
        source: r.get(7)?,
        related_entity_type: r.get(8)?,
        related_entity_id: r.get(9)?,
        recurrence: r.get(10)?,
        is_confirmed: r.get::<_, i64>(11)? != 0,
        created_at: r.get(12)?,
        updated_at: r.get(13)?,
        completed_at: r.get(14)?,
        reminders: rems,
    })
}

pub fn create_task(db: &Db, data: &TaskCreate) -> Result<TaskResponse, String> {
    let task_id = Uuid::new_v4().to_string();
    let now = Utc::now().to_rfc3339();
    let conn = db.open().map_err(|e| e.to_string())?;
    conn.execute(
        "INSERT INTO tasks (id, title, description, due_date, priority, status, category, source, related_entity_type, related_entity_id, recurrence, is_confirmed, created_at, updated_at, completed_at)
         VALUES (?1, ?2, ?3, ?4, ?5, 'PENDING', ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?12, NULL);",
        params![
            task_id,
            data.title.trim(),
            data.description,
            data.due_date,
            data.priority,
            data.category,
            data.source,
            data.related_entity_type,
            data.related_entity_id,
            data.recurrence,
            if data.is_confirmed { 1 } else { 0 },
            now
        ],
    )
    .map_err(|e| e.to_string())?;

    if let (Some(mins), Some(due_str)) = (data.reminder_minutes_before, data.due_date.as_ref()) {
        if let Ok(dt) = DateTime::parse_from_rfc3339(&due_str.replace('Z', "+00:00")) {
            let remind_at = (dt.with_timezone(&Utc) - Duration::minutes(mins)).to_rfc3339();
            let _ = conn.execute(
                "INSERT INTO reminders (id, task_id, remind_at, status, channel, delivery_message, created_at)
                 VALUES (?1, ?2, ?3, 'SCHEDULED', 'DASHBOARD', ?4, ?5);",
                params![Uuid::new_v4().to_string(), task_id, remind_at, format!("Reminder: {} is due soon!", data.title), now],
            );
        }
    }

    get_task(db, &task_id)?.ok_or_else(|| "Task creation verification failed.".into())
}

pub fn get_task(db: &Db, id_or_prefix: &str) -> Result<Option<TaskResponse>, String> {
    let conn = db.open().map_err(|e| e.to_string())?;
    let clean = id_or_prefix.trim();
    let prefix = format!("{}%", clean);
    let row_opt = conn
        .query_row(
            "SELECT id, title, description, due_date, priority, status, category, source, related_entity_type, related_entity_id, recurrence, is_confirmed, created_at, updated_at, completed_at
             FROM tasks WHERE id = ?1 OR id LIKE ?2 LIMIT 1;",
            params![clean, prefix],
            |r| map_task(&conn, r),
        )
        .optional()
        .map_err(|e| e.to_string())?;
    Ok(row_opt)
}

pub fn list_tasks(db: &Db, status: Option<&str>, limit: i64) -> Vec<TaskResponse> {
    let Ok(conn) = db.open() else { return Vec::new(); };
    let sql = if status.is_some() {
        "SELECT id, title, description, due_date, priority, status, category, source, related_entity_type, related_entity_id, recurrence, is_confirmed, created_at, updated_at, completed_at
         FROM tasks WHERE status = ?1 ORDER BY priority ASC, COALESCE(due_date,'9999') ASC, created_at DESC LIMIT ?2;"
    } else {
        "SELECT id, title, description, due_date, priority, status, category, source, related_entity_type, related_entity_id, recurrence, is_confirmed, created_at, updated_at, completed_at
         FROM tasks ORDER BY CASE status WHEN 'PENDING' THEN 0 WHEN 'IN_PROGRESS' THEN 1 ELSE 2 END, priority ASC, COALESCE(due_date,'9999') ASC LIMIT ?1;"
    };
    let Ok(mut stmt) = conn.prepare(sql) else { return Vec::new(); };
    if let Some(st) = status {
        let Ok(rows) = stmt.query_map(params![st.trim().to_uppercase(), limit.clamp(1, 200)], |r| map_task(&conn, r)) else { return Vec::new(); };
        rows.filter_map(|x| x.ok()).collect()
    } else {
        let Ok(rows) = stmt.query_map(params![limit.clamp(1, 200)], |r| map_task(&conn, r)) else { return Vec::new(); };
        rows.filter_map(|x| x.ok()).collect()
    }
}

pub fn update_task(db: &Db, task_id: &str, upd: &TaskUpdate) -> Result<Option<TaskResponse>, String> {
    let Some(cur) = get_task(db, task_id)? else { return Ok(None); };
    let now = Utc::now().to_rfc3339();
    let new_status = upd.status.as_ref().unwrap_or(&cur.status);
    let completed_at = if new_status == "COMPLETED" && cur.completed_at.is_none() {
        Some(now.clone())
    } else {
        cur.completed_at.clone()
    };
    let conn = db.open().map_err(|e| e.to_string())?;
    conn.execute(
        "UPDATE tasks SET title = ?1, description = ?2, due_date = ?3, priority = ?4, status = ?5, category = ?6, recurrence = ?7, is_confirmed = ?8, updated_at = ?9, completed_at = ?10 WHERE id = ?11;",
        params![
            upd.title.as_ref().unwrap_or(&cur.title),
            upd.description.as_ref().or(cur.description.as_ref()),
            upd.due_date.as_ref().or(cur.due_date.as_ref()),
            upd.priority.as_ref().unwrap_or(&cur.priority),
            new_status,
            upd.category.as_ref().unwrap_or(&cur.category),
            upd.recurrence.as_ref().or(cur.recurrence.as_ref()),
            if upd.is_confirmed.unwrap_or(cur.is_confirmed) { 1 } else { 0 },
            now,
            completed_at,
            cur.id
        ],
    )
    .map_err(|e| e.to_string())?;
    get_task(db, &cur.id)
}

pub fn complete_task(db: &Db, id_or_prefix: &str) -> Result<Option<TaskResponse>, String> {
    let Some(cur) = get_task(db, id_or_prefix)? else { return Ok(None); };
    let now = Utc::now().to_rfc3339();
    let conn = db.open().map_err(|e| e.to_string())?;
    conn.execute(
        "UPDATE tasks SET status = 'COMPLETED', completed_at = ?1, updated_at = ?1 WHERE id = ?2;",
        params![now, cur.id],
    )
    .map_err(|e| e.to_string())?;
    get_task(db, &cur.id)
}

pub fn delete_task(db: &Db, id_or_prefix: &str) -> bool {
    let Ok(Some(cur)) = get_task(db, id_or_prefix) else { return false; };
    let Ok(conn) = db.open() else { return false; };
    conn.execute("DELETE FROM tasks WHERE id = ?1;", params![cur.id])
        .map(|n| n > 0)
        .unwrap_or(false)
}

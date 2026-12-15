//! Tasks & Reminders MCP Server with Zapier Tasks JSON-RPC 2.0 & SQLite Sync.

use crate::config::AppSettings;
use crate::db::Db;
use crate::models::TaskCreate;
use crate::services::tasks;
use serde_json::{json, Value};
use std::time::Duration;
use uuid::Uuid;

pub async fn zapier_tasks_call(
    settings: &AppSettings,
    tool_name: &str,
    arguments: Value,
) -> Option<Value> {
    let url = settings.zapier_tasks_mcp_url.trim();
    if url.is_empty() {
        return None;
    }
    let client = reqwest::Client::builder().timeout(Duration::from_secs(12)).build().ok()?;
    let payload = json!({
        "jsonrpc": "2.0",
        "id": Uuid::new_v4().to_string(),
        "method": "tools/call",
        "params": { "name": tool_name, "arguments": arguments }
    });
    let resp = client
        .post(url)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json, text/event-stream")
        .json(&payload)
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let data: Value = resp.json().await.ok()?;
    if let Some(res) = data.get("result") {
        if let Some(text) = res.pointer("/content/0/text").and_then(|v| v.as_str()) {
            return serde_json::from_str::<Value>(text).ok().or_else(|| Some(json!({"raw": text})));
        }
        return Some(res.clone());
    }
    None
}

pub async fn create_and_sync_task(
    db: &Db,
    settings: &AppSettings,
    title: &str,
    priority: &str,
    due_date: Option<&str>,
) -> Result<Value, String> {
    let created = tasks::create_task(
        db,
        &TaskCreate {
            title: title.to_string(),
            description: None,
            due_date: due_date.map(str::to_string),
            priority: priority.to_string(),
            category: "GENERAL".into(),
            source: "MCP".into(),
            related_entity_type: None,
            related_entity_id: None,
            recurrence: None,
            is_confirmed: true,
            reminder_minutes_before: None,
        },
    )?;

    let synced_zapier = zapier_tasks_call(
        settings,
        "tasks_create_task",
        json!({"title": created.title, "due_date": created.due_date}),
    )
    .await
    .is_some();

    Ok(json!({
        "task": created,
        "synced_to_zapier": synced_zapier,
    }))
}

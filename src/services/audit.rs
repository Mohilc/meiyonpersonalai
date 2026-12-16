//! Audit Trail, HITL Approval Gates & Linked RPA Approval Resumption Service.

use crate::db::Db;
use crate::models::{ApprovalDecision, ApprovalRequest, AuditLogEntry};
use chrono::Utc;
use rusqlite::{params, OptionalExtension};
use serde_json::{json, Value};
use uuid::Uuid;

pub fn log_audit(
    db: &Db,
    action_type: &str,
    target_entity: &str,
    details: Option<&Value>,
    status: &str,
    mode: &str,
) -> Result<AuditLogEntry, String> {
    let id = Uuid::new_v4().to_string();
    let now = Utc::now().to_rfc3339();
    let details_str = details.map(|v| v.to_string()).unwrap_or_else(|| "{}".to_string());
    let conn = db.open().map_err(|e| e.to_string())?;
    conn.execute(
        "INSERT INTO audit_logs (id, action_type, target_entity, details, mode, status, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7);",
        params![id, action_type, target_entity, details_str, mode, status, now],
    )
    .map_err(|e| e.to_string())?;

    Ok(AuditLogEntry {
        id,
        action_type: action_type.to_string(),
        target_entity: target_entity.to_string(),
        details: Some(details_str),
        mode: mode.to_string(),
        status: status.to_string(),
        created_at: now,
    })
}

pub fn list_audit_logs(db: &Db, limit: i64) -> Vec<AuditLogEntry> {
    let Ok(conn) = db.open() else { return Vec::new(); };
    let Ok(mut stmt) = conn.prepare(
        "SELECT id, action_type, target_entity, details, mode, status, created_at
         FROM audit_logs ORDER BY created_at DESC LIMIT ?1;"
    ) else { return Vec::new(); };
    let Ok(rows) = stmt.query_map(params![limit.clamp(1, 200)], |r| {
        Ok(AuditLogEntry {
            id: r.get(0)?,
            action_type: r.get(1)?,
            target_entity: r.get(2)?,
            details: r.get(3)?,
            mode: r.get(4)?,
            status: r.get(5)?,
            created_at: r.get(6)?,
        })
    }) else { return Vec::new(); };
    rows.filter_map(|x| x.ok()).collect()
}

pub fn create_approval_request(
    db: &Db,
    title: &str,
    description: &str,
    action_payload: &Value,
    risk_level: &str,
    autonomy_mode: &str,
) -> Result<ApprovalRequest, String> {
    let id = Uuid::new_v4().to_string();
    let now = Utc::now().to_rfc3339();
    let payload_str = action_payload.to_string();
    let risk = risk_level.trim().to_uppercase();
    let conn = db.open().map_err(|e| e.to_string())?;
    conn.execute(
        "INSERT INTO approvals (id, title, description, action_payload, risk_level, status, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, 'PENDING', ?6);",
        params![id, title, description, payload_str, risk, now],
    )
    .map_err(|e| e.to_string())?;
    let _ = conn.execute(
        "INSERT INTO audit_logs (id, action_type, target_entity, details, mode, status, created_at)
         VALUES (?1, 'APPROVAL_REQUESTED', 'approval', ?2, ?3, 'PENDING_APPROVAL', ?4);",
        params![
            Uuid::new_v4().to_string(),
            json!({"approval_id": id, "title": title, "risk": risk}).to_string(),
            autonomy_mode,
            now
        ],
    );
    get_approval(db, &id)?.ok_or_else(|| "Failed to read newly created approval.".into())
}

pub fn get_approval(db: &Db, id_or_prefix: &str) -> Result<Option<ApprovalRequest>, String> {
    let conn = db.open().map_err(|e| e.to_string())?;
    let prefix = format!("{}%", id_or_prefix.trim());
    conn.query_row(
        "SELECT id, title, description, action_payload, risk_level, status, created_at, decided_at, decision_reason
         FROM approvals WHERE id = ?1 OR id LIKE ?2 ORDER BY created_at DESC LIMIT 1;",
        params![id_or_prefix.trim(), prefix],
        map_approval,
    )
    .optional()
    .map_err(|e| e.to_string())
}

pub fn list_approvals(db: &Db, status: Option<&str>) -> Vec<ApprovalRequest> {
    let Ok(conn) = db.open() else { return Vec::new(); };
    if let Some(st) = status.filter(|s| !s.trim().is_empty()) {
        let Ok(mut stmt) = conn.prepare(
            "SELECT id, title, description, action_payload, risk_level, status, created_at, decided_at, decision_reason
             FROM approvals WHERE status = ?1 ORDER BY created_at DESC;"
        ) else { return Vec::new(); };
        let Ok(rows) = stmt.query_map(params![st.trim().to_uppercase()], map_approval) else { return Vec::new(); };
        return rows.filter_map(|x| x.ok()).collect();
    }
    let Ok(mut stmt) = conn.prepare(
        "SELECT id, title, description, action_payload, risk_level, status, created_at, decided_at, decision_reason
         FROM approvals ORDER BY created_at DESC;"
    ) else { return Vec::new(); };
    let Ok(rows) = stmt.query_map([], map_approval) else { return Vec::new(); };
    rows.filter_map(|x| x.ok()).collect()
}

pub fn decide_approval(
    db: &Db,
    approval_id: &str,
    decision: &ApprovalDecision,
    autonomy_mode: &str,
) -> Result<Option<ApprovalRequest>, String> {
    let Some(cur) = get_approval(db, approval_id)? else {
        return Ok(None);
    };
    let dec = decision.decision.trim().to_uppercase();
    if dec != "APPROVED" && dec != "REJECTED" {
        return Err("Decision must be APPROVED or REJECTED.".into());
    }
    let now = Utc::now().to_rfc3339();
    let conn = db.open().map_err(|e| e.to_string())?;
    conn.execute(
        "UPDATE approvals SET status = ?1, decided_at = ?2, decision_reason = ?3 WHERE id = ?4;",
        params![dec, now, decision.reason, cur.id],
    )
    .map_err(|e| e.to_string())?;

    let _ = conn.execute(
        "INSERT INTO audit_logs (id, action_type, target_entity, details, mode, status, created_at)
         VALUES (?1, ?2, 'approval', ?3, ?4, 'SUCCESS', ?5);",
        params![
            Uuid::new_v4().to_string(),
            format!("APPROVAL_{}", dec),
            json!({"approval_id": cur.id, "title": cur.title, "reason": decision.reason}).to_string(),
            autonomy_mode,
            now
        ],
    );

    // Sync any linked RPA execution step & parent task state seamlessly
    if let Ok(Some((step_id, task_id))) = conn
        .query_row(
            "SELECT id, task_id FROM rpa_execution_steps WHERE approval_id = ?1 LIMIT 1;",
            params![cur.id],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
        )
        .optional()
    {
        if dec == "APPROVED" {
            let _ = conn.execute(
                "UPDATE rpa_execution_steps SET state = 'APPROVED' WHERE id = ?1;",
                params![step_id],
            );
            let _ = conn.execute(
                "UPDATE rpa_tasks SET state = 'QUEUED', updated_at = ?1 WHERE id = ?2 AND state = 'WAITING_FOR_APPROVAL';",
                params![now, task_id],
            );
        } else {
            let _ = conn.execute(
                "UPDATE rpa_execution_steps SET state = 'REJECTED', error_message = ?1, completed_at = ?2 WHERE id = ?3;",
                params![decision.reason.clone().unwrap_or_else(|| "Rejected by user".into()), now, step_id],
            );
            let _ = conn.execute(
                "UPDATE rpa_tasks SET state = 'CANCELLED', error_message = ?1, updated_at = ?2, completed_at = ?2 WHERE id = ?3;",
                params![decision.reason.clone().unwrap_or_else(|| "Action rejected by user HITL gate".into()), now, task_id],
            );
        }
    }
    drop(conn);

    // Feed real HITL approval/rejection outcome directly into Reinforcement Learning
    crate::services::rl::apply_outcome_reward(
        db,
        "outbound_comms",
        if dec == "APPROVED" { 1.0 } else { -0.75 },
        &format!("hitl_{}", dec.to_lowercase()),
    );

    get_approval(db, &cur.id)
}

/// Atomically verify an `APPROVED` request, enforce optional tool binding,
/// and mark it `EXECUTED` so it cannot be replayed.
pub fn consume_approved_action(
    db: &Db,
    approval_id: &str,
    expected_tools: &[&str],
) -> Result<Value, String> {
    consume_approved_action_checked(db, approval_id, expected_tools, |_| Ok(()))
}

pub fn consume_approved_action_checked<F>(
    db: &Db,
    approval_id: &str,
    expected_tools: &[&str],
    verify_payload: F,
) -> Result<Value, String>
where
    F: FnOnce(&Value) -> Result<(), String>,
{
    let clean_id = approval_id.trim();
    if clean_id.is_empty() {
        return Err("Missing approval_id: explicit human approval is required.".into());
    }
    let Some(cur) = get_approval(db, clean_id)? else {
        return Err(format!("Approval '{}' not found.", clean_id));
    };
    if cur.status != "APPROVED" {
        return Err(format!(
            "Approval '{}' has status '{}' (must be APPROVED first).",
            cur.id, cur.status
        ));
    }
    let payload: Value = serde_json::from_str(&cur.action_payload).unwrap_or_else(|_| json!({}));
    if !expected_tools.is_empty() {
        let actual = payload
            .get("tool_name")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        if actual.is_empty() || !expected_tools.contains(&actual) {
            return Err(format!(
                "Approval '{}' is bound to tool '{}', cannot execute {:?}.",
                cur.id, actual, expected_tools
            ));
        }
    }
    verify_payload(&payload)?;
    let now = Utc::now().to_rfc3339();
    let conn = db.open().map_err(|e| e.to_string())?;
    let changed = conn
        .execute(
            "UPDATE approvals SET status = 'EXECUTED', decided_at = COALESCE(decided_at, ?1)
             WHERE id = ?2 AND status = 'APPROVED';",
            params![now, cur.id],
        )
        .map_err(|e| e.to_string())?;
    if changed == 0 {
        return Err(format!(
            "Approval '{}' was already executed or is no longer APPROVED.",
            cur.id
        ));
    }
    let _ = conn.execute(
        "INSERT INTO audit_logs (id, action_type, target_entity, details, mode, status, created_at)
         VALUES (?1, 'APPROVAL_EXECUTED', 'approval', ?2, 'HITL', 'SUCCESS', ?3);",
        params![
            Uuid::new_v4().to_string(),
            json!({"approval_id": cur.id, "expected_tools": expected_tools}).to_string(),
            now
        ],
    );
    Ok(payload)
}

fn map_approval(r: &rusqlite::Row<'_>) -> rusqlite::Result<ApprovalRequest> {
    Ok(ApprovalRequest {
        id: r.get(0)?,
        title: r.get(1)?,
        description: r.get(2)?,
        action_payload: r.get(3)?,
        risk_level: r.get(4)?,
        status: r.get(5)?,
        created_at: r.get(6)?,
        decided_at: r.get(7)?,
        decision_reason: r.get(8)?,
    })
}

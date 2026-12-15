//! Unified MCP Registry, Connection Persistence & Tool Policy Dispatcher.

use crate::config::AppSettings;
use crate::db::Db;
use crate::mcp::{gmail, linkedin, tasks as mcp_tasks};
use crate::security::validate_tool_execution;
use crate::services::{audit, learning, okf, rag_jev, tasks as svc_tasks};
use chrono::Utc;
use rusqlite::params;
use serde_json::{json, Value};

#[derive(Debug, Clone)]
pub struct McpToolInfo {
    pub server: &'static str,
    pub tool: &'static str,
    pub description: &'static str,
    pub risk: &'static str,
}

pub fn list_mcp_tools() -> Vec<Value> {
    let tools = [
        McpToolInfo { server: "gmail-mcp", tool: "list_unread_emails", description: "Sync & list recent emails via Zapier/OAuth/TLS IMAP", risk: "LOW" },
        McpToolInfo { server: "gmail-mcp", tool: "read_email", description: "Read full triaged email by index or ID", risk: "LOW" },
        McpToolInfo { server: "gmail-mcp", tool: "send_email", description: "Transmit outbound email (HITL Approval Required)", risk: "HIGH" },
        McpToolInfo { server: "gmail-mcp", tool: "scan_placement_emails", description: "Identify placement/interview emails & extract dates", risk: "LOW" },
        McpToolInfo { server: "linkedin-mcp", tool: "get_linkedin_profile", description: "Retrieve verified profile & LinkedIn guidance", risk: "LOW" },
        McpToolInfo { server: "linkedin-mcp", tool: "list_recent_messages", description: "List LinkedIn recruiter interactions & invites", risk: "LOW" },
        McpToolInfo { server: "linkedin-mcp", tool: "publish_post", description: "Publish post to LinkedIn (HITL Approval Required)", risk: "HIGH" },
        McpToolInfo { server: "linkedin-mcp", tool: "send_connection_invite", description: "Send <300-char connection invite (HITL Approval Required)", risk: "MEDIUM" },
        McpToolInfo { server: "task-mcp", tool: "list_tasks", description: "List active commitments from SQLite", risk: "LOW" },
        McpToolInfo { server: "task-mcp", tool: "create_task", description: "Create & sync task to SQLite + Zapier Tasks", risk: "LOW" },
        McpToolInfo { server: "okf-rag-mcp", tool: "query_okf_rag", description: "Query canonical OKF Markdown + Hybrid RAG + JEV", risk: "LOW" },
        McpToolInfo { server: "okf-rag-mcp", tool: "search_memory", description: "Search durable learned rules & episodic facts", risk: "LOW" },
    ];
    tools
        .iter()
        .map(|t| json!({"server": t.server, "tool": t.tool, "description": t.description, "risk_level": t.risk}))
        .collect()
}

fn redact_endpoint(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if let Ok(u) = url::Url::parse(trimmed) {
        let host = u.host_str().unwrap_or("");
        if !host.is_empty() {
            return format!("{}://{}/[redacted]", u.scheme(), host);
        }
    }
    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        return "[configured-url-redacted]".to_string();
    }
    trimmed.to_string()
}

pub async fn sync_mcp_connections_status(db: &Db, settings: &AppSettings) -> Vec<Value> {
    let g_status = gmail::get_mailbox_status(db, settings).await;
    let l_status = linkedin::get_linkedin_status(settings);
    let now = Utc::now().to_rfc3339();

    let g_redacted = redact_endpoint(&settings.zapier_gmail_mcp_url);
    let l_redacted = redact_endpoint(&settings.zapier_linkedin_mcp_url);
    let t_redacted = redact_endpoint(&settings.zapier_tasks_mcp_url);
    let k_dir = settings.knowledge_dir.display().to_string();

    let conns = [
        ("gmail-mcp", "zapier+oauth2+tls_imap", &g_redacted, if settings.gmail_mcp_enabled { "CONNECTED" } else { "DISABLED" }, g_status),
        ("linkedin-mcp", "zapier+oauth2_compliant", &l_redacted, if settings.linkedin_mcp_enabled { "CONNECTED" } else { "DISABLED" }, l_status),
        ("task-mcp", "sqlite+zapier_jsonrpc", &t_redacted, "CONNECTED", json!({"zapier_configured": !settings.zapier_tasks_mcp_url.is_empty()})),
        ("okf-rag-mcp", "in_process_okf_rag_jev", &k_dir, "CONNECTED", okf::get_okf_summary(&settings.knowledge_dir)),
    ];

    let mut out = Vec::new();
    if let Ok(conn) = db.open() {
        for (id, transport, endpoint, status, meta) in &conns {
            let _ = conn.execute(
                "INSERT INTO rpa_mcp_connections (id, server_name, transport, endpoint, status, tools_json, last_checked_at, last_error)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, NULL)
                 ON CONFLICT(server_name) DO UPDATE SET
                    transport = excluded.transport,
                    endpoint = excluded.endpoint,
                    status = excluded.status,
                    last_checked_at = excluded.last_checked_at;",
                params![id, id, transport, endpoint, status, meta.to_string(), now],
            );
            out.push(json!({
                "id": id,
                "server_name": id,
                "transport": transport,
                "endpoint": endpoint,
                "status": status,
                "last_checked_at": now,
                "details": meta,
            }));
        }
    }
    out
}

pub async fn execute_mcp_tool(
    db: &Db,
    settings: &AppSettings,
    tool_name: &str,
    args: &Value,
    approved: bool,
) -> Value {
    let policy_name = match tool_name {
        "send_email" => "gmail_send",
        "publish_post" => "linkedin_publish",
        "send_connection_invite" => "linkedin_connect",
        other => other,
    };
    let policy = validate_tool_execution(db, policy_name, &settings.autonomy_mode, args);
    if !policy.allowed {
        return json!({"status": "BLOCKED", "reason": policy.reason, "risk_level": policy.risk_level});
    }

    match tool_name {
        "list_unread_emails" => {
            let q = args.get("query").and_then(|v| v.as_str()).unwrap_or("");
            let limit = args.get("limit").and_then(|v| v.as_u64()).unwrap_or(5) as usize;
            let sync = args.get("sync_live").and_then(|v| v.as_bool()).unwrap_or(true);
            gmail::list_unread_emails(db, settings, q, limit, sync).await
        }
        "read_email" => {
            let id = args.get("id").or_else(|| args.get("identifier")).and_then(|v| v.as_str()).unwrap_or("1");
            match gmail::read_email(db, settings, id).await {
                Ok(em) => json!({"status": "SUCCESS", "email": em}),
                Err(e) => json!({"status": "ERROR", "error": e}),
            }
        }
        "send_email" => {
            let to = args.get("recipient").or_else(|| args.get("to")).and_then(|v| v.as_str()).unwrap_or("");
            let subj = args.get("subject").and_then(|v| v.as_str()).unwrap_or("Hello from Meiyon");
            let body = args.get("body").and_then(|v| v.as_str()).unwrap_or("");
            gmail::send_email(db, settings, to, subj, body, approved && policy.allowed).await
        }
        "scan_placement_emails" => gmail::scan_placement_emails(db, settings).await,
        "get_linkedin_profile" => linkedin::get_linkedin_profile(db, settings).await,
        "list_recent_messages" => {
            let limit = args.get("limit").and_then(|v| v.as_u64()).unwrap_or(10) as usize;
            linkedin::list_recent_messages(db, settings, limit).await
        }
        "publish_post" => {
            let content = args.get("content").and_then(|v| v.as_str()).unwrap_or("");
            linkedin::publish_post(db, settings, content, approved).await
        }
        "send_connection_invite" => {
            let name = args.get("recipient_name").and_then(|v| v.as_str()).unwrap_or("Hiring Manager");
            let role = args.get("recipient_role").and_then(|v| v.as_str()).unwrap_or("Engineer");
            let comp = args.get("company").and_then(|v| v.as_str()).unwrap_or("Team");
            let note = args.get("note").and_then(|v| v.as_str());
            linkedin::send_connection_invite(db, settings, name, role, comp, note, approved).await
        }
        "list_tasks" => {
            json!({"status": "SUCCESS", "tasks": svc_tasks::list_tasks(db, None, 20)})
        }
        "create_task" => {
            let title = args.get("title").and_then(|v| v.as_str()).unwrap_or("New Task");
            let prio = args.get("priority").and_then(|v| v.as_str()).unwrap_or("P2_HIGH");
            let due = args.get("due_date").and_then(|v| v.as_str());
            match mcp_tasks::create_and_sync_task(db, settings, title, prio, due).await {
                Ok(v) => json!({"status": "SUCCESS", "result": v}),
                Err(e) => json!({"status": "ERROR", "error": e}),
            }
        }
        "query_okf_rag" => {
            let q = args.get("query").and_then(|v| v.as_str()).unwrap_or("");
            let verify = args.get("verify_external").and_then(|v| v.as_bool()).unwrap_or(false);
            rag_jev::joint_evidence_verify(db, settings, q, None, None, None, verify, 5).await
        }
        "search_memory" => {
            let q = args.get("query").and_then(|v| v.as_str()).unwrap_or("");
            let mems = learning::get_clean_active_memories(db, 10);
            let matched: Vec<_> = mems
                .into_iter()
                .filter(|m| q.is_empty() || m.content.to_lowercase().contains(&q.to_lowercase()) || m.key.to_lowercase().contains(&q.to_lowercase()))
                .collect();
            json!({"status": "SUCCESS", "memories": matched})
        }
        other => {
            let _ = audit::log_audit(db, "MCP_UNKNOWN_TOOL", other, Some(args), "ERROR", &settings.autonomy_mode);
            json!({"status": "ERROR", "error": format!("Unknown MCP tool '{}'", other)})
        }
    }
}

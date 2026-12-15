//! Workspace File Automation, Career/Gmail End-to-End Pipelines & RPA Tool Dispatcher.

use crate::config::AppSettings;
use crate::db::Db;
use crate::gateway::GatewayState;
use crate::mcp::{gmail, linkedin};
use crate::models::JobApplicationCreate;
use crate::rpa::{browser::BrowserManager, desktop};
use crate::security::isolate_untrusted_content;
use crate::services::{audit, autofill, career, communication};
use chrono::Utc;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

fn resolve_jailed_path(workspace: &Path, rel: &str) -> Result<PathBuf, String> {
    let _ = std::fs::create_dir_all(workspace);
    let root = workspace.canonicalize().map_err(|e| e.to_string())?;
    let clean = rel.trim().trim_start_matches(['/', '\\']);
    if clean.contains("..") {
        return Err("Security Policy Violation: Path traversal '..' outside RPA workspace is blocked.".into());
    }
    let joined = root.join(clean);
    if let Some(parent) = joined.parent() {
        let _ = std::fs::create_dir_all(parent);
        let p_canon = parent.canonicalize().map_err(|e| e.to_string())?;
        if !p_canon.starts_with(&root) {
            return Err("Security Policy Violation: Path escaped RPA workspace boundary.".into());
        }
    }
    Ok(joined)
}

pub fn run_file_organize(
    db: &Db,
    settings: &AppSettings,
    input: &Value,
    step_context: &Value,
) -> Result<Value, String> {
    let action = input.get("action").and_then(|v| v.as_str()).unwrap_or("list_and_tidy");
    let ws = &settings.rpa_workspace_dir;
    let _ = std::fs::create_dir_all(ws);

    match action {
        "write_report" => {
            let fname = input.get("name").and_then(|v| v.as_str()).unwrap_or("rpa_report.md");
            let dest = resolve_jailed_path(ws, fname)?;
            let body = input
                .get("content")
                .and_then(|v| v.as_str())
                .map(str::to_string)
                .unwrap_or_else(|| {
                    format!(
                        "# Meiyon RPA Execution Report\nGenerated: {}\n\n```json\n{}\n```\n",
                        Utc::now().to_rfc3339(),
                        serde_json::to_string_pretty(step_context).unwrap_or_default()
                    )
                });
            std::fs::write(&dest, &body).map_err(|e| e.to_string())?;
            let _ = audit::log_audit(db, "RPA_FILE_REPORT_WRITTEN", fname, None, "SUCCESS", &settings.autonomy_mode);
            Ok(json!({"status": "WRITTEN", "file": fname, "bytes": body.len()}))
        }
        "rename" => {
            let from = input.get("from").and_then(|v| v.as_str()).ok_or("Missing 'from'")?;
            let to = input.get("to").and_then(|v| v.as_str()).ok_or("Missing 'to'")?;
            let src = resolve_jailed_path(ws, from)?;
            let dst = resolve_jailed_path(ws, to)?;
            std::fs::rename(&src, &dst).map_err(|e| e.to_string())?;
            Ok(json!({"status": "RENAMED", "from": from, "to": to}))
        }
        _ => {
            let mut by_ext: HashMap<String, Vec<String>> = HashMap::new();
            if let Ok(entries) = std::fs::read_dir(ws) {
                for entry in entries.flatten() {
                    if let Ok(ft) = entry.file_type() {
                        if ft.is_file() {
                            let name = entry.file_name().to_string_lossy().into_owned();
                            let ext = Path::new(&name)
                                .extension()
                                .and_then(|s| s.to_str())
                                .unwrap_or("other")
                                .to_lowercase();
                            by_ext.entry(ext).or_default().push(name);
                        }
                    }
                }
            }
            Ok(json!({"status": "ORGANIZED", "workspace": ws.display().to_string(), "files_by_type": by_ext}))
        }
    }
}

pub fn run_pdf_summary(settings: &AppSettings, input: &Value) -> Result<Value, String> {
    let target = input.get("file").and_then(|v| v.as_str()).unwrap_or("");
    let scan_dir = if target.is_empty() { &settings.reports_dir } else { &settings.rpa_workspace_dir };
    let _ = std::fs::create_dir_all(scan_dir);

    let mut summaries = Vec::new();
    let files: Vec<PathBuf> = if !target.is_empty() {
        vec![resolve_jailed_path(&settings.rpa_workspace_dir, target)?]
    } else {
        std::fs::read_dir(scan_dir)
            .ok()
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().and_then(|s| s.to_str()).map(|s| s.eq_ignore_ascii_case("pdf")).unwrap_or(false))
            .take(5)
            .collect()
    };

    for p in files {
        if let Ok(bytes) = std::fs::read(&p) {
            // Extract readable ASCII runs safely for quick PDF metadata/text preview
            let ascii_runs: String = bytes
                .iter()
                .map(|&b| if b.is_ascii_graphic() || b == b' ' { b as char } else { ' ' })
                .collect::<String>()
                .split_whitespace()
                .filter(|w| w.len() >= 3)
                .take(40)
                .collect::<Vec<_>>()
                .join(" ");
            summaries.push(json!({
                "file": p.file_name().and_then(|s| s.to_str()).unwrap_or("doc.pdf"),
                "size_bytes": bytes.len(),
                "excerpt": isolate_untrusted_content(&ascii_runs).safe_text,
            }));
        }
    }

    Ok(json!({"status": "SUMMARIZED", "pdf_count": summaries.len(), "pdfs": summaries}))
}

pub async fn execute_rpa_tool(
    db: &Db,
    settings: &AppSettings,
    gateway: &GatewayState,
    browser: &BrowserManager,
    tool_name: &str,
    input: &Value,
    prior_outputs: &Value,
    approved: bool,
) -> Result<Value, String> {
    match tool_name {
        "search_jobs" | "linkedin_discover_jobs" => {
            let q = input
                .get("query")
                .and_then(|v| v.as_str())
                .unwrap_or("AI ML fresher intern India");
            let jobs = career::discover_jobs(db, settings, q).await;
            let li = linkedin::list_recent_messages(db, settings, 5).await;
            Ok(json!({
                "status": "SUCCESS",
                "discovered_jobs_count": jobs.len(),
                "jobs": jobs,
                "linkedin_interactions": li,
            }))
        }
        "gmail_placement_scan" | "gmail_search" => {
            Ok(gmail::scan_placement_emails(db, settings).await)
        }
        "gmail_draft_reply" => {
            let eid = input.get("email_id").and_then(|v| v.as_str()).unwrap_or("1");
            let email = gmail::read_email(db, settings, eid).await?;
            communication::request_email_reply_approval(db, &email.id, None, &settings.autonomy_mode)
        }
        "send_email" => {
            let to = input.get("recipient").and_then(|v| v.as_str()).unwrap_or("talent@example.com");
            let subj = input.get("subject").and_then(|v| v.as_str()).unwrap_or("Application Inquiry");
            let body = input.get("body").and_then(|v| v.as_str()).unwrap_or("Prepared by Meiyon RPA.");
            Ok(gmail::send_email(db, settings, to, subj, body, approved).await)
        }
        "linkedin_match_profile" => {
            Ok(linkedin::get_linkedin_profile(db, settings).await)
        }
        "publish_linkedin_post" => {
            let content = input.get("content").and_then(|v| v.as_str()).unwrap_or("");
            Ok(linkedin::publish_post(db, settings, content, approved).await)
        }
        "prepare_application_drafts" => {
            let jobs = career::list_jobs(db, None);
            let mut prepared = Vec::new();
            for j in jobs.iter().take(3) {
                if let Ok(tailored) = career::tailor_resume_for_job(db, &j.id) {
                    prepared.push(json!({
                        "job_id": j.id,
                        "company": j.company,
                        "role": j.title,
                        "verification": j.verification_status,
                        "cover_letter_preview": tailored.cover_letter.chars().take(180).collect::<String>(),
                    }));
                }
            }
            let report = run_file_organize(
                db,
                settings,
                &json!({"action": "write_report", "name": "career_placement_package.md"}),
                &json!({"prepared_applications": prepared, "prior": prior_outputs}),
            )?;
            Ok(json!({
                "status": "PREPARED",
                "drafts_count": prepared.len(),
                "drafts": prepared,
                "report": report,
            }))
        }
        "submit_application" => {
            let comp = input.get("company").and_then(|v| v.as_str()).unwrap_or("Company");
            let pos = input.get("position").and_then(|v| v.as_str()).unwrap_or("AI/ML Engineer");
            let app = career::create_application(
                db,
                &JobApplicationCreate {
                    job_id: input.get("job_id").and_then(|v| v.as_str()).map(str::to_string),
                    company: comp.into(),
                    position: pos.into(),
                    job_url: input.get("job_url").and_then(|v| v.as_str()).map(str::to_string),
                    resume_version: Some("master-v1".into()),
                    recruiter_name: None,
                    recruiter_email: None,
                    notes: Some(if approved { "Approved & Submitted".into() } else { "Staged HITL".into() }),
                },
                &settings.autonomy_mode,
            )?;
            Ok(json!(app))
        }
        "browser_navigate" => {
            let url = input.get("url").and_then(|v| v.as_str()).ok_or("Missing 'url'")?;
            let sid = input.get("session_id").and_then(|v| v.as_str());
            browser.navigate(db, settings, sid, url).await
        }
        "browser_inspect" => {
            let sid = input.get("session_id").and_then(|v| v.as_str()).unwrap_or("");
            let url = input.get("url").and_then(|v| v.as_str());
            browser.inspect_page(db, settings, sid, url).await
        }
        "browser_screenshot" => {
            let sid = input.get("session_id").and_then(|v| v.as_str()).unwrap_or("");
            browser.capture_screenshot(db, settings, sid).await
        }
        "browser_autofill_stage" => {
            let url = input.get("url").and_then(|v| v.as_str()).ok_or("Missing 'url'")?;
            let res = autofill::autofill_form(db, settings, Some(gateway), url, None, None, None, None, false).await?;
            Ok(json!(res))
        }
        "browser_submit" => {
            if !approved {
                return Err("HITL approval required for browser form submission.".into());
            }
            let sid = input.get("session_id").and_then(|v| v.as_str()).unwrap_or("");
            let sel = input.get("selector").and_then(|v| v.as_str()).unwrap_or("button[type=\"submit\"]");
            browser.click_element(db, sid, sel).await
        }
        "file_organize" => run_file_organize(db, settings, input, prior_outputs),
        "file_pdf_summary" => run_pdf_summary(settings, input),
        "file_delete" => {
            if !approved {
                return Err("HITL approval required before deleting workspace files.".into());
            }
            let rel = input.get("file").and_then(|v| v.as_str()).ok_or("Missing 'file'")?;
            let path = resolve_jailed_path(&settings.rpa_workspace_dir, rel)?;
            std::fs::remove_file(&path).map_err(|e| e.to_string())?;
            Ok(json!({"status": "DELETED", "file": rel}))
        }
        "desktop_launch_app" => {
            let app = input.get("app").and_then(|v| v.as_str()).ok_or("Missing 'app'")?;
            desktop::launch_allowlisted_app(db, settings, app, approved).await
        }
        "desktop_type" => {
            let txt = input.get("text").and_then(|v| v.as_str()).unwrap_or("");
            let enter = input.get("press_enter").and_then(|v| v.as_bool()).unwrap_or(false);
            desktop::desktop_type_text(db, settings, txt, enter, approved).await
        }
        "desktop_click" => {
            let x = input.get("x").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
            let y = input.get("y").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
            desktop::desktop_click_at(db, settings, x, y, approved).await
        }
        other => Err(format!("Unsupported RPA tool '{}'", other)),
    }
}

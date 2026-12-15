//! Chromium CDP Browser Automation Manager (Pure Rust via `chromiumoxide`).
//! Supports isolated per-session browser profiles, SSRF URL gating, semantic inspection,
//! screenshot capture, HITL-gated form submission, and graceful headless HTTP+DOM fallback.

use crate::config::AppSettings;
use crate::db::Db;
use crate::models::RpaBrowserSession;
use crate::security::{isolate_untrusted_content, validate_external_url};
use crate::services::{audit, autofill};
use chromiumoxide::browser::{Browser, BrowserConfig};
use chromiumoxide::page::ScreenshotParams;
use chromiumoxide::Page;
use chrono::Utc;
use dashmap::DashMap;
use futures_util::StreamExt;
use rusqlite::{params, OptionalExtension};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::Mutex;
use uuid::Uuid;

struct LiveBrowserSession {
    browser: Browser,
    active_page: Option<Page>,
}

#[derive(Clone, Default)]
pub struct BrowserManager {
    sessions: Arc<DashMap<String, Arc<Mutex<LiveBrowserSession>>>>,
}

impl BrowserManager {
    pub fn new() -> Self {
        Self::default()
    }

    pub async fn start_session(
        &self,
        db: &Db,
        settings: &AppSettings,
        task_id: Option<&str>,
    ) -> Result<RpaBrowserSession, String> {
        let session_id = Uuid::new_v4().to_string();
        let profile_dir = settings.data_dir.join("rpa_browser_profiles").join(&session_id);
        let _ = std::fs::create_dir_all(&profile_dir);

        let mut builder = BrowserConfig::builder()
            .user_data_dir(&profile_dir)
            .window_size(1280, 800)
            .arg("--disable-dev-shm-usage")
            .arg("--no-sandbox");
        if let Ok(chrome_bin) = std::env::var("CHROME_BIN").or_else(|_| std::env::var("CHROMIUM_PATH")) {
            let trimmed = chrome_bin.trim();
            if !trimmed.is_empty() {
                builder = builder.chrome_executable(trimmed);
            }
        }

        let status = match builder.build() {
            Ok(cfg) => match Browser::launch(cfg).await {
                Ok((browser, mut handler)) => {
                    tokio::spawn(async move {
                        while let Some(_event) = handler.next().await {}
                    });
                    let first_page = browser.new_page("about:blank").await.ok();
                    self.sessions.insert(
                        session_id.clone(),
                        Arc::new(Mutex::new(LiveBrowserSession {
                            browser,
                            active_page: first_page,
                        })),
                    );
                    "ACTIVE_CDP"
                }
                Err(_) => "HTTP_DOM_FALLBACK",
            },
            Err(_) => "HTTP_DOM_FALLBACK",
        };

        let now = Utc::now().to_rfc3339();
        let sess = RpaBrowserSession {
            id: session_id.clone(),
            task_id: task_id.map(str::to_string),
            status: status.to_string(),
            current_url: "about:blank".into(),
            page_title: "New Session".into(),
            tabs: vec![json!({"tab": 0, "url": "about:blank", "active": true})],
            last_screenshot_path: None,
            updated_at: now.clone(),
        };

        if let Ok(conn) = db.open() {
            let _ = conn.execute(
                "INSERT INTO rpa_browser_sessions (id, task_id, status, current_url, page_title, tabs_json, last_screenshot_path, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, NULL, ?7);",
                params![
                    sess.id,
                    sess.task_id,
                    sess.status,
                    sess.current_url,
                    sess.page_title,
                    serde_json::to_string(&sess.tabs).unwrap_or_else(|_| "[]".into()),
                    now
                ],
            );
        }

        let _ = audit::log_audit(
            db,
            "RPA_BROWSER_SESSION_STARTED",
            &sess.id,
            Some(&json!({"status": status, "task_id": task_id})),
            "SUCCESS",
            &settings.autonomy_mode,
        );
        Ok(sess)
    }

    pub async fn navigate(
        &self,
        db: &Db,
        settings: &AppSettings,
        session_id: Option<&str>,
        raw_url: &str,
    ) -> Result<Value, String> {
        let safe_url = validate_external_url(raw_url, settings.rpa_allow_localhost_browser)
            .map_err(|e| format!("SSRF Blocked: {}", e))?;

        let sid = match session_id.filter(|s| !s.trim().is_empty()) {
            Some(s) => s.to_string(),
            None => self.start_session(db, settings, None).await?.id,
        };

        let mut page_title = String::new();
        let mut engine = "http_dom_fallback";

        if let Some(lock) = self.sessions.get(&sid).map(|r| r.value().clone()) {
            let mut live = lock.lock().await;
            let page = if let Some(ref p) = live.active_page {
                p.clone()
            } else {
                let p = live
                    .browser
                    .new_page("about:blank")
                    .await
                    .map_err(|e| e.to_string())?;
                live.active_page = Some(p.clone());
                p
            };

            if page.goto(safe_url.as_str()).await.is_ok() {
                if let Ok(Some(landed)) = page.url().await {
                    if let Err(err) = validate_external_url(&landed, settings.rpa_allow_localhost_browser) {
                        let _ = page.goto("about:blank").await;
                        return Err(format!("SSRF Redirect Blocked ({}): {}", landed, err));
                    }
                }
                engine = "chromium_cdp";
                page_title = page
                    .evaluate("document.title")
                    .await
                    .ok()
                    .and_then(|r| r.into_value::<String>().ok())
                    .unwrap_or_default();
            }
        }

        if engine == "http_dom_fallback" {
            if let Ok(Some(html)) = autofill::safe_fetch_html(&safe_url, settings.rpa_allow_localhost_browser).await {
                let (title, _, _) = autofill::extract_form_fields_with_warnings(&html);
                page_title = title;
            }
        }

        let iso_title = isolate_untrusted_content(&page_title);
        let now = Utc::now().to_rfc3339();
        if let Ok(conn) = db.open() {
            let _ = conn.execute(
                "UPDATE rpa_browser_sessions SET current_url = ?1, page_title = ?2, updated_at = ?3 WHERE id = ?4;",
                params![safe_url, iso_title.safe_text, now, sid],
            );
        }

        Ok(json!({
            "status": "SUCCESS",
            "session_id": sid,
            "engine": engine,
            "url": safe_url,
            "page_title": iso_title.safe_text,
            "security_flags": iso_title.matched_rules,
        }))
    }

    pub async fn inspect_page(
        &self,
        db: &Db,
        settings: &AppSettings,
        session_id: &str,
        url_override: Option<&str>,
    ) -> Result<Value, String> {
        let target_url = if let Some(u) = url_override.filter(|s| !s.trim().is_empty()) {
            validate_external_url(u, settings.rpa_allow_localhost_browser).map_err(|e| e.to_string())?
        } else {
            get_session(db, session_id)?
                .map(|s| s.current_url)
                .filter(|u| u.starts_with("http"))
                .ok_or_else(|| "No navigated URL in browser session.".to_string())?
        };

        let mut html_opt: Option<String> = None;
        if let Some(lock) = self.sessions.get(session_id).map(|r| r.value().clone()) {
            let live = lock.lock().await;
            if let Some(ref p) = live.active_page {
                if let Some(u) = url_override.filter(|s| !s.trim().is_empty()) {
                    let _ = p.goto(u).await;
                }
                if let Ok(html) = p.content().await {
                    html_opt = Some(html);
                }
            }
        }
        if html_opt.is_none() {
            html_opt = autofill::safe_fetch_html(&target_url, settings.rpa_allow_localhost_browser).await?;
        }

        let html = html_opt.unwrap_or_default();
        let (title, fields, warnings) = autofill::extract_form_fields_with_warnings(&html);

        // Extract top accessible headings & links using scraper
        let doc = scraper::Html::parse_document(&html);
        let h_sel = scraper::Selector::parse("h1, h2, h3").unwrap();
        let a_sel = scraper::Selector::parse("a[href]").unwrap();
        let headings: Vec<String> = doc
            .select(&h_sel)
            .take(10)
            .map(|e| isolate_untrusted_content(&e.text().collect::<String>()).safe_text)
            .filter(|s| !s.trim().is_empty())
            .collect();
        let links: Vec<Value> = doc
            .select(&a_sel)
            .take(12)
            .filter_map(|e| {
                let href = e.value().attr("href")?;
                let txt = isolate_untrusted_content(&e.text().collect::<String>()).safe_text;
                Some(json!({"text": txt.trim(), "href": href}))
            })
            .collect();

        Ok(json!({
            "session_id": session_id,
            "url": target_url,
            "title": title,
            "headings": headings,
            "links": links,
            "form_fields_count": fields.len(),
            "form_fields": fields,
            "security_warnings": warnings,
        }))
    }

    pub async fn click_element(
        &self,
        _db: &Db,
        session_id: &str,
        selector: &str,
    ) -> Result<Value, String> {
        let lock = self
            .sessions
            .get(session_id)
            .map(|r| r.value().clone())
            .ok_or_else(|| "Live Chromium session not active (HTTP fallback mode).".to_string())?;
        let live = lock.lock().await;
        let page = live
            .active_page
            .as_ref()
            .ok_or_else(|| "No active tab in session.".to_string())?;
        let el = page
            .find_element(selector)
            .await
            .map_err(|e| format!("Element '{}' not found: {}", selector, e))?;
        el.click().await.map_err(|e| format!("Click failed: {}", e))?;
        Ok(json!({"status": "CLICKED", "selector": selector}))
    }

    pub async fn type_element(
        &self,
        _db: &Db,
        session_id: &str,
        selector: &str,
        text: &str,
    ) -> Result<Value, String> {
        let lock = self
            .sessions
            .get(session_id)
            .map(|r| r.value().clone())
            .ok_or_else(|| "Live Chromium session not active.".to_string())?;
        let live = lock.lock().await;
        let page = live
            .active_page
            .as_ref()
            .ok_or_else(|| "No active tab in session.".to_string())?;
        let el = page
            .find_element(selector)
            .await
            .map_err(|e| format!("Element '{}' not found: {}", selector, e))?;
        el.click().await.map_err(|e| format!("Focus click failed: {}", e))?;
        el.type_str(text).await.map_err(|e| format!("Type failed: {}", e))?;
        Ok(json!({"status": "TYPED", "selector": selector, "chars": text.len()}))
    }

    pub async fn capture_screenshot(
        &self,
        db: &Db,
        settings: &AppSettings,
        session_id: &str,
    ) -> Result<Value, String> {
        let _ = std::fs::create_dir_all(&settings.reports_dir);
        let fname = format!("rpa_shot_{}.png", &session_id[..session_id.len().min(8)]);
        let path: PathBuf = settings.reports_dir.join(&fname);

        if let Some(lock) = self.sessions.get(session_id).map(|r| r.value().clone()) {
            let live = lock.lock().await;
            if let Some(ref page) = live.active_page {
                let png = page
                    .screenshot(ScreenshotParams::builder().full_page(false).build())
                    .await
                    .map_err(|e| format!("Screenshot error: {}", e))?;
                std::fs::write(&path, &png).map_err(|e| e.to_string())?;
                if let Ok(conn) = db.open() {
                    let _ = conn.execute(
                        "UPDATE rpa_browser_sessions SET last_screenshot_path = ?1, updated_at = ?2 WHERE id = ?3;",
                        params![fname, Utc::now().to_rfc3339(), session_id],
                    );
                }
                return Ok(json!({
                    "status": "CAPTURED",
                    "session_id": session_id,
                    "file": fname,
                    "url": format!("/static/reports/{}", fname),
                    "bytes": png.len(),
                }));
            }
        }
        Ok(json!({
            "status": "NO_LIVE_BROWSER",
            "session_id": session_id,
            "message": "Chromium binary unavailable in current host; semantic DOM inspection remains active."
        }))
    }

    pub async fn close_session(&self, db: &Db, session_id: &str) -> bool {
        if let Some((_, lock)) = self.sessions.remove(session_id) {
            let mut live = lock.lock().await;
            let _ = live.browser.close().await;
        }
        if let Ok(conn) = db.open() {
            let _ = conn.execute(
                "UPDATE rpa_browser_sessions SET status = 'CLOSED', updated_at = ?1 WHERE id = ?2;",
                params![Utc::now().to_rfc3339(), session_id],
            );
        }
        true
    }
}

pub fn get_session(db: &Db, session_id: &str) -> Result<Option<RpaBrowserSession>, String> {
    let conn = db.open().map_err(|e| e.to_string())?;
    conn.query_row(
        "SELECT id, task_id, status, current_url, page_title, tabs_json, last_screenshot_path, updated_at
         FROM rpa_browser_sessions WHERE id = ?1;",
        params![session_id],
        |r| {
            let tabs_s: String = r.get(5)?;
            Ok(RpaBrowserSession {
                id: r.get(0)?,
                task_id: r.get(1)?,
                status: r.get(2)?,
                current_url: r.get(3)?,
                page_title: r.get(4)?,
                tabs: serde_json::from_str(&tabs_s).unwrap_or_default(),
                last_screenshot_path: r.get(6)?,
                updated_at: r.get(7)?,
            })
        },
    )
    .optional()
    .map_err(|e| e.to_string())
}

pub fn list_sessions(db: &Db) -> Vec<RpaBrowserSession> {
    let Ok(conn) = db.open() else { return Vec::new(); };
    let Ok(mut stmt) = conn.prepare(
        "SELECT id, task_id, status, current_url, page_title, tabs_json, last_screenshot_path, updated_at
         FROM rpa_browser_sessions ORDER BY updated_at DESC LIMIT 20;",
    ) else { return Vec::new(); };
    let Ok(rows) = stmt.query_map([], |r| {
        let tabs_s: String = r.get(5)?;
        Ok(RpaBrowserSession {
            id: r.get(0)?,
            task_id: r.get(1)?,
            status: r.get(2)?,
            current_url: r.get(3)?,
            page_title: r.get(4)?,
            tabs: serde_json::from_str(&tabs_s).unwrap_or_default(),
            last_screenshot_path: r.get(6)?,
            updated_at: r.get(7)?,
        })
    }) else { return Vec::new(); };
    rows.filter_map(|x| x.ok()).collect()
}

//! Isolated Desktop Automation Adapter (Pure Rust via `enigo` + Allowlisted App Launcher).
//! Never exposes arbitrary shell execution; enforces app allowlists and mandatory HITL approval gates.

use crate::config::AppSettings;
use crate::db::Db;
use crate::security::block_arbitrary_shell;
use crate::services::audit;
use enigo::{Button, Coordinate, Direction, Enigo, Key, Keyboard, Mouse, Settings};
use serde_json::{json, Value};
use std::process::Command;

pub fn get_desktop_status(settings: &AppSettings) -> Value {
    let screen = match Enigo::new(&Settings::default()) {
        Ok(enigo) => {
            let dims = enigo.main_display().ok();
            let loc = enigo.location().ok();
            json!({
                "available": true,
                "display_size": dims,
                "cursor": loc,
            })
        }
        Err(e) => json!({
            "available": false,
            "reason": format!("Headless or display-less environment: {}", e),
        }),
    };

    json!({
        "status": "ISOLATED_ALLOWLIST_ONLY",
        "allowed_apps": settings.desktop_allowed_apps,
        "display": screen,
    })
}

pub fn validate_allowed_app(settings: &AppSettings, app_name: &str) -> Result<String, String> {
    let clean = app_name.trim().to_lowercase();
    if clean.is_empty() {
        return Err("Empty application name.".into());
    }
    if ["cmd", "cmd.exe", "powershell", "pwsh", "bash", "sh", "zsh", "wscript", "cscript"]
        .iter()
        .any(|s| clean == *s || clean.ends_with(&format!("\\{}", s)) || clean.ends_with(&format!("/{}", s)))
    {
        return Err(format!("Security Policy Violation: Shell interpreter '{}' is strictly blocked.", app_name));
    }

    let ok = settings
        .desktop_allowed_apps
        .iter()
        .any(|a| clean == a.to_lowercase() || clean.ends_with(a));
    if !ok {
        return Err(format!(
            "Application '{}' is not in DESKTOP_ALLOWED_APPS allowlist.",
            app_name
        ));
    }
    Ok(clean)
}

pub async fn launch_allowlisted_app(
    db: &Db,
    settings: &AppSettings,
    app_name: &str,
    approved: bool,
) -> Result<Value, String> {
    let validated = validate_allowed_app(settings, app_name)?;
    if !approved {
        let app = audit::create_approval_request(
            db,
            &format!("Desktop Launch: {}", validated),
            &format!("HITL authorization required to launch allowlisted desktop app '{}'.", validated),
            &json!({"tool_name": "desktop_launch_app", "app": validated}),
            "HIGH",
            &settings.autonomy_mode,
        )?;
        return Ok(json!({
            "status": "PENDING_APPROVAL",
            "approval_id": app.id,
            "app": validated,
        }));
    }

    let app_clone = validated.clone();
    let spawn_res = tokio::task::spawn_blocking(move || Command::new(&app_clone).spawn())
        .await
        .map_err(|e| e.to_string())?;

    match spawn_res {
        Ok(child) => {
            let pid = child.id();
            let _ = audit::log_audit(
                db,
                "DESKTOP_APP_LAUNCHED",
                &validated,
                Some(&json!({"pid": pid})),
                "SUCCESS",
                &settings.autonomy_mode,
            );
            Ok(json!({"status": "LAUNCHED", "app": validated, "pid": pid}))
        }
        Err(e) => Err(format!("Failed launching '{}': {}", validated, e)),
    }
}

pub async fn desktop_type_text(
    db: &Db,
    settings: &AppSettings,
    text: &str,
    press_enter: bool,
    approved: bool,
) -> Result<Value, String> {
    let input = json!({"text": text});
    block_arbitrary_shell("desktop_type", &input)?;

    if !approved {
        let app = audit::create_approval_request(
            db,
            "Desktop Keyboard Input",
            &format!("HITL authorization required to type {} characters on desktop.", text.len()),
            &json!({"tool_name": "desktop_type", "chars": text.len(), "press_enter": press_enter}),
            "HIGH",
            &settings.autonomy_mode,
        )?;
        return Ok(json!({"status": "PENDING_APPROVAL", "approval_id": app.id}));
    }

    let txt = text.to_string();
    let res = tokio::task::spawn_blocking(move || -> Result<(), String> {
        let mut enigo = Enigo::new(&Settings::default()).map_err(|e| e.to_string())?;
        enigo.text(&txt).map_err(|e| e.to_string())?;
        if press_enter {
            enigo.key(Key::Return, Direction::Click).map_err(|e| e.to_string())?;
        }
        Ok(())
    })
    .await
    .map_err(|e| e.to_string())?;

    res?;
    let _ = audit::log_audit(
        db,
        "DESKTOP_TYPE_EXECUTED",
        "desktop",
        Some(&json!({"chars": text.len()})),
        "SUCCESS",
        &settings.autonomy_mode,
    );
    Ok(json!({"status": "TYPED", "chars": text.len()}))
}

pub async fn desktop_click_at(
    db: &Db,
    settings: &AppSettings,
    x: i32,
    y: i32,
    approved: bool,
) -> Result<Value, String> {
    if !approved {
        let app = audit::create_approval_request(
            db,
            &format!("Desktop Mouse Click ({}, {})", x, y),
            "HITL authorization required for desktop mouse click.",
            &json!({"tool_name": "desktop_click", "x": x, "y": y}),
            "HIGH",
            &settings.autonomy_mode,
        )?;
        return Ok(json!({"status": "PENDING_APPROVAL", "approval_id": app.id}));
    }

    let res = tokio::task::spawn_blocking(move || -> Result<(), String> {
        let mut enigo = Enigo::new(&Settings::default()).map_err(|e| e.to_string())?;
        enigo.move_mouse(x, y, Coordinate::Abs).map_err(|e| e.to_string())?;
        enigo.button(Button::Left, Direction::Click).map_err(|e| e.to_string())?;
        Ok(())
    })
    .await
    .map_err(|e| e.to_string())?;

    res?;
    let _ = audit::log_audit(
        db,
        "DESKTOP_CLICK_EXECUTED",
        "desktop",
        Some(&json!({"x": x, "y": y})),
        "SUCCESS",
        &settings.autonomy_mode,
    );
    Ok(json!({"status": "CLICKED", "x": x, "y": y}))
}

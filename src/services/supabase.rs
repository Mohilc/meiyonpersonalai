//! Supabase Cloud Storage & SQLite Cloud Snapshot Persistence Service.

use crate::config::AppSettings;
use crate::db::Db;
use chrono::Utc;
use serde_json::{json, Value};
use std::path::Path;
use std::time::Duration;

pub fn is_configured(settings: &AppSettings) -> bool {
    !settings.supabase_url.trim().is_empty() && !settings.supabase_key.trim().is_empty()
}

fn detect_content_type(filename: &str) -> &'static str {
    let low = filename.to_lowercase();
    if low.ends_with(".pdf") {
        "application/pdf"
    } else if low.ends_with(".db") || low.ends_with(".sqlite") {
        "application/x-sqlite3"
    } else if low.ends_with(".json") {
        "application/json"
    } else if low.ends_with(".png") {
        "image/png"
    } else if low.ends_with(".jpg") || low.ends_with(".jpeg") {
        "image/jpeg"
    } else if low.ends_with(".txt") || low.ends_with(".log") {
        "text/plain"
    } else {
        "application/octet-stream"
    }
}

pub async fn ensure_bucket(
    settings: &AppSettings,
    bucket_name: Option<&str>,
    is_public: bool,
) -> bool {
    if !is_configured(settings) {
        return false;
    }
    let target = bucket_name
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(&settings.supabase_storage_bucket);
    let base = settings.supabase_url.trim_end_matches('/');
    let url = format!("{}/storage/v1/bucket", base);
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap_or_default();

    if let Ok(resp) = client
        .get(&url)
        .header("apikey", &settings.supabase_key)
        .bearer_auth(&settings.supabase_key)
        .send()
        .await
    {
        if resp.status().is_success() {
            if let Ok(buckets) = resp.json::<Vec<Value>>().await {
                if buckets.iter().any(|b| {
                    b.get("name").and_then(|v| v.as_str()) == Some(target)
                        || b.get("id").and_then(|v| v.as_str()) == Some(target)
                }) {
                    return true;
                }
            }
        }
    }

    if let Ok(resp) = client
        .post(&url)
        .header("apikey", &settings.supabase_key)
        .bearer_auth(&settings.supabase_key)
        .json(&json!({"id": target, "name": target, "public": is_public}))
        .send()
        .await
    {
        return matches!(resp.status().as_u16(), 200 | 201);
    }
    false
}

pub async fn upload_file(
    settings: &AppSettings,
    local_path: &Path,
    destination_path: Option<&str>,
    bucket_name: Option<&str>,
    content_type: Option<&str>,
) -> Option<Value> {
    if !local_path.exists() {
        return None;
    }
    let file_name = local_path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("file.bin");
    let target_bucket = bucket_name
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(&settings.supabase_storage_bucket);
    let dest = destination_path
        .unwrap_or(file_name)
        .trim_start_matches('/')
        .to_string();

    let Ok(bytes) = std::fs::read(local_path) else {
        return None;
    };

    if !is_configured(settings) {
        return Some(json!({
            "bucket": target_bucket,
            "path": dest,
            "public_url": format!("/static/reports/{}", file_name),
            "size_bytes": bytes.len(),
            "simulated": true,
            "uploaded_at": Utc::now().to_rfc3339(),
        }));
    }

    let mime = content_type.unwrap_or_else(|| detect_content_type(file_name));
    let base = settings.supabase_url.trim_end_matches('/');
    let url = format!("{}/storage/v1/object/{}/{}", base, target_bucket, dest);
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .build()
        .unwrap_or_default();

    let size_bytes = bytes.len();
    if let Ok(resp) = client
        .post(&url)
        .header("apikey", &settings.supabase_key)
        .bearer_auth(&settings.supabase_key)
        .header("Content-Type", mime)
        .header("x-upsert", "true")
        .body(bytes)
        .send()
        .await
    {
        if matches!(resp.status().as_u16(), 200 | 201) {
            return Some(json!({
                "bucket": target_bucket,
                "path": dest,
                "public_url": format!("{}/storage/v1/object/public/{}/{}", base, target_bucket, dest),
                "size_bytes": size_bytes,
                "simulated": false,
                "uploaded_at": Utc::now().to_rfc3339(),
            }));
        }
    }
    None
}

pub async fn download_file(
    settings: &AppSettings,
    remote_path: &str,
    local_destination: &Path,
    bucket_name: Option<&str>,
) -> bool {
    if !is_configured(settings) {
        return false;
    }
    let target_bucket = bucket_name
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(&settings.supabase_storage_bucket);
    let clean_remote = remote_path.trim_start_matches('/');
    let base = settings.supabase_url.trim_end_matches('/');
    let url = format!("{}/storage/v1/object/{}/{}", base, target_bucket, clean_remote);
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .build()
        .unwrap_or_default();

    if let Ok(resp) = client
        .get(&url)
        .header("apikey", &settings.supabase_key)
        .bearer_auth(&settings.supabase_key)
        .send()
        .await
    {
        if resp.status().is_success() {
            if let Ok(bytes) = resp.bytes().await {
                if let Some(parent) = local_destination.parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                return std::fs::write(local_destination, bytes).is_ok();
            }
        }
    }
    false
}

pub async fn list_files(
    settings: &AppSettings,
    folder: &str,
    bucket_name: Option<&str>,
) -> Vec<Value> {
    if !is_configured(settings) {
        return Vec::new();
    }
    let target_bucket = bucket_name
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(&settings.supabase_storage_bucket);
    let base = settings.supabase_url.trim_end_matches('/');
    let url = format!("{}/storage/v1/object/list/{}", base, target_bucket);
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .build()
        .unwrap_or_default();

    if let Ok(resp) = client
        .post(&url)
        .header("apikey", &settings.supabase_key)
        .bearer_auth(&settings.supabase_key)
        .json(&json!({"prefix": folder, "limit": 100}))
        .send()
        .await
    {
        if resp.status().is_success() {
            if let Ok(items) = resp.json::<Vec<Value>>().await {
                return items;
            }
        }
    }
    Vec::new()
}

pub async fn backup_database_to_cloud(
    db: &Db,
    settings: &AppSettings,
    bucket_name: Option<&str>,
) -> Option<Value> {
    let local_backup = db.backup_to(&settings.backup_dir).ok()?;
    let ts = Utc::now().format("%Y%m%d_%H%M%S").to_string();
    let archive_path = format!("backups/manager_backup_{}.db", ts);
    let archive_res = upload_file(
        settings,
        &local_backup,
        Some(&archive_path),
        bucket_name,
        Some("application/x-sqlite3"),
    )
    .await;
    let latest_res = upload_file(
        settings,
        &local_backup,
        Some("backups/latest.db"),
        bucket_name,
        Some("application/x-sqlite3"),
    )
    .await;

    Some(json!({
        "status": "success",
        "archive_path": archive_path,
        "latest_path": "backups/latest.db",
        "archive_upload": archive_res,
        "latest_upload": latest_res,
        "timestamp": ts,
    }))
}

pub async fn restore_database_from_cloud(
    db: &Db,
    settings: &AppSettings,
    bucket_name: Option<&str>,
    remote_path: &str,
) -> bool {
    if !is_configured(settings) {
        return false;
    }
    let tmp = settings.data_dir.join("temp_cloud_restore.db");
    let ok = download_file(settings, remote_path, &tmp, bucket_name).await;
    if !ok || !tmp.exists() {
        return false;
    }
    let restored = db.restore_from(&tmp).is_ok();
    let _ = std::fs::remove_file(&tmp);
    restored
}

pub async fn get_status(settings: &AppSettings) -> Value {
    if !is_configured(settings) {
        return json!({
            "configured": false,
            "supabase_url": "Not Set",
            "storage_bucket": settings.supabase_storage_bucket,
            "connected": false,
            "buckets": [],
            "error": null,
            "message": "Supabase is not yet configured. Set SUPABASE_URL and SUPABASE_KEY in .env."
        });
    }
    let base = settings.supabase_url.trim_end_matches('/');
    let url = format!("{}/storage/v1/bucket", base);
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(6))
        .build()
        .unwrap_or_default();

    let mut connected = false;
    let mut bucket_names: Vec<String> = Vec::new();
    let mut err_msg: Option<String> = None;

    match client
        .get(&url)
        .header("apikey", &settings.supabase_key)
        .bearer_auth(&settings.supabase_key)
        .send()
        .await
    {
        Ok(resp) if resp.status().is_success() => {
            connected = true;
            if let Ok(items) = resp.json::<Vec<Value>>().await {
                for b in items {
                    if let Some(n) = b.get("name").or_else(|| b.get("id")).and_then(|v| v.as_str()) {
                        bucket_names.push(n.to_string());
                    }
                }
            }
        }
        Ok(resp) => {
            err_msg = Some(format!("HTTP {}", resp.status().as_u16()));
        }
        Err(e) => {
            err_msg = Some(e.to_string());
        }
    }

    let target_exists = bucket_names.iter().any(|b| b == &settings.supabase_storage_bucket);
    json!({
        "configured": true,
        "supabase_url": settings.supabase_url,
        "storage_bucket": settings.supabase_storage_bucket,
        "connected": connected,
        "buckets": bucket_names,
        "target_bucket_exists": target_exists,
        "error": err_msg,
    })
}

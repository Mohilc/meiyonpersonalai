//! Repaired Pure-Rust Gmail MCP Integration:
//! 1. Cooldown-based Zapier Gmail MCP (JSON-RPC 2.0 + SSE `text/event-stream` support + tool discovery).
//! 2. Official Google Gmail REST API v1 w/ OAuth 2.0 token refresh (`gmail.googleapis.com`).
//! 3. Accurate Pure-Rust TLS IMAP (`imap.gmail.com:993`) with batched `FETCH`, exact `{N}` literal parsing,
//!    RFC 2047 header decoding, multipart MIME / Quoted-Printable / Base64 extraction, and CRLF header hardening.
//! 4. Pure-Rust SMTP over TLS (`lettre` on `smtp.gmail.com:465`), strictly HITL gated.

use crate::config::AppSettings;
use crate::db::Db;
use crate::models::{EmailMessageCreate, EmailMessageResponse};
use crate::security::vault::decrypt_secret;
use crate::services::{audit, communication, rag_jev};
use base64::Engine as _;
use chrono::Utc;
use lettre::message::header::ContentType;
use lettre::transport::smtp::authentication::Credentials;
use lettre::{AsyncSmtpTransport, AsyncTransport, Message, Tokio1Executor};
use regex::Regex;
use rusqlite::params;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio_rustls::rustls;
use tokio_rustls::TlsConnector;
use uuid::Uuid;

static ZAPIER_GMAIL_COOLDOWN_UNTIL: AtomicU64 = AtomicU64::new(0);
static GMAIL_HTTP_CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
static IMAP_TLS_CONNECTOR: OnceLock<Option<TlsConnector>> = OnceLock::new();
const ZAPIER_COOLDOWN_SECS: u64 = 120;

fn gmail_http_client() -> &'static reqwest::Client {
    GMAIL_HTTP_CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .pool_max_idle_per_host(16)
            .pool_idle_timeout(Duration::from_secs(90))
            .tcp_keepalive(Duration::from_secs(30))
            .tcp_nodelay(true)
            .connect_timeout(Duration::from_secs(3))
            .build()
            .unwrap_or_default()
    })
}

fn imap_tls_connector() -> Result<TlsConnector, String> {
    IMAP_TLS_CONNECTOR
        .get_or_init(|| {
            let mut root_store = rustls::RootCertStore::empty();
            root_store.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
            let config = rustls::ClientConfig::builder_with_provider(Arc::new(
                rustls::crypto::aws_lc_rs::default_provider(),
            ))
            .with_safe_default_protocol_versions()
            .ok()?
            .with_root_certificates(root_store)
            .with_no_client_auth();
            Some(TlsConnector::from(Arc::new(config)))
        })
        .clone()
        .ok_or_else(|| "Failed to initialize IMAP TLS root store".to_string())
}

fn now_epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub fn reset_zapier_cooldown() {
    ZAPIER_GMAIL_COOLDOWN_UNTIL.store(0, Ordering::Relaxed);
}

#[derive(Debug, Clone)]
pub struct ResolvedGmailCreds {
    pub address: String,
    pub app_password: String,
    pub access_token: String,
    pub refresh_token: String,
    pub client_id: String,
    pub client_secret: String,
}

pub fn resolve_gmail_credentials(db: &Db, settings: &AppSettings) -> ResolvedGmailCreds {
    let mut creds = ResolvedGmailCreds {
        address: settings.gmail_address.trim().to_string(),
        app_password: settings.gmail_app_password.trim().to_string(),
        access_token: settings.gmail_oauth_access_token.trim().to_string(),
        refresh_token: settings.gmail_oauth_refresh_token.trim().to_string(),
        client_id: settings.gmail_oauth_client_id.trim().to_string(),
        client_secret: settings.gmail_oauth_client_secret.trim().to_string(),
    };

    if let Ok(conn) = db.open() {
        let pull_vault = |account_label: &str| -> Option<String> {
            conn.query_row(
                "SELECT encrypted_blob FROM rpa_credentials_vault WHERE provider = 'gmail' AND account_label = ?1;",
                params![account_label],
                |r| r.get::<_, String>(0),
            )
            .ok()
            .and_then(|blob| decrypt_secret(&blob, &settings.rpa_vault_key).ok())
            .filter(|v| !v.trim().is_empty())
        };
        if creds.address.is_empty() {
            if let Some(v) = pull_vault("gmail_address") { creds.address = v; }
        }
        if creds.app_password.is_empty() {
            if let Some(v) = pull_vault("gmail_app_password") { creds.app_password = v; }
        }
        if creds.access_token.is_empty() {
            if let Some(v) = pull_vault("gmail_oauth_access_token") { creds.access_token = v; }
        }
        if creds.refresh_token.is_empty() {
            if let Some(v) = pull_vault("gmail_oauth_refresh_token") { creds.refresh_token = v; }
        }
    }
    // Google displays 16-char App Passwords in 4-char space-separated groups; IMAP/SMTP require spaces removed
    creds.app_password = creds
        .app_password
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '"')
        .collect();
    creds
}

/// Parses either plain `application/json` or MCP SSE `text/event-stream` (`data: {...}`) responses.
pub fn parse_mcp_rpc_body(raw_body: &str) -> Option<Value> {
    let trimmed = raw_body.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(v) = serde_json::from_str::<Value>(trimmed) {
        return Some(v);
    }
    for line in trimmed.lines().rev() {
        let l = line.trim();
        if let Some(json_part) = l.strip_prefix("data:") {
            let candidate = json_part.trim();
            if candidate != "[DONE]" {
                if let Ok(v) = serde_json::from_str::<Value>(candidate) {
                    return Some(v);
                }
            }
        }
    }
    None
}

pub async fn zapier_gmail_call(
    settings: &AppSettings,
    tool_name: &str,
    arguments: Value,
) -> Result<Value, String> {
    let url = settings.zapier_gmail_mcp_url.trim();
    if url.is_empty() {
        return Err("Zapier Gmail MCP URL not configured".into());
    }
    if now_epoch_secs() < ZAPIER_GMAIL_COOLDOWN_UNTIL.load(Ordering::Relaxed) {
        return Err("Zapier Gmail MCP in cooldown after recent auth/rate error".into());
    }

    let payload = json!({
        "jsonrpc": "2.0",
        "id": Uuid::new_v4().to_string(),
        "method": "tools/call",
        "params": { "name": tool_name, "arguments": arguments }
    });

    let resp = gmail_http_client()
        .post(url)
        .timeout(Duration::from_secs(5))
        .header("Content-Type", "application/json")
        .header("Accept", "application/json, text/event-stream")
        .json(&payload)
        .send()
        .await
        .map_err(|e| {
            ZAPIER_GMAIL_COOLDOWN_UNTIL.store(now_epoch_secs() + ZAPIER_COOLDOWN_SECS, Ordering::Relaxed);
            format!("Zapier request error (entering cooldown): {}", e)
        })?;

    let status_u16 = resp.status().as_u16();
    if matches!(status_u16, 401 | 403 | 404 | 429) || status_u16 >= 500 {
        ZAPIER_GMAIL_COOLDOWN_UNTIL.store(now_epoch_secs() + ZAPIER_COOLDOWN_SECS, Ordering::Relaxed);
        return Err(format!("Zapier Gmail MCP returned HTTP {} (server token expired or unavailable)", status_u16));
    }
    if !resp.status().is_success() {
        return Err(format!("Zapier Gmail MCP HTTP {}", status_u16));
    }
    let body_txt = resp.text().await.map_err(|e| e.to_string())?;
    let data = parse_mcp_rpc_body(&body_txt).ok_or_else(|| "Unparseable Zapier MCP payload".to_string())?;
    if let Some(err) = data.get("error") {
        return Err(format!("Zapier MCP error: {}", err));
    }
    if let Some(res) = data.get("result") {
        if let Some(text) = res.pointer("/content/0/text").and_then(|v| v.as_str()) {
            return Ok(serde_json::from_str::<Value>(text).unwrap_or_else(|_| json!({"raw": text})));
        }
        return Ok(res.clone());
    }
    Err("Empty Zapier MCP result".into())
}

async fn refresh_oauth_access_token(creds: &ResolvedGmailCreds) -> Option<String> {
    if creds.refresh_token.is_empty() || creds.client_id.is_empty() || creds.client_secret.is_empty() {
        return (!creds.access_token.is_empty()).then(|| creds.access_token.clone());
    }
    let client = reqwest::Client::builder().timeout(Duration::from_secs(8)).build().ok()?;
    let resp = client
        .post("https://oauth2.googleapis.com/token")
        .form(&[
            ("client_id", creds.client_id.as_str()),
            ("client_secret", creds.client_secret.as_str()),
            ("refresh_token", creds.refresh_token.as_str()),
            ("grant_type", "refresh_token"),
        ])
        .send()
        .await
        .ok()?;
    if resp.status().is_success() {
        let v: Value = resp.json().await.ok()?;
        if let Some(tok) = v.get("access_token").and_then(|x| x.as_str()) {
            return Some(tok.to_string());
        }
    }
    (!creds.access_token.is_empty()).then(|| creds.access_token.clone())
}

fn clean_html_to_plain(raw: &str) -> String {
    let re_script = Regex::new(r"(?is)<script.*?</script>").unwrap();
    let re_style = Regex::new(r"(?is)<style.*?</style>").unwrap();
    let s0 = re_script.replace_all(raw, "");
    let s1 = re_style.replace_all(&s0, "");
    let re_br = Regex::new(r"(?i)<br\s*/?>|</p>|</div>|</tr>|</li>").unwrap();
    let s2 = re_br.replace_all(&s1, "\n");
    let re_tags = Regex::new(r"<[^>]+>").unwrap();
    let s3 = re_tags.replace_all(&s2, " ");
    let entities_decoded = s3
        .replace("&nbsp;", " ")
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'");
    let collapsed = Regex::new(r"[ \t]+")
        .unwrap()
        .replace_all(&entities_decoded, " ");
    Regex::new(r"\n\s*\n+")
        .unwrap()
        .replace_all(collapsed.trim(), "\n\n")
        .trim()
        .to_string()
}

pub fn decode_quoted_printable(input: &str) -> String {
    let clean = input.replace("=\r\n", "").replace("=\n", "");
    let bytes = clean.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'=' && i + 2 < bytes.len() {
            let h1 = (bytes[i + 1] as char).to_digit(16);
            let h2 = (bytes[i + 2] as char).to_digit(16);
            if let (Some(a), Some(b)) = (h1, h2) {
                out.push(((a << 4) | b) as u8);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub fn decode_rfc2047_header(raw: &str) -> String {
    let re = Regex::new(r"=\?([^?]+)\?([bBqQ])\?([^?]+)\?=").unwrap();
    let res = re.replace_all(raw, |caps: &regex::Captures| {
        let enc = caps.get(2).map(|m| m.as_str()).unwrap_or("");
        let data = caps.get(3).map(|m| m.as_str()).unwrap_or("");
        if enc.eq_ignore_ascii_case("B") {
            base64::engine::general_purpose::STANDARD
                .decode(data)
                .map(|b| String::from_utf8_lossy(&b).into_owned())
                .unwrap_or_else(|_| data.to_string())
        } else {
            decode_quoted_printable(&data.replace('_', " "))
        }
    });
    res.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Extracts clean readable plain text out of single-part or multipart MIME IMAP bodies.
pub fn extract_clean_email_body(raw_body: &str) -> String {
    let normalized = raw_body.replace("\r\n", "\n");
    let lines: Vec<&str> = normalized.lines().collect();

    // Detect multipart boundary or Content-Transfer-Encoding segments
    let mut plain_chunks: Vec<String> = Vec::new();
    let mut html_chunks: Vec<String> = Vec::new();
    let mut i = 0;
    let mut saw_part_headers = false;

    while i < lines.len() {
        let l = lines[i].trim();
        if l.starts_with("--") && l.len() > 6 {
            saw_part_headers = true;
            i += 1;
            let mut ctype = String::from("text/plain");
            let mut cte = String::new();
            while i < lines.len() && !lines[i].trim().is_empty() {
                let hl = lines[i].to_lowercase();
                if hl.starts_with("content-type:") {
                    ctype = hl;
                } else if hl.starts_with("content-transfer-encoding:") {
                    cte = hl;
                }
                i += 1;
            }
            if i < lines.len() && lines[i].trim().is_empty() {
                i += 1;
            }
            let start = i;
            while i < lines.len() && !(lines[i].trim().starts_with("--") && lines[i].trim().len() > 6) {
                i += 1;
            }
            let part_body = lines[start..i].join("\n");
            let decoded = if cte.contains("base64") {
                let compact: String = part_body.chars().filter(|c| !c.is_whitespace()).collect();
                base64::engine::general_purpose::STANDARD
                    .decode(compact.as_bytes())
                    .map(|b| String::from_utf8_lossy(&b).into_owned())
                    .unwrap_or(part_body)
            } else if cte.contains("quoted-printable") {
                decode_quoted_printable(&part_body)
            } else {
                part_body
            };

            if ctype.contains("text/plain") {
                plain_chunks.push(decoded);
            } else if ctype.contains("text/html") {
                html_chunks.push(clean_html_to_plain(&decoded));
            }
            continue;
        }
        i += 1;
    }

    if saw_part_headers {
        let best = if !plain_chunks.is_empty() {
            plain_chunks.join("\n")
        } else {
            html_chunks.join("\n")
        };
        if !best.trim().is_empty() {
            return clean_html_to_plain(&best);
        }
    }

    let decoded_single = if normalized.contains("=20") || normalized.contains("=E2=") || normalized.contains("=\n") {
        decode_quoted_printable(&normalized)
    } else {
        normalized
    };
    clean_html_to_plain(&decoded_single)
}

fn header_value(headers: &[Value], key: &str) -> String {
    headers
        .iter()
        .find(|h| {
            h.get("name")
                .and_then(|v| v.as_str())
                .map(|n| n.eq_ignore_ascii_case(key))
                .unwrap_or(false)
        })
        .and_then(|h| h.get("value").and_then(|v| v.as_str()))
        .unwrap_or("")
        .to_string()
}

fn decode_b64url(s: &str) -> String {
    let fixed = s.replace('-', "+").replace('_', "/");
    base64::engine::general_purpose::STANDARD
        .decode(fixed)
        .or_else(|_| base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(s))
        .map(|b| String::from_utf8_lossy(&b).into_owned())
        .unwrap_or_default()
}

fn extract_gmail_rest_body(payload: &Value) -> String {
    if let Some(data) = payload.pointer("/body/data").and_then(|v| v.as_str()) {
        let decoded = decode_b64url(data);
        let mime = payload.get("mimeType").and_then(|v| v.as_str()).unwrap_or("");
        if mime.contains("html") {
            return clean_html_to_plain(&decoded);
        }
        return decoded;
    }
    if let Some(parts) = payload.get("parts").and_then(|v| v.as_array()) {
        for part in parts {
            let mime = part.get("mimeType").and_then(|v| v.as_str()).unwrap_or("");
            if mime == "text/plain" {
                let txt = extract_gmail_rest_body(part);
                if !txt.trim().is_empty() {
                    return txt;
                }
            }
        }
        for part in parts {
            let txt = extract_gmail_rest_body(part);
            if !txt.trim().is_empty() {
                return txt;
            }
        }
    }
    String::new()
}

async fn fetch_via_gmail_rest(creds: &ResolvedGmailCreds, limit: usize) -> Result<Vec<EmailMessageCreate>, String> {
    let token = refresh_oauth_access_token(creds)
        .await
        .ok_or_else(|| "Gmail OAuth2 token not configured".to_string())?;
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(12))
        .build()
        .map_err(|e| e.to_string())?;
    let list_url = format!(
        "https://gmail.googleapis.com/gmail/v1/users/me/messages?maxResults={}&q=in:inbox",
        limit.clamp(1, 20)
    );
    let resp = client.get(&list_url).bearer_auth(&token).send().await.map_err(|e| e.to_string())?;
    if !resp.status().is_success() {
        return Err(format!("Gmail OAuth REST API returned HTTP {}", resp.status().as_u16()));
    }
    let val: Value = resp.json().await.map_err(|e| e.to_string())?;
    let msgs = val.get("messages").and_then(|v| v.as_array()).cloned().unwrap_or_default();

    let mut out = Vec::new();
    for m in msgs.iter().take(limit) {
        let Some(id) = m.get("id").and_then(|v| v.as_str()) else { continue; };
        let detail_url = format!("https://gmail.googleapis.com/gmail/v1/users/me/messages/{}?format=full", id);
        let Ok(d_resp) = client.get(&detail_url).bearer_auth(&token).send().await else { continue; };
        if !d_resp.status().is_success() {
            continue;
        }
        let Ok(d_val) = d_resp.json::<Value>().await else { continue; };
        let headers = d_val.pointer("/payload/headers").and_then(|v| v.as_array()).cloned().unwrap_or_default();
        let sender = decode_rfc2047_header(&header_value(&headers, "From"));
        let recipient = header_value(&headers, "To");
        let subject = decode_rfc2047_header(&header_value(&headers, "Subject"));
        let date = header_value(&headers, "Date");
        let mut body = extract_gmail_rest_body(d_val.get("payload").unwrap_or(&Value::Null));
        if body.trim().is_empty() {
            body = d_val.get("snippet").and_then(|v| v.as_str()).unwrap_or("").to_string();
        }
        out.push(EmailMessageCreate {
            sender: if sender.is_empty() { "unknown@gmail.com".into() } else { sender },
            recipient: if recipient.is_empty() { creds.address.clone() } else { recipient },
            subject: if subject.is_empty() { "(No Subject)".into() } else { subject },
            body,
            received_at: if date.is_empty() { None } else { Some(date) },
            external_id: Some(id.to_string()),
        });
    }
    Ok(out)
}

/// Reads an IMAP command response handling exact `{N}\r\n<N bytes>` binary literals cleanly!
async fn read_imap_response_exact<S: tokio::io::AsyncRead + Unpin>(
    reader: &mut BufReader<S>,
    tag: &str,
) -> Result<Vec<(String, Vec<u8>)>, String> {
    // Returns tuples of (preceding_imap_marker_or_line, exact_literal_bytes_or_empty)
    let mut blocks: Vec<(String, Vec<u8>)> = Vec::new();
    let literal_re = Regex::new(r"\{(\d+)\}\r?\n$").unwrap();
    let mut total_bytes = 0usize;

    loop {
        let mut line = String::new();
        let n = tokio::time::timeout(Duration::from_secs(8), reader.read_line(&mut line))
            .await
            .map_err(|_| format!("IMAP read timeout waiting for {}", tag))?
            .map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        total_bytes += n;
        if let Some(cap) = literal_re.captures(&line) {
            let lit_len: usize = cap.get(1).and_then(|m| m.as_str().parse().ok()).unwrap_or(0);
            let clamped = lit_len.min(262_144);
            let mut buf = vec![0u8; clamped];
            if clamped > 0 {
                reader.read_exact(&mut buf).await.map_err(|e| e.to_string())?;
            }
            if lit_len > clamped {
                let mut skip = vec![0u8; lit_len - clamped];
                let _ = reader.read_exact(&mut skip).await;
            }
            total_bytes += lit_len;
            blocks.push((line, buf));
        } else {
            let done = line.starts_with(&format!("{} OK", tag))
                || line.starts_with(&format!("{} NO", tag))
                || line.starts_with(&format!("{} BAD", tag));
            blocks.push((line, Vec::new()));
            if done {
                break;
            }
        }
        if total_bytes > 2_000_000 {
            break;
        }
    }
    Ok(blocks)
}

fn parse_rfc822_headers(raw_hdrs: &str) -> (String, String, String, String) {
    let unfolded = Regex::new(r"\r?\n[ \t]+").unwrap().replace_all(raw_hdrs, " ");
    let mut sender = "unknown@gmail.com".to_string();
    let mut subject = "(No Subject)".to_string();
    let mut date = String::new();
    let mut msg_id = String::new();

    for l in unfolded.lines() {
        if let Some((k, v)) = l.split_once(':') {
            let val = v.trim();
            match k.trim().to_ascii_lowercase().as_str() {
                "from" => sender = decode_rfc2047_header(val),
                "subject" => subject = decode_rfc2047_header(val),
                "date" => date = val.to_string(),
                "message-id" => msg_id = val.to_string(),
                _ => {}
            }
        }
    }
    (sender, subject, date, msg_id)
}

async fn fetch_via_imap_tls(creds: &ResolvedGmailCreds, limit: usize) -> Result<Vec<EmailMessageCreate>, String> {
    if creds.address.is_empty() || creds.app_password.is_empty() {
        return Err("GMAIL_ADDRESS or GMAIL_APP_PASSWORD not set".into());
    }
    let connector = imap_tls_connector()?;
    let tcp = tokio::time::timeout(Duration::from_secs(5), TcpStream::connect(("imap.gmail.com", 993)))
        .await
        .map_err(|_| "IMAP TCP connect timeout".to_string())?
        .map_err(|e| format!("IMAP TCP connect failed: {}", e))?;
    let server_name = rustls::pki_types::ServerName::try_from("imap.gmail.com").map_err(|e| e.to_string())?;
    let tls = tokio::time::timeout(Duration::from_secs(5), connector.connect(server_name, tcp))
        .await
        .map_err(|_| "IMAP TLS handshake timeout".to_string())?
        .map_err(|e| format!("IMAP TLS failed: {}", e))?;

    let (r, mut w) = tokio::io::split(tls);
    let mut reader = BufReader::new(r);
    let mut banner = String::new();
    let _ = tokio::time::timeout(Duration::from_secs(5), reader.read_line(&mut banner)).await;

    let clean_user = creds.address.replace(['"', '\r', '\n'], "");
    let clean_pass = creds.app_password.replace(['"', '\r', '\n'], "");
    w.write_all(format!("A1 LOGIN \"{}\" \"{}\"\r\n", clean_user, clean_pass).as_bytes())
        .await
        .map_err(|e| e.to_string())?;
    w.flush().await.map_err(|e| e.to_string())?;
    let login_blocks = read_imap_response_exact(&mut reader, "A1").await?;
    let login_ok = login_blocks.iter().any(|(m, _)| m.starts_with("A1 OK"));
    if !login_ok {
        let err_line = login_blocks.last().map(|(m, _)| m.trim().to_string()).unwrap_or_default();
        return Err(format!("IMAP LOGIN rejected: {}", err_line));
    }

    w.write_all(b"A2 EXAMINE INBOX\r\n").await.map_err(|e| e.to_string())?;
    w.flush().await.map_err(|e| e.to_string())?;
    let exam_blocks = read_imap_response_exact(&mut reader, "A2").await?;
    let exists_re = Regex::new(r"^\*\s+(\d+)\s+EXISTS").unwrap();
    let total_msgs: usize = exam_blocks
        .iter()
        .filter_map(|(m, _)| exists_re.captures(m.trim()))
        .filter_map(|c| c.get(1)?.as_str().parse::<usize>().ok())
        .next()
        .unwrap_or(0);

    if total_msgs == 0 {
        let _ = w.write_all(b"A9 LOGOUT\r\n").await;
        return Ok(Vec::new());
    }

    let count = limit.clamp(1, 20);
    let start_seq = total_msgs.saturating_sub(count - 1).max(1);
    let fetch_cmd = format!(
        "A3 FETCH {}:{} (UID BODY.PEEK[HEADER.FIELDS (FROM SUBJECT DATE MESSAGE-ID)] BODY.PEEK[TEXT]<0.4096>)\r\n",
        start_seq, total_msgs
    );
    w.write_all(fetch_cmd.as_bytes()).await.map_err(|e| e.to_string())?;
    w.flush().await.map_err(|e| e.to_string())?;
    let fetch_blocks = read_imap_response_exact(&mut reader, "A3").await?;

    // Assemble each "* <seq> FETCH (" record separating exact HEADER.FIELDS bytes & TEXT bytes!
    let mut records: Vec<(String, String, String)> = Vec::new();
    let fetch_start_re = Regex::new(r"^\*\s+(\d+)\s+FETCH\b").unwrap();
    let uid_re = Regex::new(r"UID\s+(\d+)").unwrap();

    let mut cur_seq = String::new();
    let mut cur_uid = String::new();
    let mut cur_hdr = String::new();
    let mut cur_txt = String::new();

    for (marker, lit) in fetch_blocks {
        if let Some(cap) = fetch_start_re.captures(marker.trim()) {
            if !cur_seq.is_empty() {
                records.push((if cur_uid.is_empty() { cur_seq.clone() } else { cur_uid.clone() }, cur_hdr.clone(), cur_txt.clone()));
                cur_hdr.clear();
                cur_txt.clear();
            }
            cur_seq = cap.get(1).map(|m| m.as_str().to_string()).unwrap_or_default();
            cur_uid = uid_re
                .captures(&marker)
                .and_then(|c| c.get(1))
                .map(|m| m.as_str().to_string())
                .unwrap_or_default();
        }
        if let Some(ucap) = uid_re.captures(&marker) {
            cur_uid = ucap.get(1).map(|m| m.as_str().to_string()).unwrap_or(cur_uid);
        }
        let lit_str = String::from_utf8_lossy(&lit).into_owned();
        let m_up = marker.to_ascii_uppercase();
        if m_up.contains("BODY[HEADER") {
            cur_hdr.push_str(&lit_str);
        } else if m_up.contains("BODY[TEXT]") {
            cur_txt.push_str(&lit_str);
        }
    }
    if !cur_seq.is_empty() {
        records.push((if cur_uid.is_empty() { cur_seq } else { cur_uid }, cur_hdr, cur_txt));
    }

    let _ = w.write_all(b"A9 LOGOUT\r\n").await;

    let mut out = Vec::new();
    for (uid, hdr_raw, body_raw) in records.into_iter().rev() {
        let (sender, subject, date, msg_id) = parse_rfc822_headers(&hdr_raw);
        let body = extract_clean_email_body(&body_raw)
            .chars()
            .take(1500)
            .collect::<String>();
        let ext_id = if msg_id.is_empty() { format!("imap_uid_{}", uid) } else { msg_id };
        out.push(EmailMessageCreate {
            sender,
            recipient: creds.address.clone(),
            subject,
            body,
            received_at: if date.is_empty() { None } else { Some(date) },
            external_id: Some(ext_id),
        });
    }
    Ok(out)
}

fn sandbox_sample_emails(owner_email: &str) -> Vec<EmailMessageCreate> {
    let now = Utc::now().to_rfc3339();
    vec![
        EmailMessageCreate {
            sender: "sarah.jenkins@deepautonomy.ai".into(),
            recipient: owner_email.to_string(),
            subject: "Interview Invitation: Robotics & Edge AI Software Intern".into(),
            body: "Hi Mohil,\n\nWe reviewed your autonomous drone systems and telemetry algorithms and would love to invite you to a 45-minute technical interview.\n\nPlease confirm availability next Tuesday at 2:00 PM IST.\n\nBest regards,\nSarah Jenkins, DeepAutonomy Labs".into(),
            received_at: Some(now.clone()),
            external_id: Some("gmail_msg_001".into()),
        },
        EmailMessageCreate {
            sender: "careers@cloudscale-robotics.com".into(),
            recipient: owner_email.to_string(),
            subject: "Application Update: Rust / AI/ML Systems Engineering Intern".into(),
            body: "Dear Mohil,\n\nThank you for applying for our AI/ML Engineering Intern role. Could you share your updated GitHub portfolio and system design notes?\n\nSincerely,\nTalent Acquisition Team, CloudScale Robotics".into(),
            received_at: Some(now.clone()),
            external_id: Some("gmail_msg_002".into()),
        },
        EmailMessageCreate {
            sender: "global-career-desk@gmail.com".into(),
            recipient: owner_email.to_string(),
            subject: "URGENT: Executive AI Offer from Google - Background Check Fee".into(),
            body: "Congratulations! To finalize your offer letter, please send a wire transfer of $250 or cashier's check for equipment purchase.".into(),
            received_at: Some(now),
            external_id: Some("gmail_msg_003".into()),
        },
    ]
}

fn normalize_zapier_emails(val: &Value, default_recip: &str) -> Vec<EmailMessageCreate> {
    let mut items = Vec::new();
    let arr = val
        .as_array()
        .cloned()
        .or_else(|| val.get("results").and_then(|v| v.as_array()).cloned())
        .or_else(|| val.get("emails").and_then(|v| v.as_array()).cloned())
        .or_else(|| val.get("messages").and_then(|v| v.as_array()).cloned())
        .unwrap_or_default();

    for m in arr {
        let sender = m.get("from").or_else(|| m.get("sender")).and_then(|v| v.as_str()).unwrap_or("unknown@gmail.com").to_string();
        let subject = m.get("subject").and_then(|v| v.as_str()).unwrap_or("(No Subject)").to_string();
        let body = m.get("body_plain").or_else(|| m.get("body")).or_else(|| m.get("snippet")).and_then(|v| v.as_str()).unwrap_or("").to_string();
        let ext = m.get("id").or_else(|| m.get("message_id")).and_then(|v| v.as_str()).map(str::to_string);
        let date = m.get("date").or_else(|| m.get("received_at")).and_then(|v| v.as_str()).map(str::to_string);
        items.push(EmailMessageCreate {
            sender,
            recipient: default_recip.to_string(),
            subject,
            body,
            received_at: date,
            external_id: ext,
        });
    }
    items
}

/// Unified repaired Gmail sync + inbox list (`Google OAuth REST` / `TLS IMAP` / `Zapier MCP` -> `Sandbox`).
/// Prioritizes direct reliable TLS IMAP / Gmail OAuth2 when configured, and records explicit `transport_errors`.
pub async fn list_unread_emails(
    db: &Db,
    settings: &AppSettings,
    query: &str,
    limit: usize,
    sync_live: bool,
) -> Value {
    let creds = resolve_gmail_credentials(db, settings);
    let mut source_used = "sqlite_cache".to_string();
    let mut incoming: Vec<EmailMessageCreate> = Vec::new();
    let mut transport_errors: Vec<String> = Vec::new();

    if sync_live && settings.gmail_mcp_enabled {
        // 1. Direct Google OAuth 2.0 Gmail REST API v1
        if !creds.access_token.is_empty() || !creds.refresh_token.is_empty() {
            match fetch_via_gmail_rest(&creds, limit).await {
                Ok(msgs) if !msgs.is_empty() => {
                    incoming = msgs;
                    source_used = "gmail_oauth2_rest".into();
                }
                Ok(_) => transport_errors.push("gmail_oauth2_rest: empty inbox".into()),
                Err(e) => transport_errors.push(e),
            }
        }
        // 2. Direct Pure-Rust IMAP over TLS (`imap.gmail.com:993`)
        if incoming.is_empty() && !creds.address.is_empty() && !creds.app_password.is_empty() {
            match fetch_via_imap_tls(&creds, limit).await {
                Ok(msgs) if !msgs.is_empty() => {
                    incoming = msgs;
                    source_used = "imap_tls_993".into();
                }
                Ok(_) => transport_errors.push("imap_tls_993: inbox empty".into()),
                Err(e) => transport_errors.push(e),
            }
        }
        // 3. Zapier Gmail MCP fallback
        if incoming.is_empty() {
            match zapier_gmail_call(
                settings,
                "gmail_find_email",
                json!({"query": if query.trim().is_empty() { "in:inbox" } else { query.trim() }, "max_results": limit}),
            )
            .await
            {
                Ok(z_res) => {
                    let norm = normalize_zapier_emails(&z_res, &creds.address);
                    if !norm.is_empty() {
                        incoming = norm;
                        source_used = "zapier_gmail_mcp".into();
                    }
                }
                Err(e) => transport_errors.push(e),
            }
        }
        // 4. Sandbox fallback strictly if DB empty and simulation enabled
        if incoming.is_empty() && settings.mcp_simulation_fallback && communication::list_email_messages(db, 1, "").is_empty() {
            incoming = sandbox_sample_emails(if creds.address.is_empty() { "mohil@mbcpe.ac.in" } else { &creds.address });
            source_used = "sandbox_simulation".into();
        }

        for msg in &incoming {
            let _ = communication::triage_incoming_email(db, Some(settings), None, msg).await;
        }
    }

    let messages = communication::list_email_messages(db, limit, query);
    let live_ok = matches!(source_used.as_str(), "imap_tls_993" | "gmail_oauth2_rest" | "zapier_gmail_mcp");
    json!({
        "status": if live_ok || !sync_live || !messages.is_empty() { "SUCCESS" } else { "ERROR" },
        "source": source_used,
        "live_synced": live_ok,
        "synced_count": incoming.len(),
        "count": messages.len(),
        "transport_errors": transport_errors,
        "messages": messages,
    })
}

pub async fn read_email(
    db: &Db,
    _settings: &AppSettings,
    identifier: &str,
) -> Result<EmailMessageResponse, String> {
    let clean = identifier.trim();
    if let Ok(idx) = clean.parse::<usize>() {
        if idx >= 1 {
            let list = communication::list_email_messages(db, 30, "");
            if let Some(em) = list.get(idx - 1) {
                return Ok(em.clone());
            }
        }
    }
    if let Some(em) = communication::get_email_message(db, clean)? {
        return Ok(em);
    }
    let all = communication::list_email_messages(db, 50, clean);
    all.into_iter()
        .next()
        .ok_or_else(|| format!("Email '{}' not found.", clean))
}

/// Strictly HITL-gated email dispatch with CRLF header injection defense.
pub async fn send_email(
    db: &Db,
    settings: &AppSettings,
    recipient: &str,
    subject: &str,
    body: &str,
    approved: bool,
) -> Value {
    let safe_recipient = recipient.replace(['\r', '\n', '\0'], "").trim().to_string();
    let safe_subject = subject.replace(['\r', '\n', '\0'], " ").trim().to_string();

    if !approved {
        let payload = json!({
            "tool_name": "gmail_send",
            "recipient": safe_recipient,
            "subject": safe_subject,
            "reply_body": body,
        });
        match audit::create_approval_request(
            db,
            &format!("Send Email to {}", safe_recipient),
            &format!("HITL approval required before transmitting email '{}'.", safe_subject),
            &payload,
            "HIGH",
            &settings.autonomy_mode,
        ) {
            Ok(app) => json!({
                "status": "PENDING_APPROVAL",
                "approval_id": app.id,
                "message": "Email staged for human approval before external transmission.",
            }),
            Err(e) => json!({"status": "ERROR", "error": e}),
        }
    } else {
        let creds = resolve_gmail_credentials(db, settings);
        let mut sent_via = None;

        if !creds.address.is_empty() && !creds.app_password.is_empty() {
            if let (Ok(from_mb), Ok(to_mb)) = (creds.address.parse(), safe_recipient.parse()) {
                if let Ok(email) = Message::builder()
                    .from(from_mb)
                    .to(to_mb)
                    .subject(&safe_subject)
                    .header(ContentType::TEXT_PLAIN)
                    .body(body.to_string())
                {
                    if let Ok(builder) = AsyncSmtpTransport::<Tokio1Executor>::relay("smtp.gmail.com") {
                        let mailer = builder
                            .credentials(Credentials::new(creds.address.clone(), creds.app_password.clone()))
                            .build();
                        if mailer.send(email).await.is_ok() {
                            sent_via = Some("smtp_tls_465");
                        }
                    }
                }
            }
        }

        if sent_via.is_none() {
            if let Some(tok) = refresh_oauth_access_token(&creds).await {
                let raw_mime = format!(
                    "From: {}\r\nTo: {}\r\nSubject: {}\r\nContent-Type: text/plain; charset=utf-8\r\n\r\n{}",
                    creds.address.replace(['\r', '\n'], ""),
                    safe_recipient,
                    safe_subject,
                    body
                );
                let encoded = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(raw_mime.as_bytes());
                if let Ok(resp) = gmail_http_client()
                    .post("https://gmail.googleapis.com/gmail/v1/users/me/messages/send")
                    .timeout(std::time::Duration::from_secs(10))
                    .bearer_auth(&tok)
                    .json(&json!({"raw": encoded}))
                    .send()
                    .await
                {
                    if resp.status().is_success() {
                        sent_via = Some("gmail_oauth2_rest");
                    }
                }
            }
        }

        if sent_via.is_none() {
            if zapier_gmail_call(
                settings,
                "gmail_send_email",
                json!({"to": [safe_recipient], "subject": safe_subject, "body": body}),
            )
            .await
            .is_ok()
            {
                sent_via = Some("zapier_gmail_mcp");
            }
        }

        let final_mode = sent_via.unwrap_or(if settings.mcp_simulation_fallback { "sandbox_simulated" } else { "failed" });
        let status = if final_mode == "failed" { "ERROR" } else { "SENT" };
        let _ = audit::log_audit(
            db,
            "GMAIL_SENT",
            &safe_recipient,
            Some(&json!({"subject": safe_subject, "transport": final_mode})),
            status,
            &settings.autonomy_mode,
        );

        json!({
            "status": status,
            "transport": final_mode,
            "recipient": safe_recipient,
            "subject": safe_subject,
        })
    }
}

pub async fn scan_placement_emails(db: &Db, settings: &AppSettings) -> Value {
    let sync = list_unread_emails(db, settings, "", 15, true).await;
    let msgs = communication::list_email_messages(db, 20, "");
    let mut opportunities = Vec::new();
    for em in msgs {
        if em.is_recruiter || matches!(em.detected_intent.as_str(), "INTERVIEW" | "OFFER" | "INFO_REQUEST") {
            let jev = rag_jev::evaluate_email_with_jev(db, settings, &em.sender, &em.subject, &em.body).await;
            let company = communication::extract_interview_company(&em.sender, &em.subject, &em.body);
            opportunities.push(json!({
                "email_id": em.id,
                "sender": em.sender,
                "subject": em.subject,
                "company": company,
                "intent": em.detected_intent,
                "phishing_risk": em.phishing_risk,
                "extracted_dates": em.extracted_dates,
                "jev_verdict": jev.get("jev_verdict"),
                "jev_score": jev.get("jev_score"),
            }));
        }
    }
    json!({
        "status": "SUCCESS",
        "source": sync.get("source"),
        "transport_errors": sync.get("transport_errors"),
        "placement_count": opportunities.len(),
        "opportunities": opportunities,
    })
}

pub async fn get_mailbox_status(db: &Db, settings: &AppSettings) -> Value {
    let creds = resolve_gmail_credentials(db, settings);
    let zapier_ok = now_epoch_secs() >= ZAPIER_GMAIL_COOLDOWN_UNTIL.load(Ordering::Relaxed)
        && !settings.zapier_gmail_mcp_url.trim().is_empty();
    json!({
        "enabled": settings.gmail_mcp_enabled,
        "account": if creds.address.is_empty() { "Not configured" } else { &creds.address },
        "has_app_password": !creds.app_password.is_empty(),
        "has_oauth_token": !creds.access_token.is_empty() || !creds.refresh_token.is_empty(),
        "zapier_ready": zapier_ok,
        "imap_ready": !creds.address.is_empty() && !creds.app_password.is_empty(),
        "simulation_fallback": settings.mcp_simulation_fallback,
        "cached_emails": communication::list_email_messages(db, 100, "").len(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_rfc2047_and_quoted_printable_multipart_cleanly() {
        assert_eq!(decode_rfc2047_header("=?UTF-8?B?SGVsbG8gTW9oaWw=?="), "Hello Mohil");
        let qp = "Hi MOHIL, I=E2=80=99d like to=\r\n connect!";
        assert_eq!(decode_quoted_printable(qp), "Hi MOHIL, I’d like to connect!");
        let raw_mime = "------=_Part_123\r\nContent-Type: text/plain; charset=UTF-8\r\nContent-Transfer-Encoding: quoted-printable\r\n\r\nMuhammed is waiting=E2=80=A6\r\n------=_Part_123--\r\n";
        let clean = extract_clean_email_body(raw_mime);
        assert!(clean.contains("Muhammed is waiting"));
        assert!(!clean.contains("------=_Part_"));
    }
}

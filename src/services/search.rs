//! Live Google Search (SerpApi), DuckDuckGo HTML Fallback (`scraper`) & Company Verification.

use crate::config::AppSettings;
use scraper::{Html, Selector};
use serde_json::{json, Value};
use std::net::ToSocketAddrs;
use url::Url;

const FREE_WEBMAIL: &[&str] = &["gmail.com", "yahoo.com", "outlook.com", "hotmail.com", "protonmail.com", "icloud.com"];

pub async fn search_google(settings: &AppSettings, query: &str, num: usize) -> Value {
    if !settings.serpapi_api_key.trim().is_empty() {
        let client = reqwest::Client::builder().timeout(std::time::Duration::from_secs(12)).build().unwrap_or_default();
        if let Ok(resp) = client
            .get("https://serpapi.com/search.json")
            .query(&[
                ("q", query),
                ("api_key", settings.serpapi_api_key.trim()),
                ("num", &num.min(10).to_string()),
                ("location", settings.serpapi_default_location.as_str()),
                ("gl", settings.serpapi_default_gl.as_str()),
                ("hl", settings.serpapi_default_hl.as_str()),
            ])
            .timeout(std::time::Duration::from_secs(10))
            .send()
            .await
        {
            if resp.status().is_success() {
                if let Ok(data) = resp.json::<Value>().await {
                    return data;
                }
            }
        }
    }
    duckduckgo_fallback(query, num).await
}

pub async fn duckduckgo_fallback(query: &str, num: usize) -> Value {
    let client = reqwest::Client::builder()
        .user_agent("Mozilla/5.0 (Windows NT 10.0; Win64; x64) Chrome/125.0.0.0 Safari/537.36")
        .timeout(std::time::Duration::from_secs(8))
        .build()
        .unwrap_or_default();

    let Ok(resp) = client
        .get("https://html.duckduckgo.com/html/")
        .query(&[("q", query)])
        .send()
        .await
    else {
        return json!({"search_engine": "offline", "organic_results": []});
    };
    let Ok(body) = resp.text().await else {
        return json!({"search_engine": "offline", "organic_results": []});
    };
    let doc = Html::parse_document(&body);
    let link_sel = Selector::parse("a.result__a").unwrap();
    let snip_sel = Selector::parse(".result__snippet").unwrap();
    let snippets: Vec<String> = doc.select(&snip_sel).map(|e| e.text().collect::<String>().trim().to_string()).collect();

    let mut organic = Vec::new();
    for (idx, el) in doc.select(&link_sel).take(num).enumerate() {
        let title = el.text().collect::<String>().trim().to_string();
        let link = el.value().attr("href").unwrap_or("").to_string();
        if !title.is_empty() && (link.starts_with("http://") || link.starts_with("https://")) {
            let domain = Url::parse(&link).ok().and_then(|u| u.host_str().map(str::to_string)).unwrap_or_default();
            organic.push(json!({
                "title": title,
                "link": link,
                "snippet": snippets.get(idx).cloned().unwrap_or_default(),
                "displayed_link": domain,
            }));
        }
    }
    json!({"search_engine": "duckduckgo_fallback", "organic_results": organic})
}

pub async fn search_and_summarize(settings: &AppSettings, query: &str, max_results: usize) -> String {
    let data = search_google(settings, query, max_results).await;
    let items = data.get("organic_results").and_then(|v| v.as_array()).cloned().unwrap_or_default();
    if items.is_empty() {
        return format!("No live web search results retrieved for '{}'.", query);
    }
    let mut lines = vec![format!("Top Web Search Results for '{}':", query)];
    for (idx, it) in items.iter().take(max_results).enumerate() {
        let t = it.get("title").and_then(|v| v.as_str()).unwrap_or("");
        let l = it.get("link").and_then(|v| v.as_str()).unwrap_or("");
        let s = it.get("snippet").and_then(|v| v.as_str()).unwrap_or("");
        lines.push(format!("{}. {} ({})\n   {}", idx + 1, t, l, s.chars().take(180).collect::<String>()));
    }
    lines.join("\n")
}

pub async fn verify_company_details(settings: &AppSettings, company: &str, website_or_email: Option<&str>) -> Value {
    let mut flags = Vec::new();
    let mut signals = Vec::new();
    let mut dns_ok = false;

    if let Some(raw) = website_or_email.filter(|s| !s.trim().is_empty()) {
        let domain = if let Some((_, d)) = raw.split_once('@') {
            d.trim().to_lowercase()
        } else {
            Url::parse(raw).ok().and_then(|u| u.host_str().map(str::to_lowercase)).unwrap_or_else(|| raw.trim().to_lowercase())
        };
        if FREE_WEBMAIL.contains(&domain.as_str()) {
            flags.push(format!("Free webmail domain used by claimed recruiter: {}", domain));
        } else if !domain.is_empty() {
            if (domain.as_str(), 443).to_socket_addrs().is_ok() {
                dns_ok = true;
                signals.push(format!("Verified live DNS for domain '{}'", domain));
            }
        }
    }

    let query = format!("{} company official website careers reviews", company);
    let search = search_google(settings, &query, 4).await;
    let res_count = search.get("organic_results").and_then(|v| v.as_array()).map(|a| a.len()).unwrap_or(0);
    if res_count > 0 {
        signals.push(format!("{} web search citations found", res_count));
    }

    let verdict = if !flags.is_empty() {
        "HIGH_RISK_SCAM"
    } else if dns_ok || res_count >= 2 {
        "VERIFIED"
    } else {
        "CAUTIOUS_UNVERIFIED"
    };

    json!({
        "company": company,
        "verdict": verdict,
        "dns_verified": dns_ok,
        "trust_signals": signals,
        "risk_flags": flags,
        "recommendation": if verdict == "VERIFIED" { "Employer domain and public presence look credible." } else { "Verify official careers portal before sharing personal info." }
    })
}

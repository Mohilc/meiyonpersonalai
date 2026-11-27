"""Google Search and Real-Time Web Intelligence Service via SerpApi.

Provides live web search, company validity & reputation verification, online job
discovery, and automatic grounding for Meiyon's AI reasoning and memory.
"""
import re
import html
import socket
import logging
from urllib.parse import urlparse, unquote
from typing import Dict, Any, List, Optional
import httpx

from app.config import settings

logger = logging.getLogger(__name__)

SERPAPI_BASE_URL = "https://serpapi.com/search.json"
FREE_WEBMAIL_DOMAINS = {"gmail.com", "yahoo.com", "outlook.com", "hotmail.com", "protonmail.com", "icloud.com"}
THIRD_PARTY_AGGREGATORS = {
    "linkedin.com", "glassdoor.com", "glassdoor.co.in", "ambitionbox.com",
    "indeed.com", "naukri.com", "wikipedia.org", "facebook.com", "instagram.com",
    "twitter.com", "x.com", "youtube.com", "crunchbase.com", "bloomberg.com",
    "zaubacorp.com", "tofler.in", "reddit.com", "quora.com", "internshala.com",
    "unstop.com", "wellfound.com", "angel.co", "foundit.in", "shine.com",
    "monster.com", "apna.co", "cutshort.io", "builtin.com", "lever.co", "greenhouse.io"
}


def is_search_available() -> bool:
    """Checks whether a valid SerpApi API key is configured."""
    return bool(settings.SERPAPI_API_KEY and settings.SERPAPI_API_KEY.strip())


def _duckduckgo_fallback_search(query: str, num: int = 4) -> Dict[str, Any]:
    """Lightweight public web search fallback via DuckDuckGo HTML if SerpApi is unavailable."""
    try:
        headers = {
            "User-Agent": "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 Chrome/125.0.0.0 Safari/537.36"
        }
        with httpx.Client(timeout=8.0, follow_redirects=True, headers=headers) as client:
            resp = client.get("https://html.duckduckgo.com/html/", params={"q": query})
            if resp.status_code != 200:
                return {"error": f"DDG HTTP {resp.status_code}", "organic_results": []}

            body = resp.text
            links = re.findall(
                r'<a[^>]*class="result__a"[^>]*href="([^"]+)"[^>]*>(.*?)</a>',
                body,
                flags=re.IGNORECASE | re.DOTALL,
            )
            snippets = re.findall(
                r'class="result__snippet"[^>]*>(.*?)</(?:a|div|span)>',
                body,
                flags=re.IGNORECASE | re.DOTALL,
            )

            organic: List[Dict[str, str]] = []
            for idx, (raw_href, raw_title) in enumerate(links[:num]):
                clean_title = re.sub(r"<[^>]+>", "", html.unescape(raw_title)).strip()
                href = html.unescape(raw_href)
                if "uddg=" in href:
                    m = re.search(r"uddg=([^&]+)", href)
                    if m:
                        href = unquote(m.group(1))
                snip = ""
                if idx < len(snippets):
                    snip = re.sub(r"<[^>]+>", "", html.unescape(snippets[idx])).strip()
                if clean_title and href.startswith(("http://", "https://")):
                    organic.append({
                        "title": clean_title,
                        "link": href,
                        "snippet": snip,
                        "displayed_link": urlparse(href).netloc,
                    })
            return {"search_engine": "duckduckgo_fallback", "organic_results": organic}
    except Exception as e:
        logger.debug("DuckDuckGo fallback search note: %s", str(e))
        return {"error": str(e), "organic_results": []}


def search_google(
    query: str,
    num: int = 5,
    location: Optional[str] = None,
    gl: Optional[str] = None,
    hl: Optional[str] = None
) -> Dict[str, Any]:
    """
    Executes a live Google Search via SerpApi with resilient HTTP & DuckDuckGo fallback.
    """
    if not is_search_available():
        ddg = _duckduckgo_fallback_search(query, num=num)
        if ddg.get("organic_results"):
            return ddg
        return {"error": "SerpApi API key not configured", "organic_results": []}

    api_key = settings.SERPAPI_API_KEY.strip()
    loc = location or getattr(settings, "SERPAPI_DEFAULT_LOCATION", "India")
    gl_code = gl or getattr(settings, "SERPAPI_DEFAULT_GL", "in")
    hl_code = hl or getattr(settings, "SERPAPI_DEFAULT_HL", "en")

    # 1. Fast direct HTTP SerpApi request (strict 6s timeout prevents blocking)
    try:
        params = {
            "engine": "google",
            "q": query,
            "num": num,
            "hl": hl_code,
            "gl": gl_code,
            "api_key": api_key
        }
        if loc:
            params["location"] = loc
        with httpx.Client(timeout=6.0) as http_client:
            resp = http_client.get(SERPAPI_BASE_URL, params=params)
            if resp.status_code == 200:
                data = resp.json()
                if not data.get("error"):
                    return data
            logger.warning("SerpApi HTTP status %d", resp.status_code)
    except Exception as e:
        logger.warning("SerpApi query failed: %s", str(e))

    # 2. Last-resort public DuckDuckGo fallback so web lookups still work
    ddg = _duckduckgo_fallback_search(query, num=num)
    if ddg.get("organic_results"):
        return ddg
    return {"error": "Live web search temporarily unavailable", "organic_results": []}


def search_and_summarize(query: str, max_results: int = 4) -> str:
    """
    Performs a Google Search and returns a concise, formatted markdown briefing.
    Includes Answer Box / Knowledge Graph when available.
    """
    data = search_google(query=query, num=max_results)
    if "error" in data and not data.get("organic_results"):
        return f"🔍 *Google Search:* Could not retrieve results for '{query}' ({data.get('error')})."

    lines: List[str] = [f"🔍 *Google Search Results for:* `{query}`\n"]

    # 1. Answer Box / Direct Answer
    answer_box = data.get("answer_box", {})
    if answer_box:
        ans = answer_box.get("answer") or answer_box.get("snippet") or answer_box.get("result")
        if ans:
            lines.append(f"💡 *Direct Answer:* {ans}\n")

    # 2. Knowledge Graph
    kg = data.get("knowledge_graph", {})
    if kg:
        kg_title = kg.get("title")
        kg_desc = kg.get("description")
        if kg_title and kg_desc:
            lines.append(f"📌 *{kg_title}:* {kg_desc}\n")

    # 3. Organic Results
    organic = data.get("organic_results", [])
    if not organic:
        lines.append("No organic results found.")
        return "\n".join(lines)

    for i, res in enumerate(organic[:max_results], 1):
        title = res.get("title", "Untitled")
        link = res.get("link", "")
        snippet = res.get("snippet", "").replace("\n", " ").strip()
        lines.append(f"*{i}. [{title}]({link})*")
        if snippet:
            lines.append(f"   _{snippet}_")

    return "\n".join(lines)


def search_jobs_online(role: str, location: str = "India", max_results: int = 5) -> List[Dict[str, Any]]:
    """
    Searches Google for real-time job and internship postings.
    Returns structured listings with title, company, link, and snippet.
    """
    query = f"{role} jobs internships {location}"
    data = search_google(query=query, num=max_results, location=location)
    organic = data.get("organic_results", [])
    jobs = []
    for res in organic[:max_results]:
        jobs.append({
            "title": res.get("title", "Role"),
            "link": res.get("link", ""),
            "snippet": res.get("snippet", ""),
            "source": res.get("displayed_link", "Google Search")
        })
    return jobs


def _extract_candidate_domain(website_or_email: str) -> str:
    """Extracts a clean domain name from an email address, URL, or bare domain."""
    raw = (website_or_email or "").strip().lower()
    if not raw:
        return ""
    if "@" in raw and not raw.startswith(("http://", "https://")):
        return raw.split("@")[-1].split("/")[0].strip()
    if not raw.startswith(("http://", "https://")):
        raw = f"https://{raw}"
    return (urlparse(raw).hostname or "").lower().removeprefix("www.")


def _probe_domain_health(domain_or_url: str) -> Dict[str, Any]:
    """Checks DNS resolution and live HTTP/HTTPS reachability under strict SSRF validation."""
    domain = _extract_candidate_domain(domain_or_url)
    if not domain or "." not in domain:
        return {"domain": domain, "dns_active": False, "https_live": False, "status_code": None}

    probe_url = f"https://{domain}"
    try:
        from app.services.autofill.security import validate_external_url
        validate_external_url(probe_url)
    except Exception as sec_err:
        return {"domain": domain, "dns_active": False, "https_live": False, "blocked_reason": str(sec_err)}

    dns_active = False
    try:
        socket.getaddrinfo(domain, 443, type=socket.SOCK_STREAM)
        dns_active = True
    except Exception:
        dns_active = False

    https_live = False
    status_code = None
    if dns_active:
        try:
            with httpx.Client(timeout=5.0, follow_redirects=False) as client:
                resp = client.head(probe_url)
                status_code = resp.status_code
                https_live = 200 <= resp.status_code < 405
        except Exception:
            https_live = False

    return {
        "domain": domain,
        "dns_active": dns_active,
        "https_live": https_live,
        "status_code": status_code,
    }


def verify_company_reputation(company_name: str) -> Dict[str, Any]:
    """
    Conducts live Google web reconnaissance on a company name to detect scam reports,
    negative reviews, and official web presence.
    """
    if not company_name or len(company_name.strip()) < 2:
        return {"risk": "UNKNOWN", "is_safe": False, "suspicious_hits": [], "details": "Company name too short to evaluate."}

    query = f'"{company_name.strip()}" company reviews scam fraud complaints'
    data = search_google(query=query, num=5)
    organic = data.get("organic_results", [])

    scam_keywords = [
        "scam", "fraud", "fake offer", "stolen identity", "lawsuit",
        "complaint", "warning", "advance fee", "registration fee", "pyramid"
    ]
    suspicious_hits = []

    for res in organic:
        snippet = (res.get("snippet") or "").lower()
        title = (res.get("title") or "").lower()
        matched = [k for k in scam_keywords if k in snippet or k in title]
        if matched:
            suspicious_hits.append({
                "source": res.get("title"),
                "link": res.get("link"),
                "flags": matched
            })

    return {
        "company": company_name.strip(),
        "is_safe": len(suspicious_hits) == 0,
        "suspicious_hits": suspicious_hits,
        "top_links": [r.get("link") for r in organic[:3] if r.get("link")],
        "organic_count": len(organic)
    }


def verify_company_details(company_name: str, website_or_email: str = "") -> Dict[str, Any]:
    """
    Full company detail & validity verifier using live Google Search + domain/DNS/HTTPS probing + scam scan.
    Determines whether a company is VALID_VERIFIED, NEEDS_REVIEW, or SUSPICIOUS_OR_INVALID.
    """
    clean_name = (company_name or "").strip()
    if len(clean_name) < 2:
        return {
            "company": clean_name,
            "verdict": "INVALID_INPUT",
            "is_valid": False,
            "confidence": 0.0,
            "summary": "Company name too short to verify.",
            "red_flags": ["Missing company name"],
            "evidence": [],
            "sources": []
        }

    # 1 & 2. Run official presence + reputation scans concurrently for fast response
    from concurrent.futures import ThreadPoolExecutor
    with ThreadPoolExecutor(max_workers=2) as pool:
        fut_prof = pool.submit(search_google, f'"{clean_name}" company official website linkedin', 5)
        fut_rep = pool.submit(verify_company_reputation, clean_name)
        profile_data = fut_prof.result()
        rep = fut_rep.result()

    kg = profile_data.get("knowledge_graph", {}) or {}
    organic = profile_data.get("organic_results", []) or []

    official_website = kg.get("website") or None
    linkedin_url = None
    evidence: List[str] = []
    red_flags: List[str] = []
    sources: List[str] = []

    if kg.get("title"):
        kg_desc = kg.get("description") or kg.get("type") or "Verified entity"
        evidence.append(f"Google Knowledge Graph: {kg.get('title')} ({kg_desc})")

    for r in organic:
        link = r.get("link", "")
        title = r.get("title", "")
        if not link:
            continue
        if len(sources) < 4:
            sources.append(f"{title} — {link}")
        host = (urlparse(link).hostname or "").lower().removeprefix("www.")
        is_aggregator = any(host == agg or host.endswith(f".{agg}") for agg in THIRD_PARTY_AGGREGATORS)
        if "linkedin.com/company/" in link.lower() and not linkedin_url:
            linkedin_url = link
        elif host and not is_aggregator and not official_website:
            official_website = f"https://{host}"

    supplied_domain = _extract_candidate_domain(website_or_email)
    if supplied_domain in FREE_WEBMAIL_DOMAINS:
        red_flags.append(f"Uses free personal webmail ({supplied_domain}) instead of a corporate domain.")

    probe_target = supplied_domain if (supplied_domain and supplied_domain not in FREE_WEBMAIL_DOMAINS) else (official_website or "")
    domain_health = _probe_domain_health(probe_target) if probe_target else {"dns_active": False, "https_live": False}

    if official_website:
        evidence.append(f"Official domain found: {official_website}")
    if linkedin_url:
        evidence.append(f"LinkedIn company page found: {linkedin_url}")
    if domain_health.get("dns_active"):
        status_note = "HTTPS live" if domain_health.get("https_live") else "DNS resolves"
        evidence.append(f"Domain check ({domain_health.get('domain')}): {status_note}")
    elif probe_target:
        red_flags.append(f"Domain '{probe_target}' did not resolve cleanly.")

    # Only raise reputation red flags if strong fraud evidence OR company lacks official site/KG
    strong_scam_hits = []
    for hit in rep.get("suspicious_hits", []):
        flags_hit = set(hit.get("flags", []))
        src_low = (hit.get("source") or "").lower()
        if ("advance fee" in flags_hit or "registration fee" in flags_hit or "fake offer" in flags_hit or "pyramid" in flags_hit) or (
            clean_name.lower() in src_low and any(w in src_low for w in ("scam", "fraud", "fake"))
        ):
            strong_scam_hits.append(hit)

    if strong_scam_hits and not (official_website and kg and supplied_domain not in FREE_WEBMAIL_DOMAINS):
        for hit in strong_scam_hits[:2]:
            red_flags.append(f"Reputation alert ({hit.get('source')}): {', '.join(hit.get('flags', []))}")
    elif rep.get("suspicious_hits") and not official_website and not kg:
        for hit in rep.get("suspicious_hits", [])[:2]:
            red_flags.append(f"Reputation alert ({hit.get('source')}): {', '.join(hit.get('flags', []))}")

    if not organic and not kg and not rep.get("organic_count"):
        red_flags.append("No verifiable company footprint found on Google.")

    # Verdict synthesis
    if red_flags and (not official_website or supplied_domain in FREE_WEBMAIL_DOMAINS or len(strong_scam_hits) >= 1):
        if len(red_flags) >= 2 or supplied_domain in FREE_WEBMAIL_DOMAINS or not official_website:
            verdict = "SUSPICIOUS_OR_INVALID"
            is_valid = False
            confidence = 0.25
        else:
            verdict = "NEEDS_REVIEW"
            is_valid = True
            confidence = 0.60
    elif official_website and (kg or linkedin_url or domain_health.get("dns_active")):
        verdict = "VALID_VERIFIED"
        is_valid = True
        confidence = 0.92 if kg or domain_health.get("https_live") else 0.80
    elif organic:
        verdict = "NEEDS_REVIEW"
        is_valid = True
        confidence = 0.55
    else:
        verdict = "SUSPICIOUS_OR_INVALID"
        is_valid = False
        confidence = 0.20

    summary = (
        kg.get("description")
        or (organic[0].get("snippet") if organic else "")
        or "Limited public footprint detected."
    )

    return {
        "company": clean_name,
        "verdict": verdict,
        "is_valid": is_valid,
        "confidence": round(confidence, 2),
        "official_website": official_website,
        "linkedin_url": linkedin_url,
        "dns_active": bool(domain_health.get("dns_active")),
        "https_live": bool(domain_health.get("https_live")),
        "summary": summary[:260],
        "evidence": evidence,
        "red_flags": red_flags,
        "sources": sources[:3],
    }


def format_company_verification_report(rep: Dict[str, Any]) -> str:
    """Formats company verification dict into crisp, readable markdown lines."""
    verdict = rep.get("verdict", "NEEDS_REVIEW")
    badge = "✅ VALID COMPANY" if verdict == "VALID_VERIFIED" else ("❌ SUSPICIOUS / UNVERIFIED" if verdict == "SUSPICIOUS_OR_INVALID" else "⚠️ NEEDS REVIEW")
    lines = [
        f"{badge}: **{rep.get('company', 'Unknown')}** (Confidence: {int(rep.get('confidence', 0) * 100)}%)"
    ]
    if rep.get("official_website"):
        lines.append(f"• Website: {rep['official_website']}")
    if rep.get("linkedin_url"):
        lines.append(f"• LinkedIn: {rep['linkedin_url']}")
    if rep.get("summary"):
        lines.append(f"• Overview: {rep['summary']}")
    for ev in rep.get("evidence", [])[:3]:
        lines.append(f"• Signal: {ev}")
    for rf in rep.get("red_flags", [])[:3]:
        lines.append(f"• Risk: {rf}")
    return "\n".join(lines)


def search_and_learn_topic(topic: str) -> str:
    """
    Searches Google for key facts about a topic and updates Meiyon's
    self-learning memory bank with the synthesized findings.
    """
    from app.services import learning_service

    summary = search_and_summarize(topic, max_results=3)
    slug = "".join(c if c.isalnum() else "_" for c in topic.lower())[:25].strip("_")
    key = f"web_{slug}"

    learning_service.add_or_update_memory(
        category="FACTUAL_KNOWLEDGE",
        key=key,
        content=f"Knowledge on '{topic}': {summary[:400]}...",
        source="AUTOMATIC_EXTRACTION",
        confidence_score=0.95
    )

    return f"🧠 *Learned & Saved to Memory:* Researched '{topic}' via Google Search and recorded findings under `{key}`."

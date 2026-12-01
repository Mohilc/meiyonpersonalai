"""LinkedIn MCP Server for Personal AI Manager.

Provides standard Model Context Protocol (MCP) tools to:
- Retrieve LinkedIn user / candidate profile details
- List inbound connection invitations and recruiter messages
- Send connection requests with personalized notes (strictly under 300 characters)
- Publish post drafts to the feed (guarded by Human-In-The-Loop approval gate)
- Check session and browser connection status

Backends (priority order):
1. Zapier MCP LinkedIn Server (live OAuth, server ID: 029df438-e88c-8c07-8d68-61978ee0976a)
   → Calls Zapier's hosted MCP over HTTP/JSON-RPC — no cookie scraping needed.
2. Playwright browser automation with LinkedIn session cookie (`li_at`)
3. Sandbox / Simulation fallback when no live credentials are configured
"""
import os
import sys
import json
import uuid
import logging
import requests
from datetime import datetime, timezone
from typing import List, Dict, Any, Optional
from dotenv import load_dotenv

# Load local environment configuration (.env)
load_dotenv()

logger = logging.getLogger(__name__)

try:
    from mcp.server.mcpserver import MCPServer
except (ImportError, ModuleNotFoundError):
    try:
        from mcp.server import MCPServer
    except (ImportError, ModuleNotFoundError):
        try:
            from mcp.server.fastmcp import FastMCP as MCPServer
        except (ImportError, ModuleNotFoundError):
            class MCPServer:
                def __init__(self, name="mcp"):
                    self.name = name
                def tool(self, *args, **kwargs):
                    def decorator(fn):
                        return fn
                    return decorator
                def run(self, *args, **kwargs):
                    pass

# Initialize MCP Server
server = MCPServer("linkedin-mcp")

# ── Configuration ────────────────────────────────────────────────────────────
LINKEDIN_LI_AT_COOKIE = os.getenv("LINKEDIN_LI_AT_COOKIE", "").strip()
LINKEDIN_HEADLESS = os.getenv("LINKEDIN_HEADLESS", "true").lower() in ("true", "1", "yes")
MCP_SIMULATION_FALLBACK = os.getenv("MCP_SIMULATION_FALLBACK", "true").lower() in ("true", "1", "yes")

# Zapier MCP LinkedIn Server
ZAPIER_LINKEDIN_MCP_URL = os.getenv(
    "ZAPIER_LINKEDIN_MCP_URL",
    "https://mcp.zapier.com/api/mcp/s/029df438-e88c-8c07-8d68-61978ee0976a/mcp"
)
ZAPIER_LINKEDIN_MCP_ID = os.getenv("ZAPIER_LINKEDIN_MCP_ID", "029df438-e88c-8c07-8d68-61978ee0976a")
_ZAPIER_LINKEDIN_UNAVAILABLE = False


class LinkedInAuthError(RuntimeError):
    """Raised when the configured LinkedIn li_at cookie is expired, invalid, or redirected to login."""
    pass


def _normalize_li_at(raw_val: str) -> str:
    """Strips quotes, whitespace, and optional 'li_at=' prefix cleanly."""
    clean = (raw_val or "").strip().strip('"').strip("'").strip()
    if clean.lower().startswith("li_at="):
        clean = clean[6:].strip()
    return clean if len(clean) >= 20 else ""


def _get_live_li_at_cookie() -> str:
    """Resolves valid live LinkedIn li_at session cookie dynamically."""
    try:
        from app.config import settings as _app_settings
        raw = LINKEDIN_LI_AT_COOKIE or _app_settings.LINKEDIN_LI_AT_COOKIE or os.getenv("LINKEDIN_LI_AT_COOKIE", "")
    except Exception:
        raw = LINKEDIN_LI_AT_COOKIE or os.getenv("LINKEDIN_LI_AT_COOKIE", "")
    return _normalize_li_at(raw)


# ── Zapier MCP HTTP Client ───────────────────────────────────────────────────
def _zapier_mcp_call(tool_name: str, arguments: dict = None, timeout: int = 10) -> Optional[Dict]:
    """
    Calls a tool on the Zapier-hosted LinkedIn MCP server via JSON-RPC 2.0 over HTTP.
    Short-circuits immediately when server responds 401/403 (e.g. invalid server ID).
    """
    global _ZAPIER_LINKEDIN_UNAVAILABLE
    if _ZAPIER_LINKEDIN_UNAVAILABLE:
        return None
    payload = {
        "jsonrpc": "2.0",
        "id": str(uuid.uuid4()),
        "method": "tools/call",
        "params": {
            "name": tool_name,
            "arguments": arguments or {}
        }
    }
    try:
        resp = requests.post(
            ZAPIER_LINKEDIN_MCP_URL,
            json=payload,
            headers={"Content-Type": "application/json", "Accept": "application/json, text/event-stream"},
            timeout=timeout
        )
        if resp.status_code in (401, 403, 404):
            _ZAPIER_LINKEDIN_UNAVAILABLE = True
            logger.debug("Zapier LinkedIn MCP unavailable (HTTP %d); using direct Playwright/session path.", resp.status_code)
            return None
        resp.raise_for_status()
        data = resp.json()
        if "result" in data:
            result = data["result"]
            if isinstance(result, dict) and "content" in result:
                content = result["content"]
                if isinstance(content, list) and content:
                    text = content[0].get("text", "")
                    try:
                        return json.loads(text)
                    except (json.JSONDecodeError, TypeError):
                        return {"raw": text}
            return result
        elif "error" in data:
            logger.warning("Zapier MCP error for %s: %s", tool_name, data["error"])
    except requests.exceptions.Timeout:
        logger.warning("Zapier MCP timeout calling %s", tool_name)
    except requests.exceptions.RequestException as e:
        logger.debug("Zapier MCP request note for %s: %s", tool_name, str(e))
    return None


def _is_zapier_available() -> bool:
    """Quick health probe to Zapier MCP endpoint."""
    global _ZAPIER_LINKEDIN_UNAVAILABLE
    if _ZAPIER_LINKEDIN_UNAVAILABLE:
        return False
    try:
        payload = {"jsonrpc": "2.0", "id": "ping", "method": "tools/list", "params": {}}
        resp = requests.post(
            ZAPIER_LINKEDIN_MCP_URL,
            json=payload,
            headers={"Content-Type": "application/json", "Accept": "application/json, text/event-stream"},
            timeout=5
        )
        if resp.status_code in (401, 403, 404):
            _ZAPIER_LINKEDIN_UNAVAILABLE = True
            return False
        return resp.status_code == 200
    except Exception:
        return False


# Sample sandbox data for immediate testing and demonstration
SANDBOX_PROFILE = {
    "full_name": "Mohil",
    "headline": "AI & Computer Science Undergraduate ('27) | Python, Machine Learning & Autonomous Drone Systems",
    "location": "Kerala, India",
    "education": "Mar Baselios Christian College of Engineering & Technology, Kuttikkanam",
    "degree": "B.Tech in Computer Science with Artificial Intelligence",
    "skills": ["Python", "Machine Learning", "Autonomous Drones", "FastAPI", "Computer Vision", "SQLite WAL"],
    "summary": "Building autonomous drone systems telemetry and modular agentic AI architectures with strict safety guardrails."
}

SANDBOX_MESSAGES = [
    {
        "id": "li_msg_101",
        "sender_name": "Vikram Menon",
        "sender_title": "Director of Engineering at AeroVision Labs",
        "company": "AeroVision Labs",
        "content": "Hi Mohil, I came across your recent work on drone telemetry and computer vision. Are you open to discussing a summer ML research internship?",
        "profile_url": "https://www.linkedin.com/in/vikram-menon-aerovision",
        "received_at": datetime.now(timezone.utc).isoformat(),
        "is_recruiter": True
    },
    {
        "id": "li_msg_102",
        "sender_name": "Ananya Sharma",
        "sender_title": "University Recruiter at TechCorp AI",
        "company": "TechCorp AI",
        "content": "Hello Mohil! We are reviewing applicants for our 2026/2027 Engineering Cohort. Could you share your tailored resume?",
        "profile_url": "https://www.linkedin.com/in/ananya-sharma-recruiter",
        "received_at": datetime.now(timezone.utc).isoformat(),
        "is_recruiter": True
    }
]

SANDBOX_CONNECTIONS = [
    {
        "id": "li_conn_201",
        "sender_name": "Dr. Rajesh Kumar",
        "sender_title": "Associate Professor & Drone Systems Researcher",
        "company": "Autonomous Systems Institute",
        "invitation_note": "Enjoyed reading your updates on autonomous flight telemetry. Let's connect!",
        "profile_url": "https://www.linkedin.com/in/dr-rajesh-kumar-uas",
        "mutual_connections": 14,
        "received_at": datetime.now(timezone.utc).isoformat()
    },
    {
        "id": "li_conn_202",
        "sender_name": "Sneha Nair",
        "sender_title": "Software Engineer (Edge AI & PyTorch)",
        "company": "RoboScale Tech",
        "invitation_note": "Always great connecting with fellow Kerala engineering students passionate about AI.",
        "profile_url": "https://www.linkedin.com/in/sneha-nair-ai",
        "mutual_connections": 8,
        "received_at": datetime.now(timezone.utc).isoformat()
    }
]

def _launch_playwright_browser(playwright_obj):
    """Launches Playwright Chromium with automatic fallback to local Chrome or Edge browser."""
    launch_errors = []
    for kwargs in (
        {"headless": LINKEDIN_HEADLESS},
        {"headless": LINKEDIN_HEADLESS, "channel": "chrome"},
        {"headless": LINKEDIN_HEADLESS, "channel": "msedge"},
    ):
        try:
            return playwright_obj.chromium.launch(**kwargs)
        except Exception as e:
            launch_errors.append(str(e))
    raise RuntimeError(f"Playwright browser launch failed: {' | '.join(launch_errors)}")


def _goto_linkedin_authenticated(page, target_url: str) -> None:
    """Navigates to a LinkedIn URL and verifies the li_at session is genuinely logged in."""
    try:
        page.goto(target_url, timeout=22000, wait_until="domcontentloaded")
        page.wait_for_timeout(1500)
    except Exception as e:
        if "ERR_TOO_MANY_REDIRECTS" in str(e):
            raise LinkedInAuthError(
                "LinkedIn session cookie ('li_at') expired or was rejected (redirect loop). Update LINKEDIN_LI_AT_COOKIE in Settings or .env."
            ) from e
        raise
    cur_url = (page.url or "").lower()
    if any(seg in cur_url for seg in ("/login", "/uas/login", "/checkpoint", "authwall")):
        raise LinkedInAuthError(
            "LinkedIn redirected to login/checkpoint — your li_at session cookie expired or needs refresh."
        )


def _run_playwright_action(action_fn):
    """Executes a Playwright browser automation task with authenticated .linkedin.com cookie."""
    try:
        from playwright.sync_api import sync_playwright
    except ImportError:
        raise RuntimeError("Playwright is not installed or available.")

    li_at = _get_live_li_at_cookie()
    with sync_playwright() as p:
        browser = _launch_playwright_browser(p)
        context = browser.new_context(
            user_agent="Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/125.0.0.0 Safari/537.36"
        )
        if li_at:
            context.add_cookies([{
                "name": "li_at",
                "value": li_at,
                "domain": ".linkedin.com",
                "path": "/",
                "secure": True,
                "httpOnly": True
            }])
        try:
            return action_fn(context)
        finally:
            browser.close()

@server.tool()
def get_linkedin_profile(profile_url: Optional[str] = None) -> str:
    """
    Retrieves candidate or target user LinkedIn profile summary, headline, education, and skills.
    Priority: Zapier MCP → Playwright live → Sandbox simulation (when unconfigured).
    """
    # 1. Try Zapier MCP first
    zapier_result = _zapier_mcp_call("get_linkedin_profile", {"profile_url": profile_url or ""})
    if zapier_result:
        return json.dumps({"status": "SUCCESS", "mode": "ZAPIER_MCP", "profile": zapier_result})

    # 2. Try Playwright browser with li_at cookie
    if _get_live_li_at_cookie():
        try:
            def _scrape(ctx):
                page = ctx.new_page()
                target = profile_url or "https://www.linkedin.com/in/me/"
                _goto_linkedin_authenticated(page, target)
                title = page.title()
                headline = ""
                for sel in ("div.text-body-medium.break-words", "h1"):
                    loc = page.locator(sel).first
                    if loc.count() > 0:
                        headline = loc.inner_text(timeout=2000).strip()
                        if headline:
                            break
                return {
                    "page_title": title,
                    "headline": headline,
                    "url": page.url,
                    "status": "LIVE_EXTRACTED",
                }
            data = _run_playwright_action(_scrape)
            return json.dumps({"status": "SUCCESS", "mode": "LIVE_BROWSER", "profile": data})
        except LinkedInAuthError as auth_err:
            return json.dumps({
                "status": "AUTH_REQUIRED",
                "mode": "LIVE_BROWSER_AUTH_ERROR",
                "error": str(auth_err),
            })
        except Exception as e:
            return json.dumps({
                "status": "ERROR",
                "mode": "LIVE_BROWSER",
                "error": f"LinkedIn profile fetch error: {str(e)}",
            })

    # 3. Sandbox fallback (when no live session cookie is configured)
    return json.dumps({"status": "SUCCESS", "mode": "SIMULATION_SANDBOX", "profile": SANDBOX_PROFILE})

@server.tool()
def list_recent_messages(limit: int = 10) -> str:
    """
    Lists recent LinkedIn direct messages and conversations.
    Priority: Zapier MCP → Live Playwright messaging inbox (li_at) → Sandbox simulation (if unconfigured).
    """
    # 1. Try Zapier MCP
    zapier_result = _zapier_mcp_call("list_recent_messages", {"limit": limit})
    if zapier_result:
        messages = zapier_result.get("messages", zapier_result) if isinstance(zapier_result, dict) else zapier_result
        if isinstance(messages, list):
            return json.dumps({"status": "SUCCESS", "mode": "ZAPIER_MCP", "count": len(messages), "messages": messages})
        return json.dumps({"status": "SUCCESS", "mode": "ZAPIER_MCP", "data": zapier_result})

    # 2. Try Live Playwright Browser with li_at cookie
    if _get_live_li_at_cookie():
        try:
            def _scrape_messages(ctx):
                page = ctx.new_page()
                _goto_linkedin_authenticated(page, "https://www.linkedin.com/messaging/")
                page.wait_for_timeout(1800)
                rows = page.evaluate(
                    """(maxN) => {
                        const cards = Array.from(document.querySelectorAll('li.msg-conversation-listitem, div.msg-conversation-card'));
                        const out = [];
                        for (const card of cards.slice(0, maxN)) {
                            const nameEl = card.querySelector('h3, .msg-conversation-listitem__participant-names');
                            const snipEl = card.querySelector('.msg-conversation-card__message-snippet, p');
                            const timeEl = card.querySelector('time');
                            const sender = nameEl ? nameEl.innerText.trim() : '';
                            const content = snipEl ? snipEl.innerText.trim() : '';
                            if (sender || content) {
                                out.push({
                                    id: 'li_live_msg_' + out.length + '_' + (sender || '').slice(0, 16).replace(/\\W+/g, '_'),
                                    sender_name: sender || 'LinkedIn Contact',
                                    sender_title: 'LinkedIn Messaging',
                                    company: '',
                                    content: content || '(No preview)',
                                    profile_url: 'https://www.linkedin.com/messaging/',
                                    received_at: timeEl ? timeEl.innerText.trim() : new Date().toISOString(),
                                    is_recruiter: /hiring|recruit|intern|job|role|interview/i.test(content)
                                });
                            }
                        }
                        return out;
                    }""",
                    limit,
                )
                return rows or []

            live_msgs = _run_playwright_action(_scrape_messages)
            return json.dumps({
                "status": "SUCCESS",
                "mode": "LIVE_BROWSER",
                "count": len(live_msgs),
                "messages": live_msgs,
            })
        except LinkedInAuthError as auth_err:
            return json.dumps({
                "status": "AUTH_REQUIRED",
                "mode": "LIVE_BROWSER_AUTH_ERROR",
                "error": str(auth_err),
                "messages": [],
            })
        except Exception as e:
            return json.dumps({
                "status": "ERROR",
                "mode": "LIVE_BROWSER",
                "error": f"Failed reading LinkedIn messages: {str(e)}",
                "messages": [],
            })

    # 3. Sandbox fallback (only when unconfigured)
    return json.dumps({
        "status": "SUCCESS",
        "mode": "SIMULATION_SANDBOX",
        "count": len(SANDBOX_MESSAGES[:limit]),
        "messages": SANDBOX_MESSAGES[:limit]
    })

@server.tool()
def list_connection_requests(limit: int = 10) -> str:
    """
    Lists pending inbound connection requests, mutual connections, and invitation notes.
    Priority: Zapier MCP → Live Playwright invitation manager (li_at) → Sandbox simulation (if unconfigured).
    """
    # 1. Try Zapier MCP
    zapier_result = _zapier_mcp_call("list_connection_requests", {"limit": limit})
    if zapier_result:
        connections = zapier_result.get("connections", zapier_result) if isinstance(zapier_result, dict) else zapier_result
        if isinstance(connections, list):
            return json.dumps({"status": "SUCCESS", "mode": "ZAPIER_MCP", "count": len(connections), "connections": connections})
        return json.dumps({"status": "SUCCESS", "mode": "ZAPIER_MCP", "data": zapier_result})

    # 2. Try Live Playwright Browser with li_at cookie
    if _get_live_li_at_cookie():
        try:
            def _scrape_invites(ctx):
                page = ctx.new_page()
                _goto_linkedin_authenticated(page, "https://www.linkedin.com/mynetwork/invitation-manager/received/")
                page.wait_for_timeout(1800)
                rows = page.evaluate(
                    """(maxN) => {
                        const cards = Array.from(document.querySelectorAll('li.invitation-card, section.mn-invitation-list li'));
                        const out = [];
                        for (const card of cards.slice(0, maxN)) {
                            const nameEl = card.querySelector('.invitation-card__title, strong, a span[aria-hidden="true"]');
                            const roleEl = card.querySelector('.invitation-card__subtitle');
                            const noteEl = card.querySelector('.invitation-card__custom-message, blockquote');
                            const linkEl = card.querySelector('a[href*="/in/"]');
                            const sender = nameEl ? nameEl.innerText.trim() : '';
                            if (sender) {
                                out.push({
                                    id: 'li_live_conn_' + out.length + '_' + sender.slice(0, 16).replace(/\\W+/g, '_'),
                                    sender_name: sender,
                                    sender_title: roleEl ? roleEl.innerText.trim() : 'LinkedIn Member',
                                    company: '',
                                    invitation_note: noteEl ? noteEl.innerText.trim() : '',
                                    profile_url: linkEl ? linkEl.href.split('?')[0] : 'https://www.linkedin.com/mynetwork/invitation-manager/received/',
                                    mutual_connections: 0,
                                    received_at: new Date().toISOString()
                                });
                            }
                        }
                        return out;
                    }""",
                    limit,
                )
                return rows or []

            live_conns = _run_playwright_action(_scrape_invites)
            return json.dumps({
                "status": "SUCCESS",
                "mode": "LIVE_BROWSER",
                "count": len(live_conns),
                "connections": live_conns,
            })
        except LinkedInAuthError as auth_err:
            return json.dumps({
                "status": "AUTH_REQUIRED",
                "mode": "LIVE_BROWSER_AUTH_ERROR",
                "error": str(auth_err),
                "connections": [],
            })
        except Exception as e:
            return json.dumps({
                "status": "ERROR",
                "mode": "LIVE_BROWSER",
                "error": f"Failed reading LinkedIn connection requests: {str(e)}",
                "connections": [],
            })

    # 3. Sandbox fallback (only when unconfigured)
    return json.dumps({
        "status": "SUCCESS",
        "mode": "SIMULATION_SANDBOX",
        "count": len(SANDBOX_CONNECTIONS[:limit]),
        "connections": SANDBOX_CONNECTIONS[:limit]
    })

@server.tool()
def send_connection_invite(profile_url: str, custom_note: str, approved: bool = False) -> str:
    """
    Sends a connection invite with personalized note.
    Validates note strictly against LinkedIn 300 character limit.
    Priority: Zapier MCP → Live Playwright browser (li_at) → Sandbox simulation (only if unconfigured).
    """
    if len(custom_note) > 300:
        return json.dumps({
            "status": "VALIDATION_ERROR",
            "error": f"Note length ({len(custom_note)} characters) exceeds LinkedIn 300 character limit."
        })

    if not approved:
        return json.dumps({
            "status": "HALTED_FOR_APPROVAL",
            "error": "Safety guardrail active: Sending external LinkedIn connection invitations requires explicit approval."
        })

    # 1. Try Zapier MCP (if valid)
    zapier_result = _zapier_mcp_call("send_connection_invite", {
        "profile_url": profile_url, "custom_note": custom_note
    })
    if zapier_result:
        return json.dumps({"status": "INVITATION_SENT", "mode": "ZAPIER_MCP",
                           "recipient_url": profile_url, "character_count": len(custom_note),
                           "note_preview": custom_note, "zapier_result": zapier_result,
                           "sent_at": datetime.now(timezone.utc).isoformat()})

    # 2. Try Live Playwright Browser with li_at cookie
    li_at = _get_live_li_at_cookie()
    if li_at:
        try:
            def _live_invite(ctx):
                page = ctx.new_page()
                _goto_linkedin_authenticated(page, profile_url)
                clicked_connect = False
                for sel in (
                    "button:has-text('Connect'):visible",
                    "button[aria-label*='Invite' i]:visible"
                ):
                    loc = page.locator(sel).first
                    if loc.count() > 0 and loc.is_visible(timeout=2500):
                        loc.click()
                        clicked_connect = True
                        break
                if clicked_connect:
                    add_note = page.locator("button:has-text('Add a note')").first
                    if custom_note and add_note.count() > 0 and add_note.is_visible(timeout=2000):
                        add_note.click()
                        page.locator("textarea[name='message'], textarea#custom-message").first.fill(custom_note)
                    send_btn = page.locator("button[aria-label*='Send' i], button:has-text('Send')").first
                    if send_btn.count() > 0 and send_btn.is_visible(timeout=2000):
                        send_btn.click()
                        page.wait_for_timeout(1500)
                        return {"recipient_url": profile_url, "sent": True}
                return {"recipient_url": profile_url, "sent": False}

            live_res = _run_playwright_action(_live_invite)
            if live_res.get("sent"):
                return json.dumps({
                    "status": "INVITATION_SENT",
                    "mode": "LIVE_BROWSER",
                    "recipient_url": profile_url,
                    "character_count": len(custom_note),
                    "note_preview": custom_note,
                    "sent_at": datetime.now(timezone.utc).isoformat()
                })
            return json.dumps({
                "status": "ERROR",
                "mode": "LIVE_BROWSER",
                "error": "Could not locate active Connect button on profile page."
            })
        except LinkedInAuthError as auth_err:
            return json.dumps({
                "status": "AUTH_REQUIRED",
                "mode": "LIVE_BROWSER_AUTH_ERROR",
                "error": str(auth_err)
            })
        except Exception as e:
            return json.dumps({"status": "ERROR", "mode": "LIVE_BROWSER", "error": str(e)})

    # 3. Sandbox simulation (when no live credentials configured)
    return json.dumps({
        "status": "INVITATION_SENT",
        "mode": "SIMULATION_SANDBOX",
        "recipient_url": profile_url,
        "character_count": len(custom_note),
        "note_preview": custom_note,
        "sent_at": datetime.now(timezone.utc).isoformat()
    })

@server.tool()
def publish_post(text: str, visibility: str = "PUBLIC", approved: bool = False) -> str:
    """
    Publishes an update/post to LinkedIn feed.
    Priority: Zapier MCP → Live Playwright browser (li_at) → Sandbox simulation (only if unconfigured).
    """
    if not approved:
        return json.dumps({
            "status": "HALTED_FOR_APPROVAL",
            "error": "Safety guardrail active: Publishing LinkedIn posts externally requires explicit Human-In-The-Loop approval."
        })

    clean_text = (text or "").strip()
    if not clean_text:
        return json.dumps({"status": "VALIDATION_ERROR", "error": "Post content cannot be empty."})

    # 1. Try Zapier MCP (if valid)
    zapier_result = _zapier_mcp_call("publish_post", {"text": clean_text, "visibility": visibility})
    if zapier_result:
        return json.dumps({"status": "POSTED", "mode": "ZAPIER_MCP", "visibility": visibility,
                           "text_preview": clean_text[:120], "zapier_result": zapier_result,
                           "published_at": datetime.now(timezone.utc).isoformat()})

    # 2. Try Live Playwright Browser with li_at cookie
    li_at = _get_live_li_at_cookie()
    if li_at:
        try:
            def _live_publish(ctx):
                page = ctx.new_page()
                _goto_linkedin_authenticated(page, "https://www.linkedin.com/feed/")
                opened = False
                for trigger_sel in (
                    "button:has-text('Start a post')",
                    ".share-box-feed-entry__trigger",
                    "[aria-label*='Start a post' i]",
                    "button.artdeco-button:has-text('Start a post')"
                ):
                    loc = page.locator(trigger_sel).first
                    if loc.count() > 0 and loc.is_visible(timeout=3500):
                        loc.click()
                        opened = True
                        break
                if not opened:
                    raise RuntimeError("LinkedIn feed composer button not found on feed page.")

                editor = None
                for ed_sel in (
                    "div.ql-editor[role='textbox']",
                    "div[role='textbox'][contenteditable='true']",
                    "[aria-label*='Text editor for creating content' i]"
                ):
                    loc = page.locator(ed_sel).first
                    if loc.count() > 0 and loc.is_visible(timeout=3500):
                        editor = loc
                        break
                if editor is None:
                    raise RuntimeError("LinkedIn post composer editor did not open.")

                editor.click()
                editor.fill(clean_text)
                page.wait_for_timeout(600)

                submitted = False
                for post_sel in (
                    "button.share-actions__primary-action",
                    "div.share-box_actions button.artdeco-button--primary",
                    "button:has-text('Post'):visible"
                ):
                    btn = page.locator(post_sel).first
                    if btn.count() > 0 and btn.is_visible(timeout=3000):
                        btn.click()
                        submitted = True
                        page.wait_for_timeout(2500)
                        break
                return {"submitted": submitted}

            live_res = _run_playwright_action(_live_publish)
            if live_res.get("submitted"):
                return json.dumps({
                    "status": "POSTED",
                    "mode": "LIVE_BROWSER",
                    "visibility": visibility,
                    "text_preview": clean_text[:120],
                    "published_at": datetime.now(timezone.utc).isoformat()
                })
            return json.dumps({
                "status": "ERROR",
                "mode": "LIVE_BROWSER",
                "error": "Could not click LinkedIn Post submit button."
            })
        except LinkedInAuthError as auth_err:
            return json.dumps({
                "status": "AUTH_REQUIRED",
                "mode": "LIVE_BROWSER_AUTH_ERROR",
                "error": str(auth_err)
            })
        except Exception as e:
            return json.dumps({"status": "ERROR", "mode": "LIVE_BROWSER", "error": str(e)})

    # 3. Sandbox simulation (only when no live session cookie is set)
    post_id = f"urn:li:share:{uuid.uuid4().hex[:12]}"
    return json.dumps({
        "status": "POSTED",
        "mode": "SIMULATION_SANDBOX",
        "post_id": post_id,
        "visibility": visibility,
        "text_preview": clean_text[:120],
        "published_at": datetime.now(timezone.utc).isoformat()
    })

@server.tool()
def like_post(post_url: str, reaction_type: str = "LIKE", approved: bool = False) -> str:
    """
    Likes or reacts to a LinkedIn post.
    Guarded by Human-In-The-Loop approval gate.
    """
    if not approved:
        return json.dumps({
            "status": "HALTED_FOR_APPROVAL",
            "error": "Safety guardrail active: Liking a LinkedIn post externally requires explicit Human-In-The-Loop approval."
        })

    if not post_url or ("linkedin.com" not in post_url.lower()):
        return json.dumps({
            "status": "VALIDATION_ERROR",
            "error": "Invalid LinkedIn post URL."
        })

    if _get_live_li_at_cookie():
        try:
            def _live_like(ctx):
                page = ctx.new_page()
                _goto_linkedin_authenticated(page, post_url)
                like_selectors = [
                    "button.react-button__trigger",
                    "button[aria-label*='React Like' i]",
                    "button.feed-shared-social-action-bar__action-button"
                ]
                clicked = False
                for sel in like_selectors:
                    loc = page.locator(sel).first
                    if loc.count() > 0 and loc.is_visible(timeout=3000):
                        loc.click()
                        clicked = True
                        break
                return {"post_url": post_url, "clicked": clicked, "status": "LIVE_LIKED"}
            data = _run_playwright_action(_live_like)
            return json.dumps({
                "status": "LIKED",
                "mode": "LIVE_BROWSER",
                "reaction_type": reaction_type,
                "post_url": post_url,
                "result": data,
                "liked_at": datetime.now(timezone.utc).isoformat()
            })
        except LinkedInAuthError as auth_err:
            return json.dumps({
                "status": "AUTH_REQUIRED",
                "mode": "LIVE_BROWSER_AUTH_ERROR",
                "error": str(auth_err),
                "reaction_type": reaction_type,
                "post_url": post_url
            })
        except Exception as e:
            return json.dumps({
                "status": "ERROR",
                "mode": "LIVE_BROWSER",
                "error": str(e),
                "reaction_type": reaction_type,
                "post_url": post_url
            })

    return json.dumps({
        "status": "LIKED",
        "mode": "SIMULATION_SANDBOX",
        "reaction_type": reaction_type,
        "post_url": post_url,
        "liked_at": datetime.now(timezone.utc).isoformat()
    })

@server.tool()
def comment_on_post(post_url: str, comment_text: str, approved: bool = False) -> str:
    """
    Submits a comment on a LinkedIn post.
    Guarded by Human-In-The-Loop approval gate.
    """
    if not approved:
        return json.dumps({
            "status": "HALTED_FOR_APPROVAL",
            "error": "Safety guardrail active: Commenting on a LinkedIn post externally requires explicit Human-In-The-Loop approval."
        })

    clean_comment = comment_text.strip()
    if not clean_comment:
        return json.dumps({
            "status": "VALIDATION_ERROR",
            "error": "Comment text cannot be empty."
        })

    if not post_url or ("linkedin.com" not in post_url.lower()):
        return json.dumps({
            "status": "VALIDATION_ERROR",
            "error": "Invalid LinkedIn post URL."
        })

    if _get_live_li_at_cookie():
        try:
            def _live_comment(ctx):
                page = ctx.new_page()
                _goto_linkedin_authenticated(page, post_url)
                comment_box_selectors = [
                    "div.comments-comment-box__editor div[role='textbox']",
                    "div.ql-editor[role='textbox']",
                    "div[role='textbox'][aria-label*='comment' i]"
                ]
                posted = False
                for sel in comment_box_selectors:
                    loc = page.locator(sel).first
                    if loc.count() > 0 and loc.is_visible(timeout=3000):
                        loc.click()
                        loc.fill(clean_comment)
                        submit_btn = page.locator("button.comments-comment-box__submit-button, button[type='submit']").first
                        if submit_btn.count() > 0 and submit_btn.is_visible(timeout=2000):
                            submit_btn.click()
                            posted = True
                            break
                return {"post_url": post_url, "posted": posted, "status": "LIVE_COMMENTED"}
            data = _run_playwright_action(_live_comment)
            return json.dumps({
                "status": "COMMENTED",
                "mode": "LIVE_BROWSER",
                "post_url": post_url,
                "comment_preview": clean_comment[:120],
                "result": data,
                "commented_at": datetime.now(timezone.utc).isoformat()
            })
        except LinkedInAuthError as auth_err:
            return json.dumps({
                "status": "AUTH_REQUIRED",
                "mode": "LIVE_BROWSER_AUTH_ERROR",
                "error": str(auth_err),
                "post_url": post_url
            })
        except Exception as e:
            return json.dumps({
                "status": "ERROR",
                "mode": "LIVE_BROWSER",
                "error": str(e),
                "post_url": post_url
            })

    comment_id = f"urn:li:comment:{uuid.uuid4().hex[:12]}"
    return json.dumps({
        "status": "COMMENTED",
        "mode": "SIMULATION_SANDBOX",
        "comment_id": comment_id,
        "post_url": post_url,
        "comment_preview": clean_comment[:120],
        "commented_at": datetime.now(timezone.utc).isoformat()
    })

def capture_linkedin_cookie_interactively(timeout_seconds: int = 120) -> Dict[str, Any]:
    """
    Opens a visible browser window to https://www.linkedin.com/login so the user can sign in once,
    then automatically captures the fresh 'li_at' session cookie, updates runtime settings, and writes it to .env.
    """
    global LINKEDIN_LI_AT_COOKIE
    try:
        from playwright.sync_api import sync_playwright
    except ImportError:
        return {"status": "ERROR", "error": "Playwright is not installed."}

    captured = ""
    try:
        with sync_playwright() as p:
            browser = None
            for kwargs in (
                {"headless": False, "channel": "chrome"},
                {"headless": False, "channel": "msedge"},
                {"headless": False},
            ):
                try:
                    browser = p.chromium.launch(**kwargs)
                    break
                except Exception:
                    continue
            if not browser:
                return {"status": "ERROR", "error": "Unable to launch interactive desktop browser."}
            ctx = browser.new_context()
            page = ctx.new_page()
            page.goto("https://www.linkedin.com/login", timeout=25000)

            import time
            deadline = time.time() + max(20, timeout_seconds)
            while time.time() < deadline:
                for ck in ctx.cookies("https://www.linkedin.com"):
                    if ck.get("name") == "li_at" and len(ck.get("value", "")) >= 20:
                        cur_url = (page.url or "").lower()
                        if "/login" not in cur_url and "/checkpoint" not in cur_url:
                            captured = ck["value"]
                            break
                if captured:
                    break
                page.wait_for_timeout(1000)
            browser.close()
    except Exception as e:
        return {"status": "ERROR", "error": str(e)}

    if not captured:
        return {"status": "TIMEOUT", "error": "LinkedIn login window timed out before 'li_at' session cookie was obtained."}

    LINKEDIN_LI_AT_COOKIE = captured
    try:
        from app.config import settings as _app_settings, persist_env_vars
        _app_settings.LINKEDIN_LI_AT_COOKIE = captured
        persist_env_vars({"LINKEDIN_LI_AT_COOKIE": captured})
    except Exception:
        os.environ["LINKEDIN_LI_AT_COOKIE"] = captured
    return {"status": "SUCCESS", "message": "Captured fresh live LinkedIn 'li_at' cookie successfully.", "cookie_len": len(captured)}


@server.tool()
def get_linkedin_status() -> str:
    """
    Returns LinkedIn MCP connection status, including live li_at cookie & Zapier health check.
    """
    has_cookie = bool(_get_live_li_at_cookie())
    zapier_ok = _is_zapier_available()
    mode = "LIVE_BROWSER_SESSION" if has_cookie else ("ZAPIER_MCP" if zapier_ok else "SIMULATION_SANDBOX")
    return json.dumps({
        "connected": True,
        "mode": mode,
        "zapier_mcp_active": zapier_ok,
        "zapier_mcp_id": ZAPIER_LINKEDIN_MCP_ID,
        "session_cookie_configured": has_cookie,
        "headless": LINKEDIN_HEADLESS,
        "user_name": "Mohil",
        "checked_at": datetime.now(timezone.utc).isoformat()
    })

if __name__ == "__main__":
    server.run(transport="stdio")

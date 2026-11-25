"""Playwright Headless Browser Executor for Form Autofilling and Visual Verification."""
import re
import asyncio
import logging
from datetime import datetime, timezone
from pathlib import Path
from typing import Dict, Any, Optional

from app.config import settings
from app.services.autofill.security import UnsafeURLError, validate_external_url

logger = logging.getLogger(__name__)

REPORTS_DIR = Path(settings.DB_PATH).parent / "reports"
REPORTS_DIR.mkdir(parents=True, exist_ok=True)

MAX_PLAYWRIGHT_FIELDS = 100
MAX_FIELD_VALUE_LEN = 10_000


def _is_valid_css_selector(selector: str) -> bool:
    """Rejects selectors with control characters or excessive length."""
    if not selector or len(selector) > 300:
        return False
    return not bool(re.search(r"[\x00-\x1f\x7f]", selector))


async def execute_headless_autofill(
    url: str,
    field_values: Dict[str, str],
    take_screenshot: bool = True,
    allow_localhost: bool = False
) -> Dict[str, Any]:
    """
    Validates URL against SSRF policy, executes headless Playwright browser to
    populate form fields, blocks internal network sub-requests, and captures
    a visual verification screenshot before manual submission.
    """
    safe_url = validate_external_url(url, allow_localhost=allow_localhost)

    if len(field_values) > MAX_PLAYWRIGHT_FIELDS:
        raise ValueError(f"Too many fields supplied (max {MAX_PLAYWRIGHT_FIELDS}).")

    try:
        from playwright.async_api import async_playwright
    except ImportError:
        return {
            "success": False,
            "error": "Playwright is not installed in the environment.",
            "filled_count": 0
        }

    screenshot_path: Optional[str] = None
    filled_count = 0
    errors = []

    try:
        async with async_playwright() as p:
            browser = await p.chromium.launch(headless=True)
            context = await browser.new_context(viewport={"width": 1280, "height": 900})

            # Intercept sub-requests to block browser-side SSRF or local file access
            async def _ssrf_route_guard(route):
                req_url = route.request.url
                try:
                    validate_external_url(req_url, allow_localhost=allow_localhost)
                    await route.continue_()
                except UnsafeURLError:
                    logger.warning("Playwright blocked internal/unsafe sub-request: %s", req_url[:120])
                    await route.abort("blockedbyclient")

            await context.route("**/*", _ssrf_route_guard)
            page = await context.new_page()

            logger.info("Playwright navigating to validated form: %s", safe_url)
            await page.goto(safe_url, timeout=20000, wait_until="domcontentloaded")
            await asyncio.sleep(1.0)

            for selector, value in field_values.items():
                if not selector or value is None:
                    continue
                if not _is_valid_css_selector(selector):
                    errors.append("Skipped invalid CSS selector.")
                    continue
                val_str = str(value)[:MAX_FIELD_VALUE_LEN]
                try:
                    el = await page.wait_for_selector(selector, timeout=2500)
                    if el:
                        tag_name = await el.evaluate("el => el.tagName.toLowerCase()")
                        input_type = await el.evaluate("el => (el.type || '').toLowerCase()")
                        if tag_name == "select":
                            try:
                                await el.select_option(label=val_str)
                            except Exception:
                                await el.select_option(value=val_str)
                        elif input_type in ("checkbox", "radio"):
                            if val_str.lower() in ("true", "yes", "1"):
                                await el.check()
                        else:
                            await el.fill(val_str)
                        filled_count += 1
                except Exception as e:
                    errors.append(f"Failed to fill selector cleanly: {str(e)[:60]}")

            if take_screenshot:
                now_str = datetime.now(timezone.utc).strftime("%Y%m%d_%H%M%S")
                target_file = REPORTS_DIR / f"autofill_preview_{now_str}.png"
                await page.screenshot(path=str(target_file), full_page=True)
                screenshot_path = str(target_file)
                logger.info("Captured autofill visual screenshot: %s", screenshot_path)

            await browser.close()

        return {
            "success": True,
            "url": safe_url,
            "filled_count": filled_count,
            "screenshot_path": screenshot_path,
            "errors": errors,
            "staged_for_review": True
        }

    except Exception as e:
        logger.warning("Playwright execution notice for %s: %s", safe_url, str(e))
        return {
            "success": False,
            "url": safe_url,
            "filled_count": filled_count,
            "simulated": True,
            "notice": "Headless preview unavailable in current runtime; use the 1-click JavaScript bookmarklet directly in browser."
        }

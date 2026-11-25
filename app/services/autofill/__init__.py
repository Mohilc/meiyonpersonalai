"""Autonomous Link and Form Autofill Engine for Meiyon Personal AI Manager."""
from app.services.autofill.security import UnsafeURLError, validate_external_url
from app.services.autofill.form_detector import (
    detect_platform_from_url,
    fetch_and_parse_form,
    fetch_and_parse_form_with_warnings,
    extract_form_fields_from_html,
    extract_form_fields_with_warnings,
    generate_platform_fallback_fields,
    KNOWN_PLATFORMS
)
from app.services.autofill.form_filler import (
    autofill_form,
    list_autofill_history,
    generate_essay_answer,
    generate_bookmarklet_code,
    generate_playwright_snippet
)
from app.services.autofill.playwright_executor import execute_headless_autofill

__all__ = [
    "UnsafeURLError",
    "validate_external_url",
    "detect_platform_from_url",
    "fetch_and_parse_form",
    "fetch_and_parse_form_with_warnings",
    "extract_form_fields_from_html",
    "extract_form_fields_with_warnings",
    "generate_platform_fallback_fields",
    "KNOWN_PLATFORMS",
    "autofill_form",
    "list_autofill_history",
    "generate_essay_answer",
    "generate_bookmarklet_code",
    "generate_playwright_snippet",
    "execute_headless_autofill"
]

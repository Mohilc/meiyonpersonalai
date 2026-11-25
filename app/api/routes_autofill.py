"""FastAPI endpoints for Autonomous Link and Form Autofill Engine."""
import logging
from typing import List
from fastapi import APIRouter, HTTPException, Query

from app.models.autofill import (
    AutofillRequest,
    FormAutofillResult,
    AutofillExecuteRequest,
    AutofillHistoryItem
)
from app.services.autofill import (
    UnsafeURLError,
    autofill_form,
    list_autofill_history,
    fetch_and_parse_form_with_warnings,
    execute_headless_autofill,
    KNOWN_PLATFORMS
)

logger = logging.getLogger(__name__)

router = APIRouter(prefix="/api/autofill", tags=["autofill"])


@router.get("/supported-platforms")
def get_supported_platforms():
    """Returns recognized ATS portals, form platforms, and supported semantic categories."""
    return {
        "supported_platforms": KNOWN_PLATFORMS,
        "supported_categories": [
            "first_name", "last_name", "full_name", "email", "phone",
            "linkedin", "github", "portfolio", "college", "degree",
            "graduation_year", "gpa", "country", "location", "skills",
            "availability", "compensation", "eeo_diversity", "consent",
            "work_authorization", "essay", "resume_upload"
        ],
        "delivery_methods": [
            "1-Click JavaScript Bookmarklet (React/Vue-safe DOM injection)",
            "Automated Headless Playwright Script (SSRF-guarded browser automation + screenshot preview)",
            "Structured Field Mapping JSON (For API/extension integration)"
        ]
    }


@router.get("/history", response_model=List[AutofillHistoryItem])
def get_autofill_history(limit: int = Query(25, ge=1, le=100)):
    """Returns recent autofill preparation history stored in SQLite."""
    return list_autofill_history(limit=limit)


@router.post("/parse")
def parse_form_fields(payload: AutofillRequest):
    """Inspects a validated form link or raw HTML and extracts sanitized input fields."""
    try:
        title, platform, fields, warnings = fetch_and_parse_form_with_warnings(
            payload.url,
            raw_html=payload.raw_html
        )
        return {
            "url": payload.url,
            "title": title,
            "detected_platform": platform,
            "total_fields": len(fields),
            "security_warnings": warnings,
            "fields": [f.model_dump() for f in fields]
        }
    except UnsafeURLError as e:
        raise HTTPException(status_code=400, detail=str(e))
    except Exception as e:
        logger.error("Autofill parse failed: %s", str(e))
        raise HTTPException(status_code=500, detail="Failed to inspect form fields.")


@router.post("/fill", response_model=FormAutofillResult)
def autofill_link(payload: AutofillRequest):
    """
    End-to-end SSRF-safe form autofill pipeline:
    Parses form fields, matches them with Mohil's profile & master resume,
    synthesizes answers for custom questions, and produces safe automation scripts.
    """
    try:
        return autofill_form(
            url=payload.url,
            raw_html=payload.raw_html,
            job_title=payload.job_title,
            company_name=payload.company_name,
            custom_notes=payload.custom_notes,
            use_ai_synthesis=payload.use_ai_synthesis
        )
    except UnsafeURLError as e:
        raise HTTPException(status_code=400, detail=str(e))
    except Exception as e:
        logger.error("Autofill fill failed: %s", str(e))
        raise HTTPException(status_code=500, detail="Failed to generate autofill answers.")


@router.post("/execute")
async def execute_browser_fill(payload: AutofillExecuteRequest):
    """Executes SSRF-guarded headless Playwright browser to populate a form and capture a screenshot."""
    try:
        return await execute_headless_autofill(
            url=payload.url,
            field_values=payload.field_values,
            take_screenshot=payload.take_screenshot
        )
    except UnsafeURLError as e:
        raise HTTPException(status_code=400, detail=str(e))
    except ValueError as e:
        raise HTTPException(status_code=400, detail=str(e))
    except Exception as e:
        logger.error("Autofill headless execution failed: %s", str(e))
        raise HTTPException(status_code=500, detail="Failed to execute headless form filling.")

"""System administration, backup/restore, and health endpoints."""
import time
from pathlib import Path
from typing import List, Dict, Any
from fastapi import APIRouter, HTTPException, Query
from pydantic import BaseModel
from app.config import settings
from app.database import backup_database, restore_database
from app.services import audit_service

router = APIRouter(prefix="/api/system", tags=["System & Maintenance"])

# Track server start time for uptime reporting
_SERVER_START_TIME = time.time()

class ModeUpdateRequest(BaseModel):
    mode: str  # ASSISTED, SUPERVISED, RESTRICTED_AUTONOMY

@router.get("/health")
def health_check():
    uptime_seconds = int(time.time() - _SERVER_START_TIME)
    hours, remainder = divmod(uptime_seconds, 3600)
    minutes, secs = divmod(remainder, 60)
    uptime_str = f"{hours}h {minutes}m {secs}s"
    return {
        "status": "healthy",
        "app_name": settings.APP_NAME,
        "version": settings.APP_VERSION,
        "autonomy_mode": settings.AUTONOMY_MODE,
        "timezone": settings.TIMEZONE,
        "uptime": uptime_str,
        "uptime_seconds": uptime_seconds,
        "telegram_polling": settings.TELEGRAM_ENABLED and bool(settings.TELEGRAM_BOT_TOKEN),
        "meiyongate_enabled": settings.MEIYONGATE_ENABLED,
    }


@router.get("/gateway")
def gateway_status():
    """Returns live connectivity and health status of the MeiyonGate Rust LLM Gateway."""
    from app.services import llm_service
    import httpx
    available = llm_service.is_meiyongate_available(force=True)
    details: Dict[str, Any] = {
        "enabled": settings.MEIYONGATE_ENABLED,
        "url": settings.MEIYONGATE_URL,
        "connected": available,
    }
    if available:
        base = settings.MEIYONGATE_URL.rstrip("/")
        health_url = base[:-3] + "/health" if base.endswith("/v1") else f"{base}/health"
        try:
            with httpx.Client(timeout=1.0) as client:
                r = client.get(health_url)
                if r.status_code == 200:
                    details["gateway_health"] = r.json()
        except Exception:
            pass
    return details

@router.post("/mode")
def update_autonomy_mode(payload: ModeUpdateRequest):
    allowed = ["ASSISTED", "SUPERVISED", "RESTRICTED_AUTONOMY"]
    mode_upper = payload.mode.upper()
    if mode_upper not in allowed:
        raise HTTPException(status_code=400, detail=f"Mode must be one of {allowed}")
    old_mode = settings.AUTONOMY_MODE
    settings.AUTONOMY_MODE = mode_upper
    audit_service.log_audit(
        action_type="AUTONOMY_MODE_CHANGED",
        target_entity="system",
        details={"old_mode": old_mode, "new_mode": mode_upper},
        status="SUCCESS",
        mode=mode_upper
    )
    return {"message": f"Autonomy mode updated to {mode_upper}", "current_mode": mode_upper}

@router.post("/backup")
def create_backup():
    """Triggers an online, point-in-time SQLite backup."""
    backup_path = backup_database()
    audit_service.log_audit(
        action_type="DATABASE_BACKUP_CREATED",
        target_entity="database",
        details={"backup_file": str(backup_path.name)},
        status="SUCCESS"
    )
    return {
        "message": "Backup created successfully",
        "backup_filename": backup_path.name,
        "path": str(backup_path)
    }

@router.get("/backups")
def list_backups():
    """Lists available database backups."""
    files = list(settings.BACKUP_DIR.glob("manager_backup_*.db"))
    files.sort(key=lambda f: f.stat().st_mtime, reverse=True)
    return [
        {
            "filename": f.name,
            "size_bytes": f.stat().st_size,
            "created_at": f.stat().st_mtime
        }
        for f in files
    ]

@router.post("/restore")
def restore_from_backup(filename: str = Query(...)):
    """Restores database from specified backup filename with strict path traversal defense."""
    safe_name = Path(filename).name
    backup_file = (settings.BACKUP_DIR / safe_name).resolve()

    if not str(backup_file).startswith(str(settings.BACKUP_DIR.resolve())):
        raise HTTPException(status_code=400, detail="Invalid backup file path.")
    if not safe_name.endswith(".db") or not backup_file.is_file():
        raise HTTPException(status_code=404, detail="Specified backup file not found")
        
    try:
        restore_database(backup_file)
        audit_service.log_audit(
            action_type="DATABASE_RESTORED",
            target_entity="database",
            details={"restored_from": filename},
            status="SUCCESS"
        )
        return {"message": f"Database successfully restored from {filename}"}
    except Exception as e:
        raise HTTPException(status_code=400, detail=f"Restore failed: {str(e)}")

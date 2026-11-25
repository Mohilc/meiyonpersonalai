"""Service for scheduling, triggering, snoozing, parsing, and delivering proactive reminders."""
import re
import uuid
import logging
from datetime import datetime, timezone, timedelta
from typing import List, Optional, Tuple
from app.database import get_db_connection
from app.config import settings
from app.models.task import (
    ReminderCreate,
    ReminderResponse,
    ReminderStatusEnum,
    TaskCreate,
    PriorityEnum,
    CategoryEnum,
    TaskSourceEnum
)

logger = logging.getLogger(__name__)

# Asia/Kolkata standard offset (UTC+05:30) without requiring external tzdata packages
IST_TZ = timezone(timedelta(hours=5, minutes=30))


def format_ist_timestamp(utc_iso: str) -> str:
    """Formats a UTC ISO timestamp cleanly into human-readable IST time."""
    try:
        dt = datetime.fromisoformat(utc_iso.replace("Z", "+00:00"))
        if dt.tzinfo is None:
            dt = dt.replace(tzinfo=timezone.utc)
        ist_dt = dt.astimezone(IST_TZ)
        return ist_dt.strftime("%a, %b %d at %I:%M %p IST")
    except Exception:
        return utc_iso


def parse_flexible_remind_time(when_str: str) -> str:
    """
    Parses natural-language, relative, or ISO 8601 time strings into a UTC ISO string.
    Supports:
    - ISO 8601: '2026-11-26T18:00:00', '2026-11-26 18:00'
    - Relative: 'in 30 minutes', 'in 2 hours', '30m', '2h', 'in 1 day'
    - Colloquial: 'tomorrow 9am', 'tomorrow at 18:30', 'today 8pm', '6:30 pm'
    """
    raw = (when_str or "").strip()
    now_ist = datetime.now(IST_TZ)

    if not raw:
        return (datetime.now(timezone.utc) + timedelta(minutes=30)).isoformat()

    # 1. Try direct ISO parsing first
    try:
        iso_candidate = raw.replace("Z", "+00:00")
        dt = datetime.fromisoformat(iso_candidate)
        if dt.tzinfo is None:
            dt = dt.replace(tzinfo=IST_TZ)
        return dt.astimezone(timezone.utc).isoformat()
    except ValueError:
        pass

    low = raw.lower()

    # 2. Relative offsets: "in 15 min", "30m", "in 2 hours", "1.5 hrs", "in 2 days"
    rel_match = re.search(
        r"(?:in\s+)?(\d+(?:\.\d+)?)\s*(s|sec|secs|second|seconds|m|min|mins|minute|minutes|h|hr|hrs|hour|hours|d|day|days)\b",
        low
    )
    if rel_match:
        qty = float(rel_match.group(1))
        unit = rel_match.group(2)
        if unit.startswith("s"):
            delta = timedelta(seconds=qty)
        elif unit.startswith("m"):
            delta = timedelta(minutes=qty)
        elif unit.startswith("h"):
            delta = timedelta(hours=qty)
        else:
            delta = timedelta(days=qty)
        return (datetime.now(timezone.utc) + delta).isoformat()

    # 3. Today / Tomorrow + clock time (e.g. "tomorrow 9am", "today 18:30", "6:30 pm")
    target_date = now_ist.date()
    if "tomorrow" in low or "tmrw" in low:
        target_date = (now_ist + timedelta(days=1)).date()

    time_match = re.search(r"(\d{1,2})(?::(\d{2}))?\s*(am|pm)?\b", low)
    if time_match:
        hour = int(time_match.group(1))
        minute = int(time_match.group(2) or 0)
        ampm = time_match.group(3)

        if ampm == "pm" and hour < 12:
            hour += 12
        elif ampm == "am" and hour == 12:
            hour = 0

        if 0 <= hour <= 23 and 0 <= minute <= 59:
            candidate_ist = datetime(
                target_date.year, target_date.month, target_date.day,
                hour, minute, 0, tzinfo=IST_TZ
            )
            # If time already passed today and user didn't explicitly say "today", push to tomorrow
            if candidate_ist <= now_ist and "today" not in low and "tomorrow" not in low and "tmrw" not in low:
                candidate_ist += timedelta(days=1)
            return candidate_ist.astimezone(timezone.utc).isoformat()

    # Fallback: 1 hour from now
    return (datetime.now(timezone.utc) + timedelta(hours=1)).isoformat()


def create_reminder(data: ReminderCreate) -> ReminderResponse:
    """Creates a new reminder for a task."""
    remind_id = str(uuid.uuid4())
    now_iso = datetime.now(timezone.utc).isoformat()

    conn = get_db_connection()
    try:
        with conn:
            conn.execute("""
            INSERT INTO reminders (
                id, task_id, remind_at, status, channel, delivery_message, snooze_count, created_at
            ) VALUES (?, ?, ?, 'SCHEDULED', ?, ?, 0, ?);
            """, (
                remind_id,
                data.task_id,
                data.remind_at,
                data.channel,
                data.delivery_message or "Task deadline reminder",
                now_iso
            ))
        return get_reminder(remind_id)
    finally:
        conn.close()


def schedule_smart_reminder(
    message_or_title: str,
    when_str: str = "in 30 minutes",
    task_id: Optional[str] = None,
    priority: str = "P2_HIGH",
    channel: str = "TELEGRAM"
) -> Tuple[ReminderResponse, str]:
    """
    Schedules a reminder directly from natural input.
    Automatically creates or matches an underlying task commitment so foreign keys remain intact.
    Returns (ReminderResponse, human_ist_time).
    """
    from app.services import task_service

    clean_msg = (message_or_title or "Scheduled Reminder").strip()
    utc_remind_iso = parse_flexible_remind_time(when_str)
    resolved_task_id = task_id

    if resolved_task_id:
        existing_task = task_service.get_task(resolved_task_id)
        if not existing_task:
            resolved_task_id = None

    if not resolved_task_id:
        p_map = {
            "P1": PriorityEnum.P1_URGENT, "URGENT": PriorityEnum.P1_URGENT,
            "P1_URGENT": PriorityEnum.P1_URGENT, "P2": PriorityEnum.P2_HIGH,
            "HIGH": PriorityEnum.P2_HIGH, "P2_HIGH": PriorityEnum.P2_HIGH,
            "P3": PriorityEnum.P3_MEDIUM, "MEDIUM": PriorityEnum.P3_MEDIUM,
            "P3_MEDIUM": PriorityEnum.P3_MEDIUM, "P4": PriorityEnum.P4_LOW,
            "LOW": PriorityEnum.P4_LOW, "P4_LOW": PriorityEnum.P4_LOW
        }
        p_enum = p_map.get(priority.upper().strip(), PriorityEnum.P2_HIGH)
        new_task = task_service.create_task(TaskCreate(
            title=clean_msg,
            description="Auto-created from executive reminder request",
            due_date=utc_remind_iso,
            priority=p_enum,
            category=CategoryEnum.PERSONAL,
            source=TaskSourceEnum.MANUAL
        ))
        resolved_task_id = new_task.id

    reminder = create_reminder(ReminderCreate(
        task_id=resolved_task_id,
        remind_at=utc_remind_iso,
        channel=channel.upper().strip() if channel else "TELEGRAM",
        delivery_message=clean_msg
    ))
    return reminder, format_ist_timestamp(utc_remind_iso)


def get_reminder(remind_id: str) -> Optional[ReminderResponse]:
    """Retrieves a single reminder."""
    conn = get_db_connection()
    try:
        cur = conn.execute("SELECT * FROM reminders WHERE id = ?;", (remind_id,))
        row = cur.fetchone()
        if not row:
            return None
        return ReminderResponse(
            id=row["id"],
            task_id=row["task_id"],
            remind_at=row["remind_at"],
            status=ReminderStatusEnum(row["status"]),
            channel=row["channel"],
            delivery_message=row["delivery_message"],
            delivery_timestamp=row["delivery_timestamp"],
            snooze_count=row["snooze_count"],
            created_at=row["created_at"]
        )
    finally:
        conn.close()


def _dispatch_live_reminder_alert(task_title: str, channel: str, remind_id: str) -> None:
    """Sends a warm, human-sounding reminder alert over Telegram when configured."""
    if not (settings.TELEGRAM_ENABLED and settings.TELEGRAM_BOT_TOKEN and settings.TELEGRAM_ALLOWED_CHAT_ID):
        return
    if channel not in ("TELEGRAM", "ALL", "DASHBOARD"):
        return
    try:
        from app.services import messaging_bot_service
        alert_text = (
            f"⏰ *Hey Mohil, quick heads-up!*\n\n"
            f"It's time for: *{task_title}*\n\n"
            f"Want me to check it off or push it back 15 mins? (Ref: `{remind_id[:8]}`)"
        )
        messaging_bot_service.send_telegram_message(settings.TELEGRAM_ALLOWED_CHAT_ID, alert_text)
    except Exception as e:
        logger.debug("Non-critical live reminder dispatch skip: %s", str(e))


def process_due_reminders() -> List[ReminderResponse]:
    """
    Scans for scheduled reminders that have reached or passed their trigger time.
    Updates SQLite delivery state and dispatches live Telegram push notifications when enabled.
    """
    now_iso = datetime.now(timezone.utc).isoformat()
    conn = get_db_connection()
    delivered_reminders = []

    try:
        cur = conn.execute("""
            SELECT r.*, t.title as task_title
            FROM reminders r
            JOIN tasks t ON r.task_id = t.id
            WHERE r.status = 'SCHEDULED' AND r.remind_at <= ?;
        """, (now_iso,))
        due_rows = cur.fetchall()

        with conn:
            for row in due_rows:
                r_id = row["id"]
                task_title = row["task_title"]
                channel = row["channel"] or "TELEGRAM"
                delivery_msg = f"[ALERT] Task '{task_title}' is due or starting now!"

                conn.execute("""
                UPDATE reminders
                SET status = 'DELIVERED',
                    delivery_timestamp = ?,
                    delivery_message = ?
                WHERE id = ?;
                """, (now_iso, delivery_msg, r_id))

                rem = get_reminder(r_id)
                if rem:
                    delivered_reminders.append(rem)
                    _dispatch_live_reminder_alert(task_title, channel, r_id)

        return delivered_reminders
    finally:
        conn.close()


def snooze_reminder(remind_id: str, minutes: int = 15) -> Optional[ReminderResponse]:
    """Snoozes a reminder by pushing its scheduled time forward."""
    conn = get_db_connection()
    try:
        cur = conn.execute("SELECT * FROM reminders WHERE id = ?;", (remind_id,))
        row = cur.fetchone()
        if not row:
            return None

        new_remind_dt = datetime.now(timezone.utc) + timedelta(minutes=minutes)
        new_remind_iso = new_remind_dt.isoformat()
        new_count = row["snooze_count"] + 1

        with conn:
            conn.execute("""
            UPDATE reminders
            SET status = 'SCHEDULED',
                remind_at = ?,
                snooze_count = ?,
                delivery_timestamp = NULL
            WHERE id = ?;
            """, (new_remind_iso, new_count, remind_id))

        return get_reminder(remind_id)
    finally:
        conn.close()


def dismiss_reminder(remind_id: str) -> Optional[ReminderResponse]:
    """Dismisses a reminder."""
    conn = get_db_connection()
    try:
        with conn:
            conn.execute("UPDATE reminders SET status = 'DISMISSED' WHERE id = ?;", (remind_id,))
        return get_reminder(remind_id)
    finally:
        conn.close()


def list_reminders(status: Optional[str] = None) -> List[ReminderResponse]:
    """Lists reminders filtered by status."""
    conn = get_db_connection()
    try:
        if status:
            cur = conn.execute("SELECT * FROM reminders WHERE status = ? ORDER BY remind_at ASC;", (status,))
        else:
            cur = conn.execute("SELECT * FROM reminders ORDER BY remind_at ASC;")
        rows = cur.fetchall()
        return [
            ReminderResponse(
                id=r["id"],
                task_id=r["task_id"],
                remind_at=r["remind_at"],
                status=ReminderStatusEnum(r["status"]),
                channel=r["channel"],
                delivery_message=r["delivery_message"],
                delivery_timestamp=r["delivery_timestamp"],
                snooze_count=r["snooze_count"],
                created_at=r["created_at"]
            ) for r in rows
        ]
    finally:
        conn.close()

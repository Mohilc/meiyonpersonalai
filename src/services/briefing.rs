//! Daily Executive Briefing Synthesizer.

use crate::db::Db;
use crate::models::DailyBriefing;
use crate::services::{audit, profile, reminders, tasks};
use chrono::{DateTime, Duration, Timelike, Utc};

pub fn generate_daily_briefing(db: &Db) -> DailyBriefing {
    let prof = profile::get_profile(db).ok();
    let name = prof.as_ref().map(|p| p.full_name.as_str()).unwrap_or("Mohil");
    let now_ist = Utc::now().with_timezone(&reminders::ist_offset());
    let today = now_ist.date_naive();
    let next_week = today + Duration::days(7);

    let all_tasks = tasks::list_tasks(db, None, 100);
    let open_tasks: Vec<_> = all_tasks
        .into_iter()
        .filter(|t| matches!(t.status.as_str(), "PENDING" | "IN_PROGRESS"))
        .collect();

    let mut overdue = Vec::new();
    let mut today_list = Vec::new();
    let mut upcoming = Vec::new();

    for t in &open_tasks {
        if let Some(due) = &t.due_date {
            if let Ok(dt) = DateTime::parse_from_rfc3339(&due.replace('Z', "+00:00")) {
                let d_ist = dt.with_timezone(&reminders::ist_offset()).date_naive();
                if d_ist < today {
                    overdue.push(t.clone());
                } else if d_ist == today {
                    today_list.push(t.clone());
                } else if d_ist <= next_week {
                    upcoming.push(t.clone());
                }
            }
        }
    }

    let top_priorities: Vec<_> = open_tasks.iter().take(3).cloned().collect();
    let pending_approvals = audit::list_approvals(db, Some("PENDING"));
    let active_rems = reminders::list_reminders(db, Some("SCHEDULED"));

    let greeting = if now_ist.hour() < 12 {
        format!("Good morning, {}.", name)
    } else if now_ist.hour() < 17 {
        format!("Good afternoon, {}.", name)
    } else {
        format!("Good evening, {}.", name)
    };

    let mut parts = Vec::new();
    if !overdue.is_empty() {
        parts.push(format!("{} task(s) are overdue and worth tackling first.", overdue.len()));
    }
    if !today_list.is_empty() {
        parts.push(format!("You have {} item(s) on today's schedule.", today_list.len()));
    }
    if !pending_approvals.is_empty() {
        parts.push(format!("{} action(s) are paused waiting for your go-ahead.", pending_approvals.len()));
    }
    if parts.is_empty() {
        parts.push("Everything looks calm and clear today — nothing overdue on your plate.".to_string());
    }

    let mut advice = Vec::new();
    if !overdue.is_empty() {
        advice.push(format!("Start by clearing your overdue task: \"{}\".", overdue[0].title));
    }
    if !pending_approvals.is_empty() {
        advice.push("Take a quick look at your pending approvals whenever you're ready.".into());
    }
    advice.push("Keep attendance above 75% and carve out time for your top AI/ML applications today.".into());

    DailyBriefing {
        generated_at: Utc::now().to_rfc3339(),
        greeting,
        top_priorities,
        todays_schedule: today_list,
        overdue_items: overdue,
        upcoming_deadlines: upcoming,
        pending_approvals_count: pending_approvals.len(),
        active_reminders_count: active_rems.len(),
        executive_summary: parts.join(" "),
        strategic_advice: advice,
    }
}

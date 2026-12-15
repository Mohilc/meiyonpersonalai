//! User Profile persistence service.

use crate::db::Db;
use crate::models::{UserProfile, UserProfileUpdate};
use chrono::Utc;
use rusqlite::params;

pub fn get_profile(db: &Db) -> Result<UserProfile, String> {
    let conn = db.open().map_err(|e| e.to_string())?;
    conn.query_row(
        "SELECT id, full_name, education, college, expected_graduation, technical_interests, career_objectives, operating_environment, existing_skills, budget_preference, timezone, updated_at
         FROM user_profile WHERE id = 1;",
        [],
        |r| {
            let ti: String = r.get(5)?;
            let co: String = r.get(6)?;
            let es: String = r.get(8)?;
            Ok(UserProfile {
                id: r.get(0)?,
                full_name: r.get(1)?,
                education: r.get(2)?,
                college: r.get(3)?,
                expected_graduation: r.get(4)?,
                technical_interests: serde_json::from_str(&ti).unwrap_or_default(),
                career_objectives: serde_json::from_str(&co).unwrap_or_default(),
                operating_environment: r.get(7)?,
                existing_skills: serde_json::from_str(&es).unwrap_or_default(),
                budget_preference: r.get(9)?,
                timezone: r.get(10)?,
                updated_at: r.get(11)?,
            })
        },
    )
    .map_err(|e| format!("Profile read error: {}", e))
}

pub fn update_profile(db: &Db, upd: &UserProfileUpdate) -> Result<UserProfile, String> {
    let cur = get_profile(db)?;
    let now = Utc::now().to_rfc3339();
    let conn = db.open().map_err(|e| e.to_string())?;
    conn.execute(
        "UPDATE user_profile SET
            full_name = ?1, education = ?2, college = ?3, expected_graduation = ?4,
            technical_interests = ?5, career_objectives = ?6, operating_environment = ?7,
            existing_skills = ?8, budget_preference = ?9, timezone = ?10, updated_at = ?11
         WHERE id = 1;",
        params![
            upd.full_name.as_ref().unwrap_or(&cur.full_name),
            upd.education.as_ref().unwrap_or(&cur.education),
            upd.college.as_ref().unwrap_or(&cur.college),
            upd.expected_graduation.as_ref().unwrap_or(&cur.expected_graduation),
            serde_json::to_string(upd.technical_interests.as_ref().unwrap_or(&cur.technical_interests)).unwrap_or_else(|_| "[]".into()),
            serde_json::to_string(upd.career_objectives.as_ref().unwrap_or(&cur.career_objectives)).unwrap_or_else(|_| "[]".into()),
            upd.operating_environment.as_ref().unwrap_or(&cur.operating_environment),
            serde_json::to_string(upd.existing_skills.as_ref().unwrap_or(&cur.existing_skills)).unwrap_or_else(|_| "[]".into()),
            upd.budget_preference.as_ref().unwrap_or(&cur.budget_preference),
            upd.timezone.as_ref().unwrap_or(&cur.timezone),
            now
        ],
    )
    .map_err(|e| e.to_string())?;
    get_profile(db)
}

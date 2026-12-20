//! Academic Attendance Tracking, 75% Compliance Math, Assignments & Pure-Rust PDF Generator (`printpdf`).

use crate::config::AppSettings;
use crate::db::Db;
use crate::models::{
    Assignment, AssignmentCreate, AssignmentUpdate, AttendanceRecord, AttendanceRecordCreate,
    OverallAttendanceSummary, SubjectAttendanceSummary,
};
use crate::services::profile;
use chrono::Utc;
use printpdf::{BuiltinFont, Mm, PdfDocument};
use rusqlite::{params, OptionalExtension};
use std::collections::BTreeMap;
use std::fs::File;
use std::io::BufWriter;
use std::path::PathBuf;
use uuid::Uuid;

pub fn mark_attendance(db: &Db, req: &AttendanceRecordCreate) -> Result<AttendanceRecord, String> {
    let id = Uuid::new_v4().to_string();
    let now = Utc::now().to_rfc3339();
    let rec_date = req.date.clone().unwrap_or_else(|| Utc::now().format("%Y-%m-%d").to_string());
    let status = if req.status.trim().eq_ignore_ascii_case("ABSENT") { "ABSENT" } else { "PRESENT" };
    let conn = db.open().map_err(|e| e.to_string())?;
    conn.execute(
        "INSERT INTO attendance_records (id, subject, status, date, period, notes, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7);",
        params![id, req.subject.trim(), status, rec_date, req.period, req.notes, now],
    )
    .map_err(|e| e.to_string())?;

    Ok(AttendanceRecord {
        id,
        subject: req.subject.trim().to_string(),
        status: status.to_string(),
        date: rec_date,
        period: req.period,
        notes: req.notes.clone(),
        created_at: now,
    })
}

pub fn get_absent_history(db: &Db, limit: i64) -> Vec<AttendanceRecord> {
    let Ok(conn) = db.open() else { return Vec::new(); };
    let Ok(mut stmt) = conn.prepare(
        "SELECT id, subject, status, date, period, notes, created_at
         FROM attendance_records WHERE status = 'ABSENT' ORDER BY date DESC, created_at DESC LIMIT ?1;"
    ) else { return Vec::new(); };
    let Ok(rows) = stmt.query_map(params![limit.clamp(1, 200)], |r| {
        Ok(AttendanceRecord {
            id: r.get(0)?,
            subject: r.get(1)?,
            status: r.get(2)?,
            date: r.get(3)?,
            period: r.get(4)?,
            notes: r.get(5)?,
            created_at: r.get(6)?,
        })
    }) else { return Vec::new(); };
    rows.filter_map(|x| x.ok()).collect()
}

pub fn get_attendance_summary(db: &Db) -> OverallAttendanceSummary {
    let mut map: BTreeMap<String, (i64, i64)> = BTreeMap::new(); // subject -> (present, absent)
    if let Ok(conn) = db.open() {
        if let Ok(mut stmt) = conn.prepare("SELECT subject, status, COUNT(*) FROM attendance_records GROUP BY subject, status;") {
            if let Ok(rows) = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)?))) {
                for (sub, st, cnt) in rows.filter_map(|x| x.ok()) {
                    let entry = map.entry(sub).or_insert((0, 0));
                    if st == "ABSENT" {
                        entry.1 += cnt;
                    } else {
                        entry.0 += cnt;
                    }
                }
            }
        }
    }

    let mut total_att = 0_i64;
    let mut total_abs = 0_i64;
    let mut subjects = Vec::new();

    for (sub, (att, abs)) in map {
        let tot = att + abs;
        total_att += att;
        total_abs += abs;
        let pct = if tot > 0 { ((att as f64 / tot as f64) * 1000.0).round() / 10.0 } else { 0.0 };
        // Exact integer formula (`max(0, 3*held - 4*attended)`) compared BEFORE rounding
        let is_safe = tot == 0 || 4 * att >= 3 * tot;
        let needed = if tot > 0 { (3 * tot - 4 * att).max(0) } else { 0 };
        subjects.push(SubjectAttendanceSummary {
            subject: sub,
            total_classes: tot,
            attended: att,
            absent: abs,
            percentage: pct,
            is_safe,
            classes_needed_for_75: needed,
        });
    }

    let total_cls = total_att + total_abs;
    let overall_pct = if total_cls > 0 {
        ((total_att as f64 / total_cls as f64) * 1000.0).round() / 10.0
    } else {
        0.0
    };
    let overall_safe = total_cls == 0 || 4 * total_att >= 3 * total_cls;

    OverallAttendanceSummary {
        total_classes: total_cls,
        total_attended: total_att,
        total_absent: total_abs,
        overall_percentage: overall_pct,
        is_safe: overall_safe,
        subjects,
        recent_absences: get_absent_history(db, 10),
    }
}

pub fn create_assignment(db: &Db, req: &AssignmentCreate) -> Result<Assignment, String> {
    let id = Uuid::new_v4().to_string();
    let now = Utc::now().to_rfc3339();
    let conn = db.open().map_err(|e| e.to_string())?;
    conn.execute(
        "INSERT INTO assignments (id, subject, title, description, due_date, status, max_marks, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, 'PENDING', ?6, ?7);",
        params![id, req.subject.trim(), req.title.trim(), req.description, req.due_date, req.max_marks, now],
    )
    .map_err(|e| e.to_string())?;
    get_assignment(db, &id)?.ok_or_else(|| "Assignment creation failed.".into())
}

pub fn get_assignment(db: &Db, id_or_prefix: &str) -> Result<Option<Assignment>, String> {
    let conn = db.open().map_err(|e| e.to_string())?;
    let clean = id_or_prefix.trim();
    let prefix = format!("{}%", clean);
    conn.query_row(
        "SELECT id, subject, title, description, due_date, status, marks_obtained, max_marks, submitted_at, created_at
         FROM assignments WHERE id = ?1 OR id LIKE ?2 LIMIT 1;",
        params![clean, prefix],
        map_assignment,
    )
    .optional()
    .map_err(|e| e.to_string())
}

pub fn list_assignments(db: &Db, status: Option<&str>) -> Vec<Assignment> {
    let Ok(conn) = db.open() else { return Vec::new(); };
    if let Some(st) = status {
        let Ok(mut stmt) = conn.prepare(
            "SELECT id, subject, title, description, due_date, status, marks_obtained, max_marks, submitted_at, created_at
             FROM assignments WHERE status = ?1 ORDER BY due_date ASC;"
        ) else { return Vec::new(); };
        let Ok(rows) = stmt.query_map(params![st.trim().to_uppercase()], map_assignment) else { return Vec::new(); };
        return rows.filter_map(|x| x.ok()).collect();
    }
    let Ok(mut stmt) = conn.prepare(
        "SELECT id, subject, title, description, due_date, status, marks_obtained, max_marks, submitted_at, created_at
         FROM assignments ORDER BY due_date ASC;"
    ) else { return Vec::new(); };
    let Ok(rows) = stmt.query_map([], map_assignment) else { return Vec::new(); };
    rows.filter_map(|x| x.ok()).collect()
}

pub fn update_assignment(db: &Db, id_or_prefix: &str, upd: &AssignmentUpdate) -> Result<Option<Assignment>, String> {
    let Some(cur) = get_assignment(db, id_or_prefix)? else { return Ok(None); };
    let st = upd.status.as_ref().unwrap_or(&cur.status).to_uppercase();
    let sub_at = if st == "SUBMITTED" && cur.submitted_at.is_none() {
        Some(Utc::now().to_rfc3339())
    } else {
        cur.submitted_at.clone()
    };
    let conn = db.open().map_err(|e| e.to_string())?;
    conn.execute(
        "UPDATE assignments SET status = ?1, marks_obtained = ?2, description = ?3, submitted_at = ?4 WHERE id = ?5;",
        params![
            st,
            upd.marks_obtained.or(cur.marks_obtained),
            upd.description.as_ref().or(cur.description.as_ref()),
            sub_at,
            cur.id
        ],
    )
    .map_err(|e| e.to_string())?;
    get_assignment(db, &cur.id)
}

/// Generates an official A4 PDF Academic Attendance & Assignment Report using pure Rust (`printpdf`).
pub fn generate_academic_pdf_report(db: &Db, settings: &AppSettings) -> Result<PathBuf, String> {
    let _ = std::fs::create_dir_all(&settings.reports_dir);
    let summary = get_attendance_summary(db);
    let assigns = list_assignments(db, None);
    let prof = profile::get_profile(db).ok();

    let (doc, page1, layer1) = PdfDocument::new(
        "Meiyon Academic Compliance Report",
        Mm(210.0),
        Mm(297.0),
        "Layer 1",
    );
    let font_bold = doc.add_builtin_font(BuiltinFont::HelveticaBold).map_err(|e| e.to_string())?;
    let font_reg = doc.add_builtin_font(BuiltinFont::Helvetica).map_err(|e| e.to_string())?;
    let layer = doc.get_page(page1).get_layer(layer1);

    let mut y = 278.0_f32;
    layer.use_text("MEIYON ACADEMIC COMPLIANCE & ATTENDANCE REPORT", 15.0, Mm(16.0), Mm(y), &font_bold);
    y -= 8.0;
    if let Some(p) = &prof {
        layer.use_text(&format!("Student: {} | {}", p.full_name, p.college), 10.0, Mm(16.0), Mm(y), &font_reg);
        y -= 6.0;
    }
    layer.use_text(
        &format!(
            "Overall Attendance: {:.1}% ({} / {} attended, {} absent) | 75% Status: {}",
            summary.overall_percentage,
            summary.total_attended,
            summary.total_classes,
            summary.total_absent,
            if summary.is_safe { "SAFE" } else { "BELOW 75% ALERT" }
        ),
        10.5,
        Mm(16.0),
        Mm(y),
        &font_bold,
    );
    y -= 10.0;

    layer.use_text("Subject Breakdown:", 12.0, Mm(16.0), Mm(y), &font_bold);
    y -= 6.0;
    for s in summary.subjects.iter().take(12) {
        layer.use_text(
            &format!(
                "- {}: {:.1}% ({}/{} classes) [{} | Need {}]",
                s.subject, s.percentage, s.attended, s.total_classes,
                if s.is_safe { "OK" } else { "RISK" }, s.classes_needed_for_75
            ),
            9.5,
            Mm(18.0),
            Mm(y),
            &font_reg,
        );
        y -= 5.5;
    }

    y -= 6.0;
    layer.use_text(&format!("Assignments ({} total):", assigns.len()), 12.0, Mm(16.0), Mm(y), &font_bold);
    y -= 6.0;
    for a in assigns.iter().take(12) {
        if y < 22.0 { break; }
        layer.use_text(
            &format!("- [{}] {}: {} (Due: {})", a.status, a.subject, a.title, a.due_date),
            9.5,
            Mm(18.0),
            Mm(y),
            &font_reg,
        );
        y -= 5.5;
    }

    let filename = format!("academic_report_{}.pdf", Utc::now().format("%Y%m%d_%H%M%S"));
    let out_path = settings.reports_dir.join(filename);
    let file = File::create(&out_path).map_err(|e| e.to_string())?;
    doc.save(&mut BufWriter::new(file)).map_err(|e| e.to_string())?;
    Ok(out_path)
}

fn map_assignment(r: &rusqlite::Row<'_>) -> rusqlite::Result<Assignment> {
    Ok(Assignment {
        id: r.get(0)?,
        subject: r.get(1)?,
        title: r.get(2)?,
        description: r.get(3)?,
        due_date: r.get(4)?,
        status: r.get(5)?,
        marks_obtained: r.get(6)?,
        max_marks: r.get(7)?,
        submitted_at: r.get(8)?,
        created_at: r.get(9)?,
    })
}

//! Career Automation, Fraud Detection, Master Resume & Application Tracking Service.

use crate::config::AppSettings;
use crate::db::Db;
use crate::models::{
    JobApplicationCreate, JobApplicationResponse, JobApplicationUpdate, JobListingCreate,
    JobListingResponse, JobVerificationReport, MasterResumeResponse, MasterResumeUpdate,
    TailoredResumeResponse,
};
use crate::services::{audit, search};
use chrono::Utc;
use regex::Regex;
use rusqlite::{params, OptionalExtension};
use serde_json::json;
use std::collections::HashMap;
use url::Url;
use uuid::Uuid;

const LEGITIMATE_ATS_DOMAINS: &[&str] = &[
    "greenhouse.io", "lever.co", "workday.com", "smartrecruiters.com",
    "ashbyhq.com", "bamboohr.com", "myworkdayjobs.com", "jobvite.com",
    "icims.com", "workable.com", "rippling.com",
];

const FRAUD_KEYWORDS: &[&str] = &[
    "application fee", "registration fee", "processing fee", "training fee",
    "pay for background check", "wire transfer", "western union", "crypto payment",
    "bitcoin payment", "gift card", "check cashing", "security deposit", "send money",
];

pub fn verify_job_listing(company: &str, source_url: &str, description: &str) -> (String, JobVerificationReport) {
    let desc_low = description.to_lowercase();
    let domain = Url::parse(source_url).ok().and_then(|u| u.host_str().map(str::to_lowercase)).unwrap_or_default();

    let mut suspicious = Vec::new();
    let mut findings = Vec::new();
    for kw in FRAUD_KEYWORDS {
        if desc_low.contains(kw) {
            suspicious.push(format!("Financial demand detected: '{}'", kw));
        }
    }

    let is_ats = LEGITIMATE_ATS_DOMAINS.iter().any(|ats| domain.contains(ats));
    let careers_status = if is_ats {
        findings.push(format!("Hosted on recognized corporate ATS: {}", domain));
        "CONFIRMED_OFFICIAL_PORTAL"
    } else {
        findings.push(format!("Application hosted on domain: {}", domain));
        "THIRD_PARTY_OR_DIRECT_DOMAIN"
    };

    let email_re = Regex::new(r"[\w\.-]+@[\w\.-]+\.\w+").unwrap();
    let mut rec_cons = "NO_RECRUITER_CONTACT_FOUND".to_string();
    for m in email_re.find_iter(description) {
        let em = m.as_str();
        let dom = em.split('@').nth(1).unwrap_or("").to_lowercase();
        if ["gmail.com", "yahoo.com", "hotmail.com", "outlook.com"].contains(&dom.as_str()) && company.trim().len() > 3 {
            suspicious.push(format!("Company '{}' uses free webmail: {}", company, em));
            rec_cons = "FREE_WEBMAIL_MISMATCH".to_string();
        } else {
            rec_cons = format!("Corporate domain contact: {}", dom);
            findings.push(format!("Recruiter email matches domain: {}", em));
        }
    }

    let status = if !suspicious.is_empty() {
        "HIGH_RISK"
    } else if is_ats {
        "VERIFIED_BY_EVIDENCE"
    } else {
        "NEEDS_REVIEW"
    };

    (
        status.to_string(),
        JobVerificationReport {
            employer_identity: company.to_string(),
            official_website: Url::parse(source_url).ok().map(|u| format!("{}://{}", u.scheme(), u.host_str().unwrap_or(""))),
            careers_page_status: careers_status.to_string(),
            recruiter_domain_consistency: rec_cons,
            application_url_safety: if source_url.starts_with("https://") { "HTTPS_VERIFIED".into() } else { "NON_HTTPS".into() },
            suspicious_indicators: suspicious,
            evidence_findings: findings,
            confidence_level: if status == "VERIFIED_BY_EVIDENCE" { "HIGH".into() } else if status == "HIGH_RISK" { "LOW".into() } else { "MEDIUM".into() },
            recommended_action: if status == "HIGH_RISK" { "DO NOT APPLY — Likely scam or advance-fee trap.".into() } else { "Proceed with tailored factual application.".into() },
        },
    )
}

pub fn create_or_update_job(db: &Db, req: &JobListingCreate) -> Result<JobListingResponse, String> {
    let (ver_status, report) = verify_job_listing(&req.company, &req.source_url, &req.description);
    let resume = get_active_master_resume(db).ok();
    let skills = resume.as_ref().map(|r| r.skills.clone()).unwrap_or_default();
    let desc_low = req.description.to_lowercase();
    let mut matched = Vec::new();
    let mut missing = Vec::new();
    for sk in &skills {
        if desc_low.contains(&sk.to_lowercase()) {
            matched.push(sk.clone());
        }
    }
    for req_sk in ["PyTorch", "TensorFlow", "Kubernetes", "Docker", "Rust", "Python", "FastAPI"] {
        if desc_low.contains(&req_sk.to_lowercase()) && !matched.iter().any(|m| m.eq_ignore_ascii_case(req_sk)) {
            missing.push(req_sk.to_string());
        }
    }
    let score = if skills.is_empty() { 70 } else { (60 + matched.len() * 8).min(98) as i64 };

    let id = Uuid::new_v4().to_string();
    let now = Utc::now().to_rfc3339();
    let conn = db.open().map_err(|e| e.to_string())?;
    conn.execute(
        "INSERT INTO job_listings (id, title, company, location, is_remote, job_type, source_url, source_name, description, salary_info, application_deadline, match_score, suitability_explanation, missing_qualifications, matching_skills, verification_status, verification_report, discovered_at, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?18)
         ON CONFLICT(source_url) DO UPDATE SET match_score=excluded.match_score, verification_status=excluded.verification_status, verification_report=excluded.verification_report;",
        params![
            id, req.title, req.company, req.location, if req.is_remote { 1 } else { 0 }, req.job_type,
            req.source_url, req.source_name, req.description, req.salary_info, req.application_deadline,
            score, format!("Matched {} skills against master B.Tech AI resume.", matched.len()),
            serde_json::to_string(&missing).unwrap_or_else(|_| "[]".into()),
            serde_json::to_string(&matched).unwrap_or_else(|_| "[]".into()),
            ver_status, serde_json::to_string(&report).unwrap_or_else(|_| "{}".into()), now
        ],
    )
    .map_err(|e| e.to_string())?;
    get_job_by_url(db, &req.source_url)?.ok_or_else(|| "Job persistence failed.".into())
}

pub fn get_job(db: &Db, id: &str) -> Result<Option<JobListingResponse>, String> {
    let conn = db.open().map_err(|e| e.to_string())?;
    conn.query_row("SELECT * FROM job_listings WHERE id = ?1;", params![id], map_job).optional().map_err(|e| e.to_string())
}

fn get_job_by_url(db: &Db, url: &str) -> Result<Option<JobListingResponse>, String> {
    let conn = db.open().map_err(|e| e.to_string())?;
    conn.query_row("SELECT * FROM job_listings WHERE source_url = ?1;", params![url], map_job).optional().map_err(|e| e.to_string())
}

pub fn list_jobs(db: &Db, status: Option<&str>) -> Vec<JobListingResponse> {
    let Ok(conn) = db.open() else { return Vec::new(); };
    if let Some(st) = status {
        let Ok(mut stmt) = conn.prepare("SELECT * FROM job_listings WHERE verification_status = ?1 ORDER BY match_score DESC, created_at DESC LIMIT 50;") else { return Vec::new(); };
        let Ok(rows) = stmt.query_map(params![st], map_job) else { return Vec::new(); };
        return rows.filter_map(|x| x.ok()).collect();
    }
    let Ok(mut stmt) = conn.prepare("SELECT * FROM job_listings ORDER BY match_score DESC, created_at DESC LIMIT 50;") else { return Vec::new(); };
    let Ok(rows) = stmt.query_map([], map_job) else { return Vec::new(); };
    rows.filter_map(|x| x.ok()).collect()
}

pub async fn discover_jobs(db: &Db, settings: &AppSettings, query: &str) -> Vec<JobListingResponse> {
    let q = if query.trim().is_empty() { "AI ML Software Intern Fresher India site:greenhouse.io OR site:lever.co" } else { query.trim() };
    let web = search::search_google(settings, q, 6).await;
    let items = web.get("organic_results").and_then(|v| v.as_array()).cloned().unwrap_or_default();
    let mut created = Vec::new();
    for it in items {
        let title = it.get("title").and_then(|v| v.as_str()).unwrap_or("AI/ML Engineer").to_string();
        let link = it.get("link").and_then(|v| v.as_str()).unwrap_or("").to_string();
        let snippet = it.get("snippet").and_then(|v| v.as_str()).unwrap_or("AI/ML internship & entry-level opportunity.").to_string();
        if link.is_empty() { continue; }
        let company = it.get("displayed_link").and_then(|v| v.as_str()).unwrap_or("Partner Company").to_string();
        if let Ok(job) = create_or_update_job(db, &JobListingCreate {
            title, company, location: "Remote / India".into(), is_remote: true, job_type: "INTERNSHIP".into(),
            source_url: link, source_name: "Web Discovery".into(), description: snippet, salary_info: None, application_deadline: None,
        }) {
            created.push(job);
        }
    }
    if created.is_empty() {
        return list_jobs(db, None);
    }
    created
}

pub fn get_active_master_resume(db: &Db) -> Result<MasterResumeResponse, String> {
    let conn = db.open().map_err(|e| e.to_string())?;
    conn.query_row(
        "SELECT id, version_label, full_name, contact_email, phone, linkedin_url, github_url, summary, education, experience, projects, skills, certifications, ats_score, ats_feedback, raw_text, is_active, updated_at
         FROM master_resumes WHERE is_active = 1 LIMIT 1;",
        [],
        |r| {
            Ok(MasterResumeResponse {
                id: r.get(0)?,
                version_label: r.get(1)?,
                full_name: r.get(2)?,
                contact_email: r.get(3)?,
                phone: r.get(4)?,
                linkedin_url: r.get(5)?,
                github_url: r.get(6)?,
                summary: r.get(7)?,
                education: serde_json::from_str(&r.get::<_, String>(8)?).unwrap_or_default(),
                experience: serde_json::from_str(&r.get::<_, String>(9)?).unwrap_or_default(),
                projects: serde_json::from_str(&r.get::<_, String>(10)?).unwrap_or_default(),
                skills: serde_json::from_str(&r.get::<_, String>(11)?).unwrap_or_default(),
                certifications: serde_json::from_str(&r.get::<_, String>(12)?).unwrap_or_default(),
                ats_score: r.get(13)?,
                ats_feedback: serde_json::from_str(&r.get::<_, String>(14)?).unwrap_or_default(),
                raw_text: r.get(15)?,
                is_active: r.get::<_, i64>(16)? != 0,
                updated_at: r.get(17)?,
            })
        },
    )
    .map_err(|e| format!("Master resume not found: {}", e))
}

pub fn update_master_resume(db: &Db, upd: &MasterResumeUpdate) -> Result<MasterResumeResponse, String> {
    let cur = get_active_master_resume(db)?;
    let now = Utc::now().to_rfc3339();
    let conn = db.open().map_err(|e| e.to_string())?;
    conn.execute(
        "UPDATE master_resumes SET summary=?1, education=?2, projects=?3, skills=?4, contact_email=?5, phone=?6, linkedin_url=?7, github_url=?8, updated_at=?9 WHERE id=?10;",
        params![
            upd.summary.as_ref().unwrap_or(&cur.summary),
            serde_json::to_string(upd.education.as_ref().unwrap_or(&cur.education)).unwrap_or_else(|_| "[]".into()),
            serde_json::to_string(upd.projects.as_ref().unwrap_or(&cur.projects)).unwrap_or_else(|_| "[]".into()),
            serde_json::to_string(upd.skills.as_ref().unwrap_or(&cur.skills)).unwrap_or_else(|_| "[]".into()),
            upd.contact_email.as_ref().or(cur.contact_email.as_ref()),
            upd.phone.as_ref().or(cur.phone.as_ref()),
            upd.linkedin_url.as_ref().or(cur.linkedin_url.as_ref()),
            upd.github_url.as_ref().or(cur.github_url.as_ref()),
            now, cur.id
        ],
    )
    .map_err(|e| e.to_string())?;
    get_active_master_resume(db)
}

pub fn tailor_resume_for_job(db: &Db, job_id: &str) -> Result<TailoredResumeResponse, String> {
    let job = get_job(db, job_id)?.ok_or_else(|| format!("Job '{}' not found", job_id))?;
    let master = get_active_master_resume(db)?;
    let now = Utc::now().to_rfc3339();
    let tailored_summary = format!(
        "{} Targeting {} at {} leveraging verified hands-on AI/ML, Rust/Python & autonomous systems projects (zero fabricated work history).",
        master.summary, job.title, job.company
    );
    let cover_letter = format!(
        "Dear {} Hiring Team,\n\nI am excited to apply for the {} position. As a B.Tech CSE (AI) '27 undergraduate at MBCCET, my engineering work focuses on autonomous drone ML telemetry, FastAPI/Rust backend systems, and safe agentic workflows.\n\nBest regards,\n{}",
        job.company, job.title, master.full_name
    );
    let mut answers = HashMap::new();
    answers.insert("why_interested".into(), format!("Aligned with my hands-on AI/ML and software systems projects for {}'s {} role.", job.company, job.title));

    let tid = Uuid::new_v4().to_string();
    let gap = json!({"matched": job.matching_skills, "missing": job.missing_qualifications, "match_score": job.match_score});
    let changes = vec![format!("Tailored summary and cover letter strictly from verified projects for {} @ {}.", job.title, job.company)];
    let conn = db.open().map_err(|e| e.to_string())?;
    conn.execute(
        "INSERT INTO tailored_resumes (id, job_id, version_label, tailored_summary, tailored_skills, tailored_projects, cover_letter, application_answers, keyword_gap_analysis, changes_made, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11);",
        params![
            tid, job.id, format!("{}-{}", master.version_label, &job.id[..job.id.len().min(6)]),
            tailored_summary, serde_json::to_string(&master.skills).unwrap(),
            serde_json::to_string(&master.projects).unwrap(), cover_letter,
            serde_json::to_string(&answers).unwrap(), gap.to_string(),
            serde_json::to_string(&changes).unwrap(), now
        ],
    ).map_err(|e| e.to_string())?;

    Ok(TailoredResumeResponse {
        id: tid,
        job_id: job.id,
        version_label: format!("{}-tailored", master.version_label),
        tailored_summary,
        tailored_skills: master.skills,
        tailored_projects: master.projects,
        cover_letter,
        application_answers: answers,
        keyword_gap_analysis: gap,
        changes_made: changes,
        created_at: now,
    })
}

pub fn create_application(db: &Db, req: &JobApplicationCreate, autonomy_mode: &str) -> Result<JobApplicationResponse, String> {
    let app_id = Uuid::new_v4().to_string();
    let now = Utc::now().to_rfc3339();
    let appr = audit::create_approval_request(
        db,
        &format!("Submit Application: {} at {}", req.position, req.company),
        "Human authorization required before submitting external job application.",
        &json!({"type": "SUBMIT_JOB_APPLICATION", "application_id": app_id, "company": req.company, "position": req.position, "url": req.job_url}),
        "HIGH",
        autonomy_mode,
    )?;

    let conn = db.open().map_err(|e| e.to_string())?;
    conn.execute(
        "INSERT INTO job_applications (id, job_id, company, position, job_url, resume_version, status, recruiter_name, recruiter_email, interview_stages, notes, approval_id, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'READY_FOR_APPROVAL', ?7, ?8, '[]', ?9, ?10, ?11, ?11);",
        params![app_id, req.job_id, req.company, req.position, req.job_url, req.resume_version, req.recruiter_name, req.recruiter_email, req.notes, appr.id, now],
    )
    .map_err(|e| e.to_string())?;
    get_application(db, &app_id)?.ok_or_else(|| "Application creation failed.".into())
}

pub fn get_application(db: &Db, id: &str) -> Result<Option<JobApplicationResponse>, String> {
    let conn = db.open().map_err(|e| e.to_string())?;
    conn.query_row("SELECT * FROM job_applications WHERE id = ?1;", params![id], map_app).optional().map_err(|e| e.to_string())
}

pub fn list_applications(db: &Db) -> Vec<JobApplicationResponse> {
    let Ok(conn) = db.open() else { return Vec::new(); };
    let Ok(mut stmt) = conn.prepare("SELECT * FROM job_applications ORDER BY updated_at DESC LIMIT 100;") else { return Vec::new(); };
    let Ok(rows) = stmt.query_map([], map_app) else { return Vec::new(); };
    rows.filter_map(|x| x.ok()).collect()
}

pub fn update_application(db: &Db, id: &str, upd: &JobApplicationUpdate) -> Result<Option<JobApplicationResponse>, String> {
    let Some(cur) = get_application(db, id)? else { return Ok(None); };
    let now = Utc::now().to_rfc3339();
    let conn = db.open().map_err(|e| e.to_string())?;
    conn.execute(
        "UPDATE job_applications SET status=?1, interview_stages=?2, follow_up_date=?3, next_action=?4, notes=?5, updated_at=?6 WHERE id=?7;",
        params![
            upd.status.as_ref().unwrap_or(&cur.status),
            serde_json::to_string(upd.interview_stages.as_ref().unwrap_or(&cur.interview_stages)).unwrap_or_else(|_| "[]".into()),
            upd.follow_up_date.as_ref().or(cur.follow_up_date.as_ref()),
            upd.next_action.as_ref().or(cur.next_action.as_ref()),
            upd.notes.as_ref().or(cur.notes.as_ref()),
            now, cur.id
        ],
    )
    .map_err(|e| e.to_string())?;
    get_application(db, &cur.id)
}

fn map_job(r: &rusqlite::Row<'_>) -> rusqlite::Result<JobListingResponse> {
    Ok(JobListingResponse {
        id: r.get("id")?,
        title: r.get("title")?,
        company: r.get("company")?,
        location: r.get("location")?,
        is_remote: r.get::<_, i64>("is_remote")? != 0,
        job_type: r.get("job_type")?,
        source_url: r.get("source_url")?,
        source_name: r.get("source_name")?,
        description: r.get("description")?,
        salary_info: r.get("salary_info")?,
        application_deadline: r.get("application_deadline")?,
        match_score: r.get("match_score")?,
        suitability_explanation: r.get("suitability_explanation")?,
        missing_qualifications: serde_json::from_str(&r.get::<_, Option<String>>("missing_qualifications")?.unwrap_or_else(|| "[]".into())).unwrap_or_default(),
        matching_skills: serde_json::from_str(&r.get::<_, Option<String>>("matching_skills")?.unwrap_or_else(|| "[]".into())).unwrap_or_default(),
        verification_status: r.get("verification_status")?,
        verification_report: serde_json::from_str(&r.get::<_, String>("verification_report")?).unwrap_or(JobVerificationReport {
            employer_identity: String::new(), official_website: None, careers_page_status: String::new(),
            recruiter_domain_consistency: String::new(), application_url_safety: String::new(),
            suspicious_indicators: vec![], evidence_findings: vec![], confidence_level: "MEDIUM".into(), recommended_action: String::new(),
        }),
        discovered_at: r.get("discovered_at")?,
        created_at: r.get("created_at")?,
    })
}

fn map_app(r: &rusqlite::Row<'_>) -> rusqlite::Result<JobApplicationResponse> {
    Ok(JobApplicationResponse {
        id: r.get("id")?,
        job_id: r.get("job_id")?,
        company: r.get("company")?,
        position: r.get("position")?,
        job_url: r.get("job_url")?,
        resume_version: r.get("resume_version")?,
        status: r.get("status")?,
        recruiter_name: r.get("recruiter_name")?,
        recruiter_email: r.get("recruiter_email")?,
        interview_stages: serde_json::from_str(&r.get::<_, String>("interview_stages")?).unwrap_or_default(),
        application_date: r.get("application_date")?,
        follow_up_date: r.get("follow_up_date")?,
        next_action: r.get("next_action")?,
        notes: r.get("notes")?,
        approval_id: r.get("approval_id")?,
        created_at: r.get("created_at")?,
        updated_at: r.get("updated_at")?,
    })
}

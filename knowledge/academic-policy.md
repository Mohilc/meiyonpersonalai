---
type: policy
title: College Academic Attendance & Assignment Policy
description: Mandatory 75% attendance calculation formula, bot commands, and ReportLab PDF export rules.
tags: [academic, attendance, 75%, college, absent, present, assignment, pdf]
resource: app/services/academic_service.py
timestamp: 2026-12-03T07:30:00+05:30
---

# Academic 75% Compliance & Assignment Policy

- **Minimum Statutory Attendance**: **75.0%** overall and per subject. Any subject below `75%` triggers an urgent compliance alert (`Critical Alert <75%`).
- **Recovery Math**: To reach 75% from `a` attended out of `t` total classes, consecutive classes needed = `ceil((0.75 * t - a) / 0.25)` when `a / t < 0.75`.
- **Telegram / WhatsApp Commands**: `/attendance`, `/present <subject>`, `/absent <subject>`, `/assignments`, `/assignment add <Sub> | <Title> | <Due>`, `/submit <id> [marks]`, `/pdf`.
- **Agent Delegation**: Assigned to `academic` agent (`get_college_attendance`, `mark_subject_attendance`, `get_pending_assignments`, `add_college_assignment`). When low attendance or an urgent deadline appears, `academic` collaborates with `planner` to schedule study reminders.

Related: [Profile & Goals](./profile-and-goals.md) | [Multi-Agent Workflows](./multi-agent-workflows.md)

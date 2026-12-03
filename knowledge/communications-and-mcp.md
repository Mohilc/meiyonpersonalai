---
type: runbook
title: Communications, Gmail IMAP & LinkedIn MCP Runbook
description: Live Gmail UTC inbox syncing, SMTP direct send, and honest LinkedIn session status handling.
tags: [gmail, email, imap, smtp, linkedin, li_at, mcp, auth_required]
resource: mcp_servers/gmail_server.py
timestamp: 2026-12-03T07:30:00+05:30
---

# Gmail & LinkedIn MCP Operational Runbook

- **Gmail Inbox Sync**: Always inspect inbox via live IMAP (`sync_live=True`, `readonly=True`, `12s` timeout) when asked for inbox status; normalize all RFC-2822 & ISO dates to UTC (`+00:00`) so messages sort strictly newest-first.
- **Direct Send vs Reply Staging**: Direct outbound email requests from Mohil call `send_email_message` cleanly after injection check; replies to external incoming messages stage via `stage_incoming_email_reply` (`/approve`).
- **LinkedIn Session Honesty Rule**: Playwright live scrapers inspect `/messaging/` and `/mynetwork/invitation-manager/received/` using `LINKEDIN_LI_AT_COOKIE`. If the cookie expires (`LinkedInAuthError` / redirect loop) or Zapier returns `401`, always report `AUTH_REQUIRED` honestly with refresh steps (`POST /api/communication/linkedin/refresh-session` or `.env` `LINKEDIN_LI_AT_COOKIE`); never fabricate sandbox messages as live data.

Related: [Security & JEV Policy](./security-and-scams.md) | [Multi-Agent Workflows](./multi-agent-workflows.md)

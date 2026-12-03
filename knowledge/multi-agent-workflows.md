---
type: architecture
title: Collaborative 8-Agent Network & Peer Delegation Rules
description: Specialist roles, routing rules, ask_agent_for_help delegation, and Telegram/WhatsApp speed invariants.
tags: [agents, multi-agent, supervisor, delegation, workflow, telegram, whatsapp, speed]
resource: app/services/multi_agent_service.py
timestamp: 2026-12-03T07:30:00+05:30
---

# Collaborative Multi-Agent Architecture

- **Master Router (`supervisor`)**: Evaluates incoming Telegram/WhatsApp requests and routes to the highest-fit specialist (`comms`, `academic`, `career`, `planner`, `research`, `security_rag`, `perception`).
- **Peer-to-Peer Collaboration (`ask_agent_for_help`)**: Any specialist can call another agent mid-workflow with circular-loop (`call_stack`) and depth (`max_depth=3`, `max_handoffs=4`) protection, persisted to SQLite (`agent_handoffs`).
- **Telegram & WhatsApp Speed Invariants**: Headless backend mode (zero Web UI static assets), non-blocking typing feedback, pooled keep-alive Telegram HTTP client, concurrent update processing, no duplicate pre-LLM network sweeps when the agent handles tool calls directly, and compact specialist system prompts.

Related: [OKF Index](./index.md) | [Communications Runbook](./communications-and-mcp.md) | [Security & JEV Policy](./security-and-scams.md)

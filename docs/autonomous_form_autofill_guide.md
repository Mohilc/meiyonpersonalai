# 📝 Autonomous Link & Form Autofill Engine

Meiyon includes an autonomous **Link & Form Autofill Engine** designed to instantly parse, map, and autofill online job applications, Google Forms, academic submissions, and corporate ATS portals (Greenhouse, Lever, Workday, Ashby) with 100% factual fidelity to Mohil's verified profile and master resume.

---

## 1. How It Works

```mermaid
flowchart TD
    subgraph InputStage ["1. Link Ingestion & Analysis"]
        Link["Target Form URL\n(Greenhouse, Lever, Google Forms, Web)"] --> Detector["app/services/autofill/\nform_detector.py"]
        Detector --> Schema["Interactive Field Extraction\n(Inputs, Textareas, Selects)"]
    end

    subgraph MappingStage ["2. Profile & AI Synthesis"]
        Schema --> Filler["app/services/autofill/\nform_filler.py"]
        Profile[("Verified Profile & Master Resume\n(Name, College, Degree, Projects)")] --> Filler
        LLM["AI Essay Synthesizer\n(Drone CV, FastAPI, ML Context)"] --> Filler
        Filler --> MappedFields["Mapped Fields JSON\n(Contact, Education, Links, Answers)"]
    end

    subgraph DeliveryStage ["3. 1-Click Execution & Safety Gate"]
        MappedFields --> Bookmarklet["1-Click JavaScript Bookmarklet\n(Instant DOM Injection)"]
        MappedFields --> Playwright["Playwright Headless Script\n(Background filling + Screenshot)"]
        MappedFields --> Bot["Telegram / WhatsApp Bot\n(/autofill <url>)"]
        Bookmarklet --> Review{"Human Review Gate"}
        Playwright --> Review
        Review -- "Approved" --> Submit["Submitted with 100% Accuracy"]
    end
```

---

## 2. Core Capabilities

1. **⚡ Universal Platform Support**:
   - **Greenhouse** (`boards.greenhouse.io`, `job-boards.greenhouse.io`)
   - **Lever** (`jobs.lever.co`)
   - **Google Forms** (`docs.google.com/forms`, `forms.gle`)
   - **Ashby** (`jobs.ashbyhq.com`)
   - **Workday** (`*.myworkdayjobs.com`)
   - **Generic HTML5 `<form>` pages**

2. **🎯 Factual Grounding**:
   - Personal details, academic standing at *Mar Baselios Christian College of Engineering & Technology*, expected graduation (*2027*), and verified social links (*LinkedIn*, *GitHub*) are retrieved straight from the local SQLite database.

3. **🤖 Intelligent Essay Generation**:
   - For custom application essays (e.g., *"Why do you want to join our team?"*, *"Describe a challenging technical project you built"*), Meiyon dynamically synthesizes authentic answers highlighting Mohil's real achievements:
     - Real-time YOLO aerial object detection with TensorRT FP16 quantization (45+ FPS on edge hardware)
     - Meiyon autonomous executive AI manager (FastAPI, SQLite WAL, multi-agent orchestration)

4. **🛡️ SSRF-Safe & XSS-Hardened Browser Execution**:
   - Enforces external HTTP/HTTPS SSRF validation (blocking `127.0.0.1`, private RFC1918 LANs, cloud metadata `169.254.169.254`, `file://`, and NAT64-wrapped internal IPs).
   - Sanitizes untrusted webpage labels against prompt injections.
   - Serializes bookmarklets via safe JSON encoding (`<`/`>`/`&` escaped) with React/Vue native property setters supporting inputs, selects, checkboxes, and radio buttons in `< 1ms`.

5. **📱 Mobile Bot & Dashboard Controls**:
   - Send `/autofill <url>` in Telegram/WhatsApp or paste a link in the **Resume & Applications** Web Dashboard tab.

---

## 3. REST API Reference

| Method | Endpoint | Description |
| :--- | :--- | :--- |
| `POST` | `/api/autofill/parse` | Inspects a validated form URL or raw HTML and returns sanitized fields |
| `POST` | `/api/autofill/fill` | End-to-end: parses form, matches profile/custom notes, generates safe bookmarklet & Playwright script |
| `POST` | `/api/autofill/execute` | Executes SSRF-guarded headless Playwright browser to populate live page and capture screenshot |
| `GET` | `/api/autofill/history` | Lists recent autofill runs, coverage %, and flagged security warnings |
| `GET` | `/api/autofill/supported-platforms` | Returns list of recognized ATS portals and supported field categories |

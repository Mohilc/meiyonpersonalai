"""Hybrid OKF + RAG + JEV (Open Knowledge Format + Retrieval-Augmented Generation + Joint Evidence Verification).

Combines:
1. Canonical OKF Layer (`app/services/okf_service.py` + `knowledge/*.md`): deterministic, versioned
   Markdown + YAML-frontmatter + link-graph knowledge with zero chunking distortion on policies & profile.
2. Multi-Source Hybrid Retrieval (Reciprocal Rank Fusion over 128-dim cosine vectors + BM25-weighted keyword overlap)
   across live Gmail Inbox, LinkedIn interactions, learned memories, tasks/reminders, jobs, and Verification pgvector.
3. Joint Evidence Verification (JEV): 3-axis joint scoring across OKF+RAG grounding, Verification RAG / injection
   security checks, and optional live Web/DNS verification so agents never hallucinate or trust spoofed messages.
"""
import logging
import math
import os
import re
from pathlib import Path
from typing import Any, Dict, List, Optional, Tuple

from app.config import settings
from app.database import get_db_connection
from app.services import audit_service, communication_service, learning_service, okf_service
from app.services.verification_rag import vector_index, verifier

logger = logging.getLogger(__name__)

_CORPUS_CACHE: Dict[Tuple[Any, ...], List[Dict[str, Any]]] = {}

_EMBED_DIM = 128
_STOPWORDS = frozenset({
    "the", "is", "at", "which", "on", "a", "an", "and", "or", "for", "to", "of", "in", "by",
    "with", "me", "my", "i", "you", "your", "it", "this", "that", "from", "are", "was", "be",
    "have", "has", "do", "does", "can", "please", "check", "show", "get", "tell", "about",
})


def _fnv1a(data: bytes) -> int:
    h = 0xCBF29CE484222325
    for b in data:
        h ^= b
        h = (h * 0x100000001B3) & 0xFFFFFFFFFFFFFFFF
    return h


def _tokenize_terms(text: str) -> List[str]:
    return [
        t for t in re.split(r"[^a-z0-9]+", (text or "").strip().lower())
        if len(t) >= 2 and t not in _STOPWORDS
    ]


def _embed_128(text: str) -> List[float]:
    """Fast normalized 128-dim feature-hashed vector over word unigrams + char trigrams."""
    vec = [0.0] * _EMBED_DIM
    tokens = [t for t in re.split(r"[^a-z0-9]+", (text or "").strip().lower()) if t]
    for tok in tokens:
        h = _fnv1a(tok.encode("utf-8"))
        vec[h % _EMBED_DIM] += 2.0 if ((h >> 8) & 1) == 0 else -2.0
        if len(tok) >= 3:
            for i in range(len(tok) - 2):
                th = _fnv1a(tok[i : i + 3].encode("utf-8"))
                vec[th % _EMBED_DIM] += 1.0 if ((th >> 8) & 1) == 0 else -1.0
    norm = math.sqrt(sum(v * v for v in vec))
    return [v / norm for v in vec] if norm > 0.0 else vec


def _cosine(a: List[float], b: List[float]) -> float:
    return sum(x * y for x, y in zip(a, b))


def _lexical_overlap_score(query_terms: List[str], doc_text: str) -> float:
    if not query_terms:
        return 0.0
    doc_low = (doc_text or "").lower()
    doc_terms = set(_tokenize_terms(doc_text))
    matched_weight = 0.0
    total_weight = 0.0
    for q in query_terms:
        w = 1.0 + 0.1 * min(len(q), 10)
        total_weight += w
        if q in doc_terms or q in doc_low:
            matched_weight += w
    return round(matched_weight / total_weight, 4) if total_weight > 0 else 0.0


def _db_version_stamp() -> Tuple[str, int, int]:
    """Returns SQLite main + WAL nanosecond mtime stamp so cached corpus never goes stale on DB writes."""
    db_path = str(settings.DB_PATH)
    try:
        main_ns = os.stat(db_path).st_mtime_ns
    except OSError:
        main_ns = 0
    try:
        wal_ns = os.stat(db_path + "-wal").st_mtime_ns
    except OSError:
        wal_ns = 0
    return (db_path, main_ns, wal_ns)


def collect_rag_corpus(
    include_inbox: bool = True,
    include_linkedin: bool = True,
    include_memories: bool = True,
    include_tasks_reminders: bool = True,
    include_jobs: bool = True,
    limit_per_source: int = 12,
) -> List[Dict[str, Any]]:
    """Collects unified retrieval documents across all sources (cached tightly by DB mtime)."""
    cache_key = (
        *_db_version_stamp(),
        include_inbox,
        include_linkedin,
        include_memories,
        include_tasks_reminders,
        include_jobs,
        limit_per_source,
    )
    cached = _CORPUS_CACHE.get(cache_key)
    if cached is not None:
        return [dict(d) for d in cached]

    docs: List[Dict[str, Any]] = []

    if include_inbox:
        try:
            emails = communication_service.list_email_messages(limit=limit_per_source)
            for em in emails:
                text = f"Email from {em.sender} | Subject: {em.subject} | Intent: {em.detected_intent.value} | Risk: {em.phishing_risk.value}\n{em.body[:800]}"
                docs.append({
                    "source_type": "email",
                    "id": em.id,
                    "title": f"{em.subject} (from {em.sender})",
                    "snippet": em.body[:280].replace("\n", " ").strip(),
                    "full_text": text,
                    "metadata": {
                        "sender": em.sender,
                        "received_at": em.received_at,
                        "phishing_risk": em.phishing_risk.value,
                        "phishing_flags": em.phishing_flags,
                        "external_id": em.external_id,
                    },
                })
        except Exception as e:
            logger.debug("RAG email corpus skip: %s", str(e))

    conn = get_db_connection()
    try:
        if include_linkedin:
            try:
                rows = conn.execute(
                    "SELECT * FROM linkedin_interactions ORDER BY created_at DESC LIMIT ?;",
                    (limit_per_source,),
                ).fetchall()
                for r in rows:
                    text = f"LinkedIn {r['interaction_type']} from {r['sender_name']} ({r['sender_title'] or ''} @ {r['company'] or ''}): {r['content']}"
                    docs.append({
                        "source_type": "linkedin",
                        "id": r["id"],
                        "title": f"LinkedIn {r['interaction_type']}: {r['sender_name']}",
                        "snippet": (r["content"] or "")[:260],
                        "full_text": text,
                        "metadata": {"company": r["company"] or "", "profile_url": r["profile_url"] or ""},
                    })
            except Exception:
                pass

        if include_tasks_reminders:
            try:
                t_rows = conn.execute(
                    "SELECT id, title, description, priority, status, due_date FROM tasks WHERE status != 'COMPLETED' ORDER BY created_at DESC LIMIT ?;",
                    (limit_per_source,),
                ).fetchall()
                for t in t_rows:
                    text = f"Task [{t['priority']} | {t['status']}]: {t['title']} — {t['description'] or ''} (Due: {t['due_date'] or 'unset'})"
                    docs.append({
                        "source_type": "task",
                        "id": t["id"],
                        "title": f"Task: {t['title']}",
                        "snippet": text[:240],
                        "full_text": text,
                        "metadata": {"priority": t["priority"], "status": t["status"]},
                    })
            except Exception:
                pass

            try:
                r_rows = conn.execute(
                    "SELECT id, delivery_message, remind_at, status FROM reminders ORDER BY remind_at DESC LIMIT ?;",
                    (limit_per_source,),
                ).fetchall()
                for rem in r_rows:
                    text = f"Reminder [{rem['status']}]: {rem['delivery_message']} at {rem['remind_at']}"
                    docs.append({
                        "source_type": "reminder",
                        "id": rem["id"],
                        "title": f"Reminder: {rem['delivery_message']}",
                        "snippet": text[:240],
                        "full_text": text,
                        "metadata": {"remind_at": rem["remind_at"], "status": rem["status"]},
                    })
            except Exception:
                pass

        if include_jobs:
            try:
                j_rows = conn.execute(
                    "SELECT id, title, company, source_url, verification_status, scam_risk_score, fraud_flags FROM jobs ORDER BY created_at DESC LIMIT ?;",
                    (limit_per_source,),
                ).fetchall()
                for j in j_rows:
                    text = f"Job: {j['title']} at {j['company']} | Status: {j['verification_status']} | URL: {j['source_url']} | Flags: {j['fraud_flags']}"
                    docs.append({
                        "source_type": "job",
                        "id": j["id"],
                        "title": f"{j['title']} @ {j['company']}",
                        "snippet": text[:260],
                        "full_text": text,
                        "metadata": {"company": j["company"], "verification_status": j["verification_status"]},
                    })
            except Exception:
                pass
    finally:
        conn.close()

    if include_memories:
        try:
            for mem in learning_service.get_clean_active_memories(limit=limit_per_source):
                text = f"Remembered [{mem.category.value}] ({mem.key}): {mem.content}"
                docs.append({
                    "source_type": "memory",
                    "id": mem.id,
                    "title": f"Memory: {mem.key}",
                    "snippet": mem.content[:240],
                    "full_text": text,
                    "metadata": {"category": mem.category.value, "confidence": mem.confidence_score},
                })
        except Exception:
            pass

    if len(_CORPUS_CACHE) >= 8:
        _CORPUS_CACHE.clear()
    _CORPUS_CACHE[cache_key] = docs
    return [dict(d) for d in docs]


def retrieve_rag_context(
    query: str,
    top_k: int = 6,
    source_filter: Optional[List[str]] = None,
    min_score: float = 0.05,
) -> List[Dict[str, Any]]:
    """
    Hybrid Dense-Vector + Sparse-Lexical Retriever ranked with Reciprocal Rank Fusion (RRF),
    also incorporating Verification RAG pgvector/local trust documents.
    """
    clean_q = (query or "").strip()
    if not clean_q:
        return []

    corpus = collect_rag_corpus()
    if source_filter:
        allowed = {s.lower() for s in source_filter}
        corpus = [d for d in corpus if d["source_type"].lower() in allowed]

    # Incorporate Verification RAG hits cleanly if not excluded
    if not source_filter or "verification_rag" in {s.lower() for s in source_filter}:
        try:
            for vr in vector_index.query_verification_index(clean_q, top_k=4, match_threshold=0.20):
                txt = vr.get("text", "")
                corpus.append({
                    "source_type": "verification_rag",
                    "id": vr.get("doc_id", "vr"),
                    "title": f"Verification RAG [{vr.get('category', 'ALLOWLIST')}]",
                    "snippet": txt[:250],
                    "full_text": txt,
                    "metadata": vr.get("metadata", {}),
                })
        except Exception:
            pass

    if not corpus:
        return []

    q_vec = _embed_128(clean_q)
    q_terms = _tokenize_terms(clean_q)

    scored: List[Dict[str, Any]] = []
    for doc in corpus:
        full_txt = doc["full_text"]
        vec_sim = max(0.0, _cosine(q_vec, _embed_128(full_txt)))
        lex_sim = _lexical_overlap_score(q_terms, full_txt)
        doc_copy = dict(doc)
        doc_copy["vector_sim"] = round(vec_sim, 4)
        doc_copy["lexical_overlap"] = round(lex_sim, 4)
        scored.append(doc_copy)

    # Reciprocal Rank Fusion across vector ranking and lexical overlap ranking
    by_vec = sorted(range(len(scored)), key=lambda i: scored[i]["vector_sim"], reverse=True)
    by_lex = sorted(range(len(scored)), key=lambda i: scored[i]["lexical_overlap"], reverse=True)
    vec_rank = {idx: rank + 1 for rank, idx in enumerate(by_vec)}
    lex_rank = {idx: rank + 1 for rank, idx in enumerate(by_lex)}

    max_possible_rrf = 2.0 / 61.0
    results: List[Dict[str, Any]] = []
    for i, item in enumerate(scored):
        rrf_raw = (1.0 / (60.0 + vec_rank[i])) + (1.0 / (60.0 + lex_rank[i]))
        # Combine normalized RRF with direct similarity floor so irrelevant chunks filter out
        direct_signal = 0.55 * item["lexical_overlap"] + 0.45 * item["vector_sim"]
        if direct_signal < min_score:
            continue
        item["rrf_score"] = round(min(1.0, (rrf_raw / max_possible_rrf) * 0.65 + direct_signal * 0.35), 4)
        item.pop("full_text", None)
        results.append(item)

    results.sort(key=lambda d: d["rrf_score"], reverse=True)
    return results[:top_k]


def _extract_email_or_domain(text: str) -> Tuple[str, str]:
    email_m = re.search(r"[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,}", text or "")
    sender_email = email_m.group(0).lower() if email_m else ""
    domain = sender_email.split("@")[-1] if sender_email else ""
    if not domain:
        url_m = re.search(r"https?://([A-Za-z0-9.-]+\.[A-Za-z]{2,})", text or "")
        if url_m:
            domain = url_m.group(1).lower().lstrip("www.")
    return sender_email, domain


def retrieve_okf_and_rag(
    query: str,
    top_k: int = 5,
    okf_dir: Optional[Path] = None,
    skip_rag_on_strong_okf: bool = True,
) -> Dict[str, Any]:
    """
    Executes the intelligent OKF + RAG query router:
      - `OKF_PRIMARY`: canonical profile/policy/rule/architecture queries consult Git-native OKF Markdown + link graph first
      - `RAG_PRIMARY`: live Inbox/LinkedIn/scam/reminder queries prioritize Hybrid RRF retrieval
      - `HYBRID_OKF_RAG`: merges canonical OKF concepts (1-hop linked) with live multi-source RAG citations
    """
    clean_q = (query or "").strip()
    okf_res = okf_service.query_okf_bundle(
        clean_q,
        top_k=min(max(1, top_k), 3),
        include_linked=True,
        okf_dir=okf_dir,
    )
    route = okf_res["route"]
    okf_matches = okf_res.get("matches", [])
    top_okf_score = okf_matches[0]["okf_score"] if okf_matches else 0.0

    if skip_rag_on_strong_okf and route == "OKF_PRIMARY" and top_okf_score >= 0.35:
        rag_hits: List[Dict[str, Any]] = []
    else:
        rag_hits = retrieve_rag_context(clean_q, top_k=top_k, min_score=0.05)

    return {
        "knowledge_route": route,
        "okf_matches": okf_matches,
        "okf_linked_concepts": okf_res.get("linked_concepts", []),
        "rag_citations": rag_hits,
    }


def joint_evidence_verify(
    query: str,
    sender_email: Optional[str] = None,
    domain: Optional[str] = None,
    message_text: Optional[str] = None,
    verify_external: bool = False,
    top_k: int = 5,
    okf_dir: Optional[Path] = None,
) -> Dict[str, Any]:
    """
    Executes 3-Axis Joint Evidence Verification (JEV) over OKF + Hybrid RAG retrieval:
      Axis 1: Canonical OKF Markdown knowledge + Multi-source Hybrid RAG citations (Inbox + LinkedIn + Memories + Tasks + Verification pgvector)
      Axis 2: Verification RAG allowlist/scam check + Prompt-Injection sanitizer
      Axis 3: Optional Live Google/DNS Company Cross-Verification (`verify_external=True`)
    """
    clean_q = (query or "").strip()
    routed_bundle = retrieve_okf_and_rag(
        clean_q,
        top_k=top_k,
        okf_dir=okf_dir,
        skip_rag_on_strong_okf=False,
    )
    retrieved = routed_bundle["rag_citations"]
    okf_matches = routed_bundle["okf_matches"]
    okf_linked = routed_bundle["okf_linked_concepts"]
    knowledge_route = routed_bundle["knowledge_route"]

    inferred_email, inferred_domain = _extract_email_or_domain(f"{clean_q} {message_text or ''}")
    target_email = (sender_email or inferred_email).strip()
    target_domain = (domain or inferred_domain).strip()

    # Axis 1: OKF Canonical Grounding + Hybrid RAG confidence
    okf_grounding = round(max((m["okf_score"] for m in okf_matches), default=0.0), 4)
    live_rag_grounding = round(max((r["rrf_score"] for r in retrieved), default=0.0), 4)
    rag_grounding = max(live_rag_grounding, round(okf_grounding * 0.92, 4))

    # Axis 2: Security sanitization & Verification RAG trust score
    risk_flags: List[str] = []
    trust_signals: List[str] = []
    sec_score = 0.65

    raw_to_scan = (message_text or clean_q).strip()
    if raw_to_scan:
        _, inj_flags = communication_service.sanitize_untrusted_content(raw_to_scan)
        if inj_flags:
            risk_flags.extend(inj_flags)
            sec_score = min(sec_score, 0.15)

    if target_email or target_domain or message_text:
        v_res = verifier.verify_sender_context(
            sender_email=target_email or f"unknown@{target_domain or 'unknown'}",
            domain=target_domain or None,
            message_text=raw_to_scan,
        )
        trust_signals.extend(v_res.get("domain_trust_signals", []))
        risk_flags.extend(v_res.get("risk_flags", []))
        v_conf = float(v_res.get("confidence_score", 0.5))
        if v_res.get("risk_flags"):
            sec_score = min(sec_score, v_conf)
        elif v_res.get("matched_entities"):
            sec_score = max(sec_score, v_conf)

    # Flag risky emails found in retrieved inbox citations too
    for hit in retrieved:
        if hit["source_type"] == "email":
            em_risk = hit.get("metadata", {}).get("phishing_risk", "LOW")
            if em_risk in ("HIGH", "MEDIUM"):
                risk_flags.append(f"Retrieved email flagged {em_risk}: {hit['title']}")
                sec_score = min(sec_score, 0.25 if em_risk == "HIGH" else 0.45)

    # Axis 3: Live external web/DNS verification when requested or company domain verification asked
    ext_report: Optional[Dict[str, Any]] = None
    ext_score = 0.5
    if verify_external and (target_domain or clean_q):
        try:
            from app.services import search_service

            rep = search_service.verify_company_details(clean_q[:80], website_or_email=target_email or target_domain or None)
            ext_report = rep
            verdict_ext = rep.get("verdict", "")
            if verdict_ext in ("VERIFIED", "LIKELY_LEGIT"):
                ext_score = 0.90
                trust_signals.append(f"Live Google/DNS verification verdict: {verdict_ext}")
            elif verdict_ext in ("SUSPICIOUS", "HIGH_RISK_SCAM"):
                ext_score = 0.15
                risk_flags.append(f"Live company verification flagged: {verdict_ext}")
        except Exception as e:
            logger.debug("JEV external verification note: %s", str(e))

    # Weighted joint verification score
    if ext_report is not None:
        jev_score = round(0.40 * rag_grounding + 0.35 * sec_score + 0.25 * ext_score, 4)
    else:
        jev_score = round(0.55 * rag_grounding + 0.45 * sec_score, 4)

    dedup_flags = list(dict.fromkeys(risk_flags))
    if dedup_flags and sec_score <= 0.30:
        jev_score = min(jev_score, 0.30)
        jev_verdict = "SUSPICIOUS_OR_RISK"
    elif jev_score >= 0.72 and (retrieved or okf_matches or trust_signals):
        jev_verdict = "VERIFIED"
    elif jev_score >= 0.45 and (retrieved or okf_matches):
        jev_verdict = "GROUNDED_HIGH"
    elif retrieved or okf_matches or trust_signals:
        jev_verdict = "CAUTIOUS_UNVERIFIED"
    else:
        jev_verdict = "NO_EVIDENCE"

    audit_service.log_audit(
        action_type="RAG_JEV_EVALUATION",
        target_entity="rag_jev",
        details={
            "verdict": jev_verdict,
            "jev_score": jev_score,
            "route": knowledge_route,
            "okf_hits": len(okf_matches),
            "hits": len(retrieved),
            "flags": len(dedup_flags),
        },
        status="SUCCESS",
    )

    return {
        "query": clean_q,
        "knowledge_route": knowledge_route,
        "jev_verdict": jev_verdict,
        "jev_score": jev_score,
        "okf_grounding_score": okf_grounding,
        "rag_grounding_score": rag_grounding,
        "security_trust_score": round(sec_score, 4),
        "okf_matches": okf_matches,
        "okf_linked_concepts": okf_linked,
        "citations": retrieved,
        "trust_signals": list(dict.fromkeys(trust_signals)),
        "risk_flags": dedup_flags,
        "external_verification": ext_report,
    }


def evaluate_email_with_jev(sender: str, subject: str, body: str) -> Dict[str, Any]:
    """Quickly evaluates an inbox email via Joint Evidence Verification (domain + phishing + injection)."""
    return joint_evidence_verify(
        query=f"{sender} {subject}",
        sender_email=sender,
        message_text=f"{subject}\n{body[:600]}",
        verify_external=False,
        top_k=3,
    )


def format_rag_jev_context(query: str, max_docs: int = 5) -> str:
    """Formats concise OKF + Hybrid RAG + JEV retrieved evidence for automatic agent prompt grounding."""
    fast_bundle = retrieve_okf_and_rag(query, top_k=max_docs, skip_rag_on_strong_okf=True)
    if (
        fast_bundle["knowledge_route"] == "OKF_PRIMARY"
        and fast_bundle["okf_matches"]
        and not fast_bundle["rag_citations"]
    ):
        lines = ["=== CANONICAL OKF KNOWLEDGE (route=OKF_PRIMARY) ==="]
        for idx, m in enumerate(fast_bundle["okf_matches"][:3], 1):
            lines.append(f"{idx}. [OKF/{m['type'].upper()} | score={m['okf_score']}] {m['title']} ({m['rel_path']}): {m['excerpt'][:200]}")
        for lc in fast_bundle["okf_linked_concepts"][:2]:
            lines.append(f"Linked -> [{lc['type']}] {lc['title']} ({lc['rel_path']}): {lc['excerpt'][:110]}")
        return "\n".join(lines)

    res = joint_evidence_verify(query=query, top_k=max_docs, verify_external=False)
    okf_hits = res.get("okf_matches", [])
    citations = res.get("citations", [])
    if not okf_hits and not citations and not res.get("risk_flags"):
        return ""

    lines: List[str] = []
    if okf_hits:
        lines.append(f"=== OKF CANONICAL KNOWLEDGE (route={res.get('knowledge_route')}) ===")
        for idx, m in enumerate(okf_hits[:2], 1):
            lines.append(f"{idx}. [OKF/{m['type'].upper()} | score={m['okf_score']}] {m['title']}: {m['excerpt'][:160]}")
    if citations or res.get("risk_flags"):
        lines.append(f"=== HYBRID RAG + JEV EVIDENCE (verdict={res['jev_verdict']}, score={res['jev_score']}) ===")
        for idx, c in enumerate(citations[:max_docs], 1):
            lines.append(f"{idx}. [{c['source_type'].upper()} | rrf={c['rrf_score']}] {c['title']}: {c['snippet'][:180]}")
        if res.get("risk_flags"):
            lines.append(f"JEV Risk Alerts: {'; '.join(res['risk_flags'][:3])}")
    return "\n".join(lines)

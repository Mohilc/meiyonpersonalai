"""Open Knowledge Format (OKF) Deterministic Knowledge Bundle Engine.

Implements Google Cloud's Open Knowledge Format (OKF v0.1+) pattern for AI agents:
- Curated, Git-native plain Markdown concepts with structured YAML frontmatter (`type`, `title`, `description`, `tags`, `resource`, `timestamp`)
- Explicit Markdown link-graph traversal (`1-hop` connected concepts) so agents resolve exact rules without chunk loss
- Intelligent OKF vs RAG routing (`OKF_PRIMARY`, `RAG_PRIMARY`, `HYBRID_OKF_RAG`)
- Directory-mtime caching for <0.1ms deterministic reads on Telegram & WhatsApp
"""
import logging
import os
import re
from datetime import datetime, timezone
from pathlib import Path
from typing import Any, Dict, List, Optional, Tuple

from app.config import BASE_DIR
from app.services import audit_service, communication_service

logger = logging.getLogger(__name__)

DEFAULT_OKF_DIR = BASE_DIR / "knowledge"
_OKF_CACHE: Dict[Tuple[Any, ...], Dict[str, Dict[str, Any]]] = {}

_STOPWORDS = frozenset({
    "the", "is", "at", "which", "on", "a", "an", "and", "or", "for", "to", "of", "in",
    "by", "with", "me", "my", "how", "what", "when", "why", "do", "does", "can", "are",
    "you", "your", "tell", "about", "get", "show", "check", "rule", "rules",
})


def get_okf_root(okf_dir: Optional[Path] = None) -> Path:
    return Path(okf_dir) if okf_dir is not None else DEFAULT_OKF_DIR


def _tokenize(text: str) -> List[str]:
    return [
        t for t in re.split(r"[^a-z0-9%]+", (text or "").lower())
        if len(t) >= 2 and t not in _STOPWORDS
    ]


def _parse_frontmatter(raw: str) -> Tuple[Dict[str, Any], str]:
    """Parses lightweight YAML frontmatter cleanly without external YAML failure modes."""
    text = raw.lstrip("\ufeff")
    if not text.startswith("---"):
        return {}, text

    lines = text.splitlines()
    end_idx = None
    for idx in range(1, len(lines)):
        if lines[idx].strip() == "---":
            end_idx = idx
            break
    if end_idx is None:
        return {}, text

    meta: Dict[str, Any] = {}
    cur_list_key: Optional[str] = None
    for line in lines[1:end_idx]:
        stripped = line.strip()
        if not stripped or stripped.startswith("#"):
            continue
        if stripped.startswith("- ") and cur_list_key:
            meta.setdefault(cur_list_key, []).append(stripped[2:].strip().strip("\"'"))
            continue
        cur_list_key = None
        if ":" not in line:
            continue
        k, v = line.split(":", 1)
        key = k.strip().lower()
        val = v.strip()
        if not val:
            meta[key] = []
            cur_list_key = key
        elif val.startswith("[") and val.endswith("]"):
            items = [x.strip().strip("\"'") for x in val[1:-1].split(",") if x.strip()]
            meta[key] = items
        else:
            meta[key] = val.strip("\"'")

    body = "\n".join(lines[end_idx + 1 :]).strip()
    return meta, body


def _extract_markdown_links(body: str, file_path: Path, root: Path) -> List[str]:
    """Extracts canonical relative OKF `.md` targets inside `root` for deterministic graph traversal."""
    root_resolved = root.resolve()
    linked: List[str] = []
    for match in re.finditer(r"\[[^\]]+\]\(([^)]+)\)", body or ""):
        raw_target = match.group(1).strip().split("#", 1)[0]
        if not raw_target or raw_target.startswith(("http://", "https://", "mailto:")):
            continue
        if not raw_target.lower().endswith(".md"):
            continue
        try:
            resolved = (file_path.parent / raw_target).resolve()
            rel = resolved.relative_to(root_resolved).as_posix()
            if resolved.exists() and rel not in linked:
                linked.append(rel)
        except Exception:
            continue
    return linked


def load_okf_bundle(okf_dir: Optional[Path] = None) -> Dict[str, Dict[str, Any]]:
    """Loads and mtime-caches all OKF Markdown concept files from `okf_dir`."""
    root = get_okf_root(okf_dir)
    if not root.exists():
        return {}

    md_files = sorted(p for p in root.rglob("*.md") if p.is_file())
    stamp = tuple((str(p.relative_to(root).as_posix()), p.stat().st_mtime_ns) for p in md_files)
    cache_key = (str(root.resolve()), stamp)
    if cache_key in _OKF_CACHE:
        return _OKF_CACHE[cache_key]

    bundle: Dict[str, Dict[str, Any]] = {}
    for p in md_files:
        rel = p.relative_to(root).as_posix()
        try:
            raw = p.read_text(encoding="utf-8", errors="replace")
        except Exception as e:
            logger.debug("OKF read skip %s: %s", rel, str(e))
            continue

        meta, body = _parse_frontmatter(raw)
        if not meta.get("type"):
            meta["type"] = "index" if p.name.lower() == "index.md" else ("log" if p.name.lower() == "log.md" else "concept")
        tags = meta.get("tags", [])
        if isinstance(tags, str):
            tags = [t.strip() for t in tags.split(",") if t.strip()]

        links = _extract_markdown_links(body, p, root)
        bundle[rel] = {
            "rel_path": rel,
            "type": str(meta.get("type", "concept")),
            "title": str(meta.get("title") or p.stem.replace("-", " ").title()),
            "description": str(meta.get("description") or ""),
            "resource": str(meta.get("resource") or ""),
            "tags": [str(t).lower() for t in tags],
            "timestamp": str(meta.get("timestamp") or ""),
            "links": links,
            "body": body,
        }

    if len(_OKF_CACHE) >= 8:
        _OKF_CACHE.clear()
    _OKF_CACHE[cache_key] = bundle
    return bundle


def classify_knowledge_route(query: str) -> str:
    """
    Hybrid OKF + RAG router:
    - `OKF_PRIMARY`: canonical specs, policies, formulas, profile facts, SOPs, system runbooks
    - `RAG_PRIMARY`: live inbox emails, LinkedIn activity, tasks/reminders, external web/scam checks
    - `HYBRID_OKF_RAG`: general or cross-cutting queries needing both deterministic + probabilistic memory
    """
    low = (query or "").strip().lower()
    if not low:
        return "HYBRID_OKF_RAG"

    okf_signals = (
        "policy", "formula", "minimum attendance", "75%", "hitl", "runbook", "invariant",
        "degree", "college name", "mbccet", "graduation", "architecture", "roster",
        "how many agents", "okf", "canonical", "allowlist", "ats domain", "scam rule",
        "jev threshold", "skills", "profile summary",
    )
    rag_signals = (
        "inbox", "unread", "gmail", "latest email", "recent email", "who emailed",
        "linkedin message", "invitation", "reminder", "task", "due", "job",
        "recruiter sent", "this email", "message from", "@", "today's", "yesterday",
    )
    has_okf = any(k in low for k in okf_signals)
    has_rag = any(k in low for k in rag_signals)
    if has_okf and not has_rag:
        return "OKF_PRIMARY"
    if has_rag and not has_okf:
        return "RAG_PRIMARY"
    return "HYBRID_OKF_RAG"


def _score_okf_doc(query_terms: List[str], raw_query_low: str, doc: Dict[str, Any]) -> float:
    if not query_terms:
        return 0.0

    # Downweight meta index/log files unless explicitly requested
    doc_type = doc["type"].lower()
    if doc_type in ("index", "log") and doc_type not in raw_query_low:
        base_penalty = 0.35
    else:
        base_penalty = 1.0

    title_low = doc["title"].lower()
    desc_low = doc["description"].lower()
    body_low = doc["body"].lower()
    tags_set = set(doc["tags"])
    rel_low = doc["rel_path"].lower()

    weighted_hits = 0.0
    max_possible = 0.0
    for term in query_terms:
        term_weight = 1.0 + 0.08 * min(len(term), 10)
        max_possible += term_weight * 3.0
        pts = 0.0
        if term in tags_set or term in rel_low:
            pts += 3.0
        if term in title_low:
            pts += 2.6
        if term in desc_low:
            pts += 1.6
        if term in body_low:
            pts += 1.0
        weighted_hits += term_weight * min(3.0, pts)

    score = (weighted_hits / max_possible) * base_penalty if max_possible > 0 else 0.0
    return round(min(1.0, score * 1.45), 4)


def query_okf_bundle(
    query: str,
    top_k: int = 3,
    include_linked: bool = True,
    min_score: float = 0.14,
    okf_dir: Optional[Path] = None,
) -> Dict[str, Any]:
    """
    Queries the curated OKF bundle deterministically by YAML metadata, tags, and content,
    and optionally expands 1-hop explicit Markdown graph links (`links`) on top matches.
    """
    bundle = load_okf_bundle(okf_dir=okf_dir)
    clean_q = (query or "").strip()
    route = classify_knowledge_route(clean_q)
    if not bundle or not clean_q:
        return {"route": route, "total_concepts": len(bundle), "matches": [], "linked_concepts": []}

    q_terms = _tokenize(clean_q)
    q_low = clean_q.lower()
    scored: List[Dict[str, Any]] = []
    for doc in bundle.values():
        sc = _score_okf_doc(q_terms, q_low, doc)
        if sc >= min_score:
            scored.append({
                "rel_path": doc["rel_path"],
                "type": doc["type"],
                "title": doc["title"],
                "description": doc["description"],
                "tags": doc["tags"],
                "resource": doc["resource"],
                "links": doc["links"],
                "okf_score": sc,
                "excerpt": doc["body"][:500].strip(),
            })

    scored.sort(key=lambda d: d["okf_score"], reverse=True)
    top_matches = scored[:top_k]

    linked_concepts: List[Dict[str, Any]] = []
    if include_linked and top_matches:
        seen_paths = {m["rel_path"] for m in top_matches}
        for m in top_matches[:2]:
            for link_rel in m["links"]:
                if link_rel in seen_paths or link_rel not in bundle:
                    continue
                target = bundle[link_rel]
                if target["type"].lower() in ("index", "log"):
                    continue
                seen_paths.add(link_rel)
                linked_concepts.append({
                    "rel_path": target["rel_path"],
                    "type": target["type"],
                    "title": target["title"],
                    "linked_from": m["rel_path"],
                    "excerpt": target["body"][:260].strip(),
                })
                if len(linked_concepts) >= 3:
                    break

    return {
        "route": route,
        "total_concepts": len(bundle),
        "matches": top_matches,
        "linked_concepts": linked_concepts,
    }


def promote_concept_to_okf(
    title: str,
    content: str,
    concept_type: str = "rule",
    tags: Optional[List[str]] = None,
    related: Optional[List[str]] = None,
    okf_dir: Optional[Path] = None,
) -> Dict[str, Any]:
    """
    Promotes a curated durable rule or canonical knowledge note into the OKF Markdown bundle,
    enforcing injection sanitization, safe path slugging, index linking, and log recording.
    """
    safe_title, flags_t = communication_service.sanitize_untrusted_content((title or "").strip())
    safe_title = re.sub(r"[\r\n]+", " ", safe_title).strip()
    safe_body, flags_b = communication_service.sanitize_untrusted_content((content or "").strip())
    all_flags = flags_t + flags_b
    if all_flags:
        raise ValueError(f"Blocked potentially unsafe OKF content ({', '.join(all_flags)})")
    if not safe_title or not safe_body:
        raise ValueError("Both non-empty title and content are required for OKF concept promotion.")

    root = get_okf_root(okf_dir)
    # Never dirty workspace knowledge/ during pytest unless root points outside repo knowledge/
    if os.environ.get("PYTEST_CURRENT_TEST") and root.resolve() == (BASE_DIR / "knowledge").resolve():
        raise ValueError("Provide an explicit temporary okf_dir when calling promote_concept_to_okf during pytest.")
    learned_dir = root / "learned"
    learned_dir.mkdir(parents=True, exist_ok=True)

    slug = re.sub(r"[^a-z0-9]+", "-", safe_title.lower()).strip("-")[:48] or "concept"
    file_path = learned_dir / f"{slug}.md"
    now_iso = datetime.now(timezone.utc).isoformat()
    clean_tags = sorted(set([*(tags or []), concept_type.lower(), "okf", "learned"]))
    clean_type = re.sub(r"[^a-z0-9_-]+", "", concept_type.lower()) or "rule"

    rel_links = []
    for ref in (related or ["../index.md"]):
        if str(ref).endswith(".md"):
            rel_links.append(f"[{Path(ref).stem}]({ref})")
    links_line = "\n\nRelated: " + " | ".join(rel_links) if rel_links else ""

    md_text = (
        "---\n"
        f"type: {clean_type}\n"
        f"title: {safe_title}\n"
        f"description: Curated OKF {clean_type} promoted for Meiyon agents.\n"
        f"tags: [{', '.join(clean_tags)}]\n"
        f"timestamp: {now_iso}\n"
        "---\n\n"
        f"# {safe_title}\n\n"
        f"{safe_body}"
        f"{links_line}\n"
    )
    file_path.write_text(md_text, encoding="utf-8")

    rel_from_root = file_path.relative_to(root).as_posix()
    index_path = root / "index.md"
    entry_line = f"- [{safe_title}](./{rel_from_root}) — Promoted OKF `{clean_type}`"
    if index_path.exists():
        existing_idx = index_path.read_text(encoding="utf-8", errors="replace")
        if f"./{rel_from_root}" not in existing_idx:
            index_path.write_text(existing_idx.rstrip() + "\n" + entry_line + "\n", encoding="utf-8")
    else:
        index_path.write_text(
            f"---\ntype: index\ntitle: Meiyon OKF Master Knowledge Index\ntimestamp: {now_iso}\n---\n\n{entry_line}\n",
            encoding="utf-8",
        )

    log_path = root / "log.md"
    log_entry = f"- `{now_iso[:10]}`: Promoted OKF `{clean_type}` -> `{rel_from_root}` ({safe_title})"
    if log_path.exists():
        log_path.write_text(log_path.read_text(encoding="utf-8", errors="replace").rstrip() + "\n" + log_entry + "\n", encoding="utf-8")
    else:
        log_path.write_text(
            f"---\ntype: log\ntitle: Meiyon OKF Curation Log\ntimestamp: {now_iso}\n---\n\n{log_entry}\n",
            encoding="utf-8",
        )

    _OKF_CACHE.clear()
    audit_service.log_audit(
        action_type="OKF_CONCEPT_PROMOTED",
        target_entity=rel_from_root,
        details={"title": safe_title, "type": clean_type, "tags": clean_tags},
        status="SUCCESS",
    )
    return {"status": "PROMOTED", "rel_path": rel_from_root, "title": safe_title, "type": clean_type, "tags": clean_tags}


def get_okf_summary(okf_dir: Optional[Path] = None) -> Dict[str, Any]:
    """Returns structured overview of all OKF bundle nodes and explicit graph links."""
    bundle = load_okf_bundle(okf_dir=okf_dir)
    concepts = [
        {
            "rel_path": d["rel_path"],
            "type": d["type"],
            "title": d["title"],
            "tags": d["tags"],
            "links": d["links"],
        }
        for d in bundle.values()
    ]
    edge_count = sum(len(d["links"]) for d in bundle.values())
    return {
        "status": "ONLINE",
        "total_concepts": len(concepts),
        "graph_edges": edge_count,
        "concepts": concepts,
    }

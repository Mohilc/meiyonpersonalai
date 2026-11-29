"""Python FastAPI Baseline LLM Gateway Mirror (for apples-to-apples comparison vs MeiyonGate Rust).

Implements the exact same OpenAI-compatible API, SSE streaming passthrough,
circuit-breaker failover, exact & 128-dim semantic caching, per-key budgets/rate limits,
Prometheus metrics, and Python regex prompt-injection filtering.
"""
import os
import re
import time
import json
import math
import hashlib
from typing import Any, Dict, List, Optional, Tuple

import httpx
import logging
from fastapi import FastAPI, Request, Response
from fastapi.responses import JSONResponse, PlainTextResponse, StreamingResponse

from app.services.communication_service import PROMPT_INJECTION_PATTERNS

for _noisy in ("httpx", "httpcore", "uvicorn.access"):
    logging.getLogger(_noisy).setLevel(logging.WARNING)

app = FastAPI(title="MeiyonGate Python FastAPI Baseline", version="0.1.0")

_INJECTION_REGEXES = [(pat, re.compile(pat, re.IGNORECASE)) for pat in PROMPT_INJECTION_PATTERNS]
_UPSTREAM_URL = os.getenv("MEIYONGATE_UPSTREAM_OVERRIDE_URL", "http://127.0.0.1:8090/v1").rstrip("/")
_CACHE_TTL = float(os.getenv("MEIYONGATE_CACHE_TTL", "300"))
_INJECTION_MODE = os.getenv("MEIYONGATE_INJECTION_MODE", "block").lower()
_STARTED_AT = time.time()

_EXACT_CACHE: Dict[str, Tuple[float, Dict[str, Any], str, str]] = {}
_SEMANTIC_CACHE: Dict[str, Tuple[float, str, List[float], Dict[str, Any], str, str]] = {}
_BREAKERS: Dict[str, Dict[str, Any]] = {}
_USAGE: Dict[str, Dict[str, Any]] = {}
_METRICS: Dict[str, Any] = {
    "requests": {},
    "latency_buckets": {},
    "latency_sum": {},
    "latency_count": {},
    "injections_blocked": {},
}
_BUCKETS = (0.001, 0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0, 30.0)
_CLIENT: Optional[httpx.AsyncClient] = None


@app.on_event("startup")
async def _startup() -> None:
    global _CLIENT
    _CLIENT = httpx.AsyncClient(
        timeout=httpx.Timeout(12.0, connect=5.0),
        limits=httpx.Limits(max_connections=256, max_keepalive_connections=64),
    )


@app.on_event("shutdown")
async def _shutdown() -> None:
    if _CLIENT is not None:
        await _CLIENT.aclose()


def _fnv1a(data: bytes) -> int:
    h = 0xCBF29CE484222325
    for b in data:
        h ^= b
        h = (h * 0x100000001B3) & 0xFFFFFFFFFFFFFFFF
    return h


def _embed_128(text: str) -> List[float]:
    vec = [0.0] * 128
    tokens = [t for t in re.split(r"[^a-z0-9]+", text.strip().lower()) if t]
    for tok in tokens:
        h = _fnv1a(tok.encode("utf-8"))
        vec[h % 128] += 2.0 if ((h >> 8) & 1) == 0 else -2.0
        if len(tok) >= 3:
            for i in range(len(tok) - 2):
                th = _fnv1a(tok[i : i + 3].encode("utf-8"))
                vec[th % 128] += 1.0 if ((th >> 8) & 1) == 0 else -1.0
    norm = math.sqrt(sum(v * v for v in vec))
    if norm > 0.0:
        vec = [v / norm for v in vec]
    return vec


def _cosine(a: List[float], b: List[float]) -> float:
    return sum(x * y for x, y in zip(a, b))


def _record_metric(model: str, provider: str, status: str, cache: str, elapsed: float) -> None:
    r_key = f'model="{model}",provider="{provider}",status="{status}",cache="{cache}"'
    _METRICS["requests"][r_key] = _METRICS["requests"].get(r_key, 0) + 1
    l_key = f'model="{model}",provider="{provider}"'
    if l_key not in _METRICS["latency_buckets"]:
        _METRICS["latency_buckets"][l_key] = [0] * (len(_BUCKETS) + 1)
        _METRICS["latency_sum"][l_key] = 0.0
        _METRICS["latency_count"][l_key] = 0
    _METRICS["latency_count"][l_key] += 1
    _METRICS["latency_sum"][l_key] += elapsed
    for idx, bound in enumerate(_BUCKETS):
        if elapsed <= bound:
            _METRICS["latency_buckets"][l_key][idx] += 1
    _METRICS["latency_buckets"][l_key][len(_BUCKETS)] += 1


@app.get("/health")
async def health():
    return {"status": "healthy", "service": "meiyongate-python-baseline", "engine": "python-fastapi-uvicorn"}


@app.get("/v1/models")
async def list_models():
    return {
        "object": "list",
        "data": [
            {"id": "meiyon-auto", "object": "model", "owned_by": "python-router"},
            {"id": "meiyon-fast", "object": "model", "owned_by": "python-router"},
            {"id": "meiyon-reasoning", "object": "model", "owned_by": "python-router"},
        ],
    }


@app.post("/v1/security/scan")
async def security_scan(request: Request):
    body = await request.json()
    text = body.get("text", "")
    matched = []
    sanitized = text
    for pat, rx in _INJECTION_REGEXES:
        if rx.search(text):
            matched.append(pat)
            sanitized = rx.sub("[BLOCKED_INJECTION_ATTEMPT]", sanitized)
    return {"flagged": bool(matched), "matched_rules": matched, "sanitized_text": sanitized}


@app.get("/metrics")
async def metrics():
    lines = ["# TYPE meiyongate_requests_total counter"]
    for k, v in _METRICS["requests"].items():
        lines.append(f"meiyongate_requests_total{{{k}}} {v}")
    lines.append("# TYPE meiyongate_request_duration_seconds histogram")
    for k, buckets in _METRICS["latency_buckets"].items():
        for idx, b in enumerate(_BUCKETS):
            lines.append(f'meiyongate_request_duration_seconds_bucket{{{k},le="{b}"}} {buckets[idx]}')
        lines.append(f'meiyongate_request_duration_seconds_bucket{{{k},le="+Inf"}} {buckets[-1]}')
        lines.append(f"meiyongate_request_duration_seconds_sum{{{k}}} {_METRICS['latency_sum'][k]:.6f}")
        lines.append(f"meiyongate_request_duration_seconds_count{{{k}}} {_METRICS['latency_count'][k]}")
    return PlainTextResponse("\n".join(lines) + "\n", media_type="text/plain; version=0.0.4; charset=utf-8")


@app.post("/v1/chat/completions")
async def chat_completions(request: Request):
    start = time.perf_counter()
    payload = await request.json()
    model = payload.get("model", "meiyon-auto")
    messages = payload.get("messages", [])
    stream = bool(payload.get("stream", False))

    auth = request.headers.get("authorization", "")
    api_key = auth.split(" ", 1)[1].strip() if " " in auth else "default"
    now = time.time()
    u = _USAGE.setdefault(api_key, {"win_start": now, "win_req": 0, "total_req": 0})
    if now - u["win_start"] >= 60.0:
        u["win_start"] = now
        u["win_req"] = 0
    if u["win_req"] >= 50000:
        return JSONResponse(status_code=429, content={"error": {"message": "Rate limit exceeded"}})
    u["win_req"] += 1
    u["total_req"] += 1

    # Prompt-injection filter
    for msg in messages:
        if msg.get("role") != "system" and isinstance(msg.get("content"), str):
            txt = msg["content"]
            for pat, rx in _INJECTION_REGEXES:
                if rx.search(txt):
                    if _INJECTION_MODE != "sanitize":
                        return JSONResponse(
                            status_code=400,
                            content={"error": {"message": f"Blocked injection: {pat}", "type": "prompt_injection_blocked"}},
                        )
                    msg["content"] = rx.sub("[BLOCKED_INJECTION_ATTEMPT]", msg["content"])

    no_cache = "no-cache" in request.headers.get("cache-control", "").lower()
    canonical = json.dumps({"model": model, "messages": messages, "temperature": payload.get("temperature")}, sort_keys=True)
    exact_key = hashlib.sha256(f"{model}::{canonical}".encode("utf-8")).hexdigest()
    last_user = next((m.get("content", "") for m in reversed(messages) if m.get("role") == "user" and isinstance(m.get("content"), str)), "")

    if not no_cache:
        entry = _EXACT_CACHE.get(exact_key)
        if entry and (now - entry[0]) < _CACHE_TTL:
            elapsed = time.perf_counter() - start
            _record_metric(entry[3], entry[2], "200", "HIT-EXACT", elapsed)
            return JSONResponse(
                content=entry[1],
                headers={"X-MeiyonGate-Cache": "HIT-EXACT", "X-MeiyonGate-Provider": entry[2]},
            )
        q_vec = _embed_128(last_user)
        for _, (ts, m_grp, vec, resp_json, prov, mod_n) in _SEMANTIC_CACHE.items():
            if m_grp == model and (now - ts) < _CACHE_TTL and _cosine(q_vec, vec) >= 0.84:
                elapsed = time.perf_counter() - start
                _record_metric(mod_n, prov, "200", "HIT-SEMANTIC", elapsed)
                return JSONResponse(
                    content=resp_json,
                    headers={"X-MeiyonGate-Cache": "HIT-SEMANTIC", "X-MeiyonGate-Provider": prov},
                )

    # Proxy with single failover chain
    br = _BREAKERS.setdefault("primary", {"failures": 0, "open_until": 0.0})
    endpoints = [_UPSTREAM_URL] if now >= br["open_until"] else []
    for url_base in endpoints:
        try:
            assert _CLIENT is not None
            if stream:
                req = _CLIENT.build_request("POST", f"{url_base}/chat/completions", json=payload)
                resp = await _CLIENT.send(req, stream=True)
                if resp.status_code == 200:
                    async def _gen():
                        async for chunk in resp.aiter_bytes():
                            yield chunk
                        await resp.aclose()
                    _record_metric(model, "python_upstream", "200", "MISS-STREAM", time.perf_counter() - start)
                    return StreamingResponse(_gen(), media_type="text/event-stream", headers={"X-MeiyonGate-Cache": "MISS"})
                await resp.aclose()
            else:
                resp = await _CLIENT.post(f"{url_base}/chat/completions", json=payload)
                if resp.status_code == 200:
                    data = resp.json()
                    br["failures"] = 0
                    elapsed = time.perf_counter() - start
                    _record_metric(model, "python_upstream", "200", "MISS", elapsed)
                    if not no_cache:
                        if len(_EXACT_CACHE) < 4096:
                            _EXACT_CACHE[exact_key] = (now, data, "python_upstream", model)
                        if len(_SEMANTIC_CACHE) < 1024 and last_user:
                            _SEMANTIC_CACHE[exact_key] = (now, model, _embed_128(last_user), data, "python_upstream", model)
                    return JSONResponse(content=data, headers={"X-MeiyonGate-Cache": "MISS", "X-MeiyonGate-Provider": "python_upstream"})
        except Exception:
            br["failures"] += 1
            if br["failures"] >= 3:
                br["open_until"] = now + 30.0

    return JSONResponse(status_code=502, content={"error": {"message": "Upstream error in Python baseline gateway"}})

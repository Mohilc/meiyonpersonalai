"""High-concurrency local OpenAI-compatible mock upstream for reproducible benchmarks & failover tests.

Supports:
- Normal JSON `/v1/chat/completions`
- Token-chunked Server-Sent Events when `"stream": true`
- Simulated transient failures / delays when model contains `"fail-upstream"` (for circuit breaker tests)
"""
import os
import json
import time
import asyncio
from fastapi import FastAPI, Request
from fastapi.responses import JSONResponse, StreamingResponse

app = FastAPI(title="Mock OpenAI Upstream")


@app.get("/health")
async def health():
    return {"status": "ok"}


@app.post("/v1/chat/completions")
async def completions(request: Request):
    payload = await request.json()
    model = payload.get("model", "nvidia/nemotron-3.5-bolt-e4b")
    stream = bool(payload.get("stream", False))

    if "fail-upstream" in model:
        return JSONResponse(status_code=503, content={"error": {"message": "Simulated 503 failure"}})

    delay_ms = float(os.getenv("MOCK_UPSTREAM_DELAY_MS", "2.0"))
    if delay_ms > 0:
        await asyncio.sleep(delay_ms / 1000.0)

    if stream:
        async def _sse():
            for tok in ("Meiyon", "Gate", " streaming", " works", "!"):
                chunk = {
                    "id": "chatcmpl-mock-stream",
                    "object": "chat.completion.chunk",
                    "model": model,
                    "choices": [{"index": 0, "delta": {"content": tok}, "finish_reason": None}],
                }
                yield f"data: {json.dumps(chunk)}\n\n".encode("utf-8")
            yield b'data: {"id":"chatcmpl-mock-stream","object":"chat.completion.chunk","choices":[{"index":0,"delta":{},"finish_reason":"stop"}]}\n\ndata: [DONE]\n\n'
        return StreamingResponse(_sse(), media_type="text/event-stream")

    return JSONResponse({
        "id": f"chatcmpl-{int(time.time() * 1000)}",
        "object": "chat.completion",
        "model": model,
        "choices": [{
            "index": 0,
            "message": {"role": "assistant", "content": f"Verified response from {model}."},
            "finish_reason": "stop",
        }],
        "usage": {"prompt_tokens": 24, "completion_tokens": 12, "total_tokens": 36},
    })

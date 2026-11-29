#!/usr/bin/env sh
set -eu

# Launch MeiyonGate Rust LLM Gateway in background on port 8080
if [ -x /app/bin/meiyongate ]; then
  MEIYONGATE_CONFIG=/app/meiyongate/config.toml MEIYONGATE_PORT="${MEIYONGATE_PORT:-8080}" /app/bin/meiyongate &
fi

# Launch Meiyon FastAPI Personal AI Manager on platform $PORT (7860 on HF Spaces)
exec uvicorn app.main:app --host 0.0.0.0 --port "${PORT:-7860}"

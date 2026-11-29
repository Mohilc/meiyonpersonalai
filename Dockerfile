# Stage 1: Compile MeiyonGate Rust LLM Gateway (--release with rustls, zero OpenSSL C dependency)
FROM rust:1-slim-bookworm AS rust-builder

WORKDIR /build/meiyongate
COPY meiyongate/Cargo.toml meiyongate/Cargo.lock* ./
COPY meiyongate/src ./src
RUN cargo build --release && strip /build/meiyongate/target/release/meiyongate

# Stage 2: Combined Python FastAPI + Rust MeiyonGate runtime for Hugging Face Spaces & Render
FROM python:3.11-slim-bookworm

ENV PYTHONDONTWRITEBYTECODE=1
ENV PYTHONUNBUFFERED=1
ENV PORT=7860
ENV MEIYONGATE_PORT=8080
ENV MEIYONGATE_ENABLED=true
ENV MEIYONGATE_URL=http://127.0.0.1:8080/v1

RUN apt-get update && apt-get install -y --no-install-recommends \
    curl \
    ca-certificates \
    && rm -rf /var/lib/apt/lists/*

RUN useradd -m -u 1000 appuser
WORKDIR /app

COPY requirements.txt .
RUN pip install --no-cache-dir -r requirements.txt

COPY --chown=appuser:appuser . .
COPY --from=rust-builder --chown=appuser:appuser /build/meiyongate/target/release/meiyongate /app/bin/meiyongate
RUN sed -i 's/\r$//' /app/start.sh && chmod +x /app/bin/meiyongate /app/start.sh

RUN mkdir -p /app/data/backups /app/data/reports && chown -R appuser:appuser /app

USER appuser

EXPOSE 7860 8080

HEALTHCHECK --interval=30s --timeout=5s --start-period=15s --retries=3 \
  CMD curl -f http://localhost:${PORT}/api/webhooks/status || exit 1

CMD ["/app/start.sh"]

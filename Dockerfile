# Stage 1: Build Unified Pure-Rust Meiyon + MeiyonGate + Agentic RPA Binary
FROM rust:1-slim-bookworm AS rust-builder

RUN apt-get update && apt-get install -y --no-install-recommends \
    pkg-config \
    libxdo-dev \
    libssl-dev \
    && rm -rf /var/lib/apt/lists/*

WORKDIR /build
ENV CARGO_BUILD_JOBS=1 \
    CARGO_PROFILE_RELEASE_OPT_LEVEL=2 \
    CARGO_PROFILE_RELEASE_LTO=false \
    CARGO_PROFILE_RELEASE_CODEGEN_UNITS=8
COPY Cargo.toml Cargo.lock ./
COPY src ./src
RUN cargo build --release --bin meiyon && strip /build/target/release/meiyon

# Stage 2: Minimal Pure-Rust Production Runtime + Headless Chromium CDP + libxdo
FROM debian:bookworm-slim

ENV HOST=0.0.0.0
ENV PORT=7860
ENV RUST_LOG=info
ENV CHROME_BIN=/usr/bin/chromium

RUN apt-get update && apt-get install -y --no-install-recommends \
    ca-certificates \
    curl \
    chromium \
    libxdo3 \
    && rm -rf /var/lib/apt/lists/*

RUN useradd -m -u 1000 appuser
WORKDIR /app

COPY --from=rust-builder --chown=appuser:appuser /build/target/release/meiyon /app/bin/meiyon
COPY --chown=appuser:appuser knowledge ./knowledge
COPY --chown=appuser:appuser start.sh .env.example ./
RUN sed -i 's/\r$//' /app/start.sh && chmod +x /app/bin/meiyon /app/start.sh \
    && mkdir -p /app/data/backups /app/data/reports /app/data/rpa_workspace \
    && chown -R appuser:appuser /app

USER appuser

EXPOSE 7860

HEALTHCHECK --interval=30s --timeout=5s --start-period=10s --retries=3 \
  CMD curl -f http://localhost:${PORT}/api/rpa/health || exit 1

CMD ["/app/start.sh"]

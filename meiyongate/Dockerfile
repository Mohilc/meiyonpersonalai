FROM rust:1-slim-bookworm AS builder
WORKDIR /app
COPY Cargo.toml Cargo.lock* ./
COPY src ./src
RUN cargo build --release && strip /app/target/release/meiyongate

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates curl && rm -rf /var/lib/apt/lists/*
WORKDIR /app
COPY --from=builder /app/target/release/meiyongate /usr/local/bin/meiyongate
COPY config.toml /app/config.toml
EXPOSE 8080
ENV MEIYONGATE_CONFIG=/app/config.toml
CMD ["meiyongate"]

# Stage 1: Build React 19 + Vite frontend
FROM node:22-alpine AS web-builder
WORKDIR /src/web
COPY web/package.json web/package-lock.json ./
RUN npm ci --no-audit --no-fund
COPY web/ ./
RUN npm run build

# Stage 2: Build Rust backend (embeds web/dist & assets/simple via rust-embed)
FROM rust:1-bookworm AS rust-builder
WORKDIR /src
RUN apt-get update && apt-get install -y --no-install-recommends pkg-config build-essential && rm -rf /var/lib/apt/lists/*
COPY Cargo.toml Cargo.lock* ./
COPY src ./src
COPY assets ./assets
COPY --from=web-builder /src/web/dist ./web/dist
RUN cargo build --release

# Stage 3: Minimal runtime image
FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates curl && rm -rf /var/lib/apt/lists/*
WORKDIR /app
COPY --from=rust-builder /src/target/release/legado-server-rs /usr/local/bin/legado-server-rs
ENV LEGADO_HOST=0.0.0.0 \
    LEGADO_PORT=8080 \
    LEGADO_DATA_DIR=/data \
    LEGADO_SECURE_COOKIES=false
VOLUME ["/data"]
EXPOSE 8080
HEALTHCHECK --interval=30s --timeout=5s --start-period=10s --retries=3 \
  CMD curl -fsS http://127.0.0.1:${LEGADO_PORT:-8080}/healthz || exit 1
ENTRYPOINT ["/usr/local/bin/legado-server-rs"]

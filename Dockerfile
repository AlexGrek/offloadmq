# syntax=docker/dockerfile:1.7
# ---- Build stage ----
FROM rust:1.94.0 AS builder
WORKDIR /app
COPY . .
# Dependencies and incremental output persist in BuildKit cache mounts between builds.
RUN --mount=type=cache,id=offloadmq-cargo-registry,target=/usr/local/cargo/registry \
    --mount=type=cache,id=offloadmq-cargo-git,target=/usr/local/cargo/git \
    --mount=type=cache,id=offloadmq-rust-target,target=/app/target \
    cargo build --release && cp target/release/offloadmq /offloadmq

# ---- Runtime stage ----
FROM debian:bookworm-slim
WORKDIR /app
# Install only needed runtime deps for Rust binaries
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates && rm -rf /var/lib/apt/lists/*

COPY --from=builder /offloadmq /app/offloadmq

# Expose the app port (matches SERVER_ADDRESS in .env)
EXPOSE 3069

# Entrypoint
ENTRYPOINT ["bash", "-c", "/app/offloadmq"]

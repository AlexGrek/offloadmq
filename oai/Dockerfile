# syntax=docker/dockerfile:1.7
# Build context: oai/ directory (the monorepo sub-project root).
# Frontend must be built on the host before running docker build (frontend/dist/ is copied in).
ARG TARGETPLATFORM=linux/amd64
FROM --platform=$TARGETPLATFORM rust:1.91-alpine3.21 AS builder

RUN apk add --no-cache musl-dev

WORKDIR /app
COPY backend/Cargo.toml backend/Cargo.lock ./
RUN mkdir src && echo "fn main() {}" > src/main.rs
RUN --mount=type=cache,id=oai-cargo-registry,target=/usr/local/cargo/registry \
    --mount=type=cache,id=oai-cargo-git,target=/usr/local/cargo/git \
    cargo fetch --locked
COPY backend/ ./
RUN --mount=type=cache,id=oai-cargo-registry,target=/usr/local/cargo/registry \
    --mount=type=cache,id=oai-cargo-git,target=/usr/local/cargo/git \
    --mount=type=cache,id=oai-rust-target-musl,target=/app/.target-cache \
    CARGO_TARGET_DIR=/app/.target-cache cargo build --release --locked && \
    cp /app/.target-cache/release/oai-backend /app/oai-backend

FROM --platform=$TARGETPLATFORM alpine:3.21
# vips-tools (+ format modules for HEIF/AVIF, HEIC via libde265, JPEG-XL, and BMP via
# Magick) provides the vipsthumbnail/vipsheader CLIs that image_processing.rs shells out
# to; ffmpeg handles video thumbnails and Movie Studio frame extraction / H.264 concat.
RUN apk add --no-cache \
    ca-certificates \
    ffmpeg \
    imagemagick \
    libde265 \
    vips-heif \
    vips-jxl \
    vips-magick \
    vips-tools

WORKDIR /app
COPY --from=builder /app/oai-backend ./oai-backend
COPY frontend/dist/ ./static/

# Build identity (short git hash), set by Taskfile docker build/release.
# Placed after RUN apk add and COPY layers so changing the git hash never busts
# the runtime package layer (nodes only pull the changed binary + static layers).
# Reported by GET /api/version and matched against the frontend's VITE_APP_VERSION.
ARG OAI_BUILD_VERSION=dev

EXPOSE 3000
ENV SERVER_ADDRESS=0.0.0.0:3000
ENV STATIC_DIR=/app/static
ENV RUST_LOG=info
ENV OAI_BUILD_VERSION=$OAI_BUILD_VERSION

CMD ["./oai-backend"]

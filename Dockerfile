# Build stage
#
# The compiler is pinned deliberately. `rust:latest` now ships 1.100, where
# sqlx 0.7.4 fails to compile (`E0277: the trait bound `!: Decode<'_>`` in
# sqlx-postgres' stream receiver — rust-lang/rust#148922 type-inference
# change). Verified 2026-11-20: `rust:latest` fails, `rust:1.98.1` succeeds on
# the same tree. Bump this together with sqlx, and keep the CI test workflow's
# RUST_TOOLCHAIN in sync so the image is built by the compiler the suite ran on.
FROM rust:1.98.1-bookworm AS builder

RUN apt-get update && apt-get install -y pkg-config musl-tools && rm -rf /var/lib/apt/lists/*
RUN rustup target add x86_64-unknown-linux-musl

WORKDIR /app

COPY Cargo.toml Cargo.lock ./
COPY build.rs ./build.rs
COPY src ./src
COPY prompts ./prompts
COPY migrations ./migrations
COPY llm/plugins/anansi-config.plugin/references/templates ./llm/plugins/anansi-config.plugin/references/templates
COPY %Rules ./%Rules
COPY anansi.toml.example ./anansi.toml.example

# Git SHA passed as build arg from CI; build.rs reads GIT_SHA env if git isn't available
ARG GIT_SHA=unknown
ENV GIT_SHA=${GIT_SHA}

RUN cargo build --release --target x86_64-unknown-linux-musl

# Runtime stage
FROM debian:bookworm-slim

RUN apt-get update && apt-get install -y ca-certificates curl && rm -rf /var/lib/apt/lists/*

WORKDIR /app

COPY --from=builder /app/target/x86_64-unknown-linux-musl/release/anansi2 /usr/local/bin/anansi2
# Bake in the skill files so the inbox pipeline works out of the box.
# Skills live at /app/skills — override via skills_dir in anansi.toml if needed.
COPY llm/plugins/anansi.plugin/skills/ /app/skills/

EXPOSE 3738

HEALTHCHECK --interval=30s --timeout=5s --start-period=10s \
    CMD curl -f http://localhost:3738/health || exit 1

CMD ["anansi2", "serve", "--root", "/data"]

# Primary backend: Rust port (see backend/README.md).

# ---- Rust build stage ----
FROM rust:1.100-bookworm AS builder

WORKDIR /src
COPY backend/Cargo.toml backend/Cargo.lock ./
COPY backend/src ./src
RUN cargo build --release --locked --bin evepvpradar

# ---- Static asset minify stage ----
# The Rust binary reads static assets at runtime, so minify them before copying
# into the runtime image.
FROM node:22-alpine AS static-assets
ARG ESBUILD_VERSION=0.25.0
WORKDIR /static
COPY backend/static ./static
RUN npx --yes esbuild@${ESBUILD_VERSION} \
      --minify --target=es2020 --allow-overwrite \
      ./static/app.js --outfile=./static/app.js && \
    npx --yes esbuild@${ESBUILD_VERSION} \
      --minify --allow-overwrite \
      ./static/styles.css --outfile=./static/styles.css

# ---- Runtime stage ----
FROM debian:bookworm-slim

RUN apt-get update && \
    apt-get install -y --no-install-recommends ca-certificates && \
    rm -rf /var/lib/apt/lists/*

WORKDIR /app
COPY --from=builder /src/target/release/evepvpradar /app/evepvpradar
COPY --from=static-assets /static/static /app/static
COPY backend/data /app/data
RUN mkdir -p /app/sde /app/generated /app/logs

ENV SSL_CERT_FILE=/etc/ssl/certs/ca-certificates.crt \
    SDE_DIR=/app/sde \
    GENERATED_DIR=/app/generated \
    DATA_DIR=/app/data \
    STATIC_DIR=/app/static

EXPOSE 8080

CMD ["/app/evepvpradar"]

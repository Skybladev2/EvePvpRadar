# Backup backend: original Go implementation (backend-go/).
# Build with: BACKEND_IMPL=go ./build.sh <prod|test>

# Build stage
# Base image tag: golang:1.26.11-alpine3.23
FROM golang:1.26.11-alpine3.23@sha256:23f198931d4bd83b4f5a613bd75656257ae8bf832dcbc2db80e1050b5219ca2a AS builder

WORKDIR /app

# Pure Go only: build fails if any dependency requires cgo.
ENV CGO_ENABLED=0
ENV GOPROXY=https://goproxy.cn,https://proxy.golang.org,https://goproxy.io,direct

COPY backend-go/go.*  /app/
RUN go mod download

COPY backend-go/*.go backend-go/*.json /app/
COPY backend-go/static /app/static
COPY backend-go/data /app/data
COPY backend-go/routefinder /app/routefinder
COPY backend-go/zkillboard-cache /app/zkillboard-cache
COPY backend-go/doublebuffer /app/doublebuffer
COPY backend-go/logging /app/logging

ARG IMAGE_TAG
ENV IMAGE_TAG=$IMAGE_TAG
RUN test -n "$IMAGE_TAG" || (echo "IMAGE_TAG build-arg is required" && exit 1)

# Minify JS and CSS (//go:embed picks up the minified files; source stays prettyprinted in repo)
ARG ESBUILD_VERSION=v0.25.0
RUN go run github.com/evanw/esbuild/cmd/esbuild@${ESBUILD_VERSION} \
    --minify --target=es2020 --allow-overwrite \
    /app/static/app.js --outfile=/app/static/app.js
RUN go run github.com/evanw/esbuild/cmd/esbuild@${ESBUILD_VERSION} \
    --minify --allow-overwrite \
    /app/static/styles.css --outfile=/app/static/styles.css

# Pin the static analysis tool version. The OSV scan is intentionally omitted
# from the backup image: the pinned Go base image can report a stdlib advisory
# that would make an emergency rollback build impossible.
ARG STATICCHECK_VERSION=v0.7.0

RUN go run honnef.co/go/tools/cmd/staticcheck@${STATICCHECK_VERSION} ./...
RUN go clean -cache && \
    go build -ldflags="-s -w -X main.commit=$IMAGE_TAG" -o backend .

# Runtime stage (scratch: empty image, minimal size)
FROM scratch

COPY --from=builder /etc/ssl/certs/ca-certificates.crt /etc/ssl/certs/
COPY --from=builder /app/backend /app/backend
COPY --from=builder /app/data /app/data

ENV SSL_CERT_FILE=/etc/ssl/certs/ca-certificates.crt
WORKDIR /app

EXPOSE 8080

CMD ["/app/backend"]

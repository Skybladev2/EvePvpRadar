# EvePvPRadar backend — Rust port

This crate is the primary backend. The original Go implementation is kept in `../backend-go` as a backup. It keeps the same
HTTP surface, data model, SDE inputs, route semantics, killmail filtering,
HTML rendering, and Prometheus metrics.

## Layout

| Module | Port of |
| --- | --- |
| `src/config.rs` | `.env` loading and environment config |
| `src/sde.rs` | `sde.go` (SDE index, downloads, JSONL parsing) |
| `src/route.rs` | `routefinder/routefinder.go` (BFS, Thera wormholes, fingerprints) |
| `src/cache.rs` | `zkillboard-cache/` (R2Z2 stream, shared rate limiting, one-hour retention) |
| `src/insurgency.rs` | `insurgency.go` (lawless systems) |
| `src/precalc.rs` | killmail validation, precalculation, retention pruning |
| `src/proximity.rs` | proximity route batching and LRU cache |
| `src/render.rs` | server-rendered tables, killmail rows, SSO icon assets |
| `src/auth.rs` | EVE SSO handlers and session cookies |
| `src/server.rs` | routes, Brotli/gzip, ETag/Last-Modified, static files |
| `src/metrics.rs` | Prometheus text output |

The crate uses its local `sde/`, `generated/`, `static/`, and `data/` directories
by default. Override with `SDE_DIR`, `GENERATED_DIR`, `DATA_DIR`, and
`STATIC_DIR` (the Docker image sets all four to `/app/...`). The Go backup uses
`sde/` and `generated/` symlinks pointing back to this directory.

## Run

```bash
cd backend
cargo build --release
USER_AGENT_APP_NAME=EvePvPRadar METRICS_PORT=9090 ./target/release/evepvpradar
```

`PORT` defaults to `8080`; `METRICS_PORT` defaults to `9090`.

Offline mode for development, tests, and benchmarks:

```bash
MOCK_DATA=1 ./target/release/evepvpradar
KILL_CORPUS=../benchdata/kills.json BENCH_MOCK_NAMES=1 ./target/release/evepvpradar
```

## Behaviour notes

- The route finder uses slice-indexed adjacency instead of Go's map graph and
  BFS parent arrays instead of per-node path slices. It returns the same
  shortest paths, including Zarzakh exclusion and Thera ship-size logic.
- Precalculated kill data is mutated under a write lock. The Go backend
  deep-copies a double-buffered map for every streamed killmail; the Rust port
  avoids that O(N) copy per kill while keeping reads consistent.
- Character-name lookups use the same ESI endpoint, cache TTLs, negative
  cache, and mock names. The Rust port fetches sequentially; the Go client uses
  two concurrent requests.
- SSO refresh happens on demand when a session is read, via the five-minute
  proactive window, and via a background worker per session. The worker sleeps
  until 80% of the token lifetime, refreshes, and reschedules; failures keep the
  session so the next request can retry.
- The SDE stargate-layout refresher runs every 10 minutes (override with
  `SDE_REFRESH_INTERVAL_SECS`). It checks the SDE index, refreshes only changed
  gate/system tables, compares a sorted layout fingerprint, then swaps the
  systems snapshot, rebuilds the route graph, clears the proximity cache,
  recalculates precalculated data, and atomically updates
  `generated/systems.json`.
- `json.Encoder` in Go prints whole `float64` values without a decimal point;
  `serde_json` prints `123.0`. The values are numerically identical.

# Go → Rust backend benchmark results

Measured on the development machine (Intel i5-12490F, WSL2, Linux x86-64),
Rust 1.100.1 release build with `lto = "thin"`, Go 1.26.11.

Shared inputs: 8,490 systems, 5,211 stations, 35,123 item types, 2,449
killmails, six mock Thera links, no live esi/eve-scout network calls.

## Core workloads

| Workload | Go | Rust | Speedup |
| --- | ---: | ---: | ---: |
| Load systems JSON + build route graph | 35.08 ms | 10.05 ms | 3.5× |
| BFS: 65 sources × 15 jumps | 6.52 ms | 1.35 ms | 4.8× |
| Thera-aware shortest route: 32 pairs | 6.11 ms | 1.57 ms | 3.9× |
| Precalc rebuild: 2,449 killmails | 1,051 ms | 300 ms | 3.5× |
| Render near-trade-hubs HTML: 205 systems | 40.6 ms | 22.7 ms | 1.8× |

Both render sets contained the same 205 systems; route rows and killmail counts
matched. In a load-free diff of `/api/near_trade_hubs.html`, the only difference
found was the per-process killmail timestamps embedded in attacker-toggle IDs.

## Startup and binary

| Metric | Go | Rust |
| --- | ---: | ---: |
| Wall time to `/readyz` with corpus | 1.04–1.37 s | 0.33 s |
| Binary size | 18.5 MB | 6.7 MB |

## HTTP throughput (loopback, 3 s per run)

Small endpoints used 32 workers; multi-megabyte responses used 16 workers.

| Endpoint | Go req/s | Rust req/s | Change |
| --- | ---: | ---: | ---: |
| `/readyz` | 133,093 | 145,595 | +9.4% |
| `/api/systems/search?term=a` | 82,055 | 97,768 | +19.1% |
| `/api/systems.json` (2.1 MB) | 288 | 305 | +5.9% |
| `/api/near_trade_hubs.html` (gzip) | 148 | 170 | +14.9% |
| `/` (cached index) | 549 | 643 | +17.1% |

Latency samples for the CPU-bound search endpoint: Go p50 279 µs / p99
1.56 ms; Rust p50 249 µs / p99 1.26 ms.

## Why the Rust port is faster

- **Route search:** adjacency is a `Vec<Vec<i32>>` indexed by a system-index
  map, and BFS keeps distance/parent arrays. Go allocates path slices and uses
  map lookups per hop.
- **Incremental precalculation:** the Rust cache mutates precalculated data
  under one write lock. Go's double buffer deep-copies the complete kill map for
  every streamed killmail, which becomes expensive as the one-hour cache grows.
- **Rendering:** string builders in Rust avoid the repeated map scans and
  interface boxing in the Go renderer.
- **Startup:** Rust parses the generated systems JSON once into typed structs
  and builds the graph in the same pass.

## Caveats

- The corpus is synthetic and SDE-derived. It exercises the same validation,
  routing, retention, and rendering paths but is not a live zKillboard trace.
- Loopback HTTP numbers are dominated by the 11–12 MB near/index payloads and
  gzip work; they do not represent WAN performance.
- The Go process was measured with `BENCH_MOCK_NAMES=1` and
  `KILL_CORPUS=...`, which disables R2Z2, Thera polling, and the SDE refresher
  in both implementations.
- Total resident memory was not measured; the Rust port's in-place precalc
  update should reduce peak allocations, but that needs a dedicated RSS trace.

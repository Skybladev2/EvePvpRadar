#!/usr/bin/env bash
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
export PATH="$HOME/.cargo/bin:$PATH"
echo "== Go =="
(cd "$ROOT/backend" && go test -run '^$' -bench 'Benchmark(Startup|Route|Precalc|Render)' -benchtime=10x -count=1)
echo "== Rust =="
(cd "$ROOT/rust-backend" && cargo build --release --bin evepvpradar-bench >/dev/null && ./target/release/evepvpradar-bench)

# Go ↔ Rust backend benchmarks

The harness runs the Go backend and the Rust port against the same SDE,
static assets, and kill corpus.

## Corpus

`generate.py` builds `kills.json` from `backend/generated/systems.json` and
`backend/sde/npcStations.jsonl` (the Rust primary backend keeps these):

- lowsec/nullsec kills placed inside 1000 km of real stargates,
- highsec militia-vs-militia kills placed at real NPC stations,
- Thera kills,
- invalid highsec kills to exercise the rejection path.

Timestamps are offsets from process start so both implementations process the
same one-hour retention window. Regenerate with:

```bash
python3 benchdata/generate.py
```

## Core benchmarks

```bash
cd backend-go
go test -run '^$' -bench 'Benchmark(Startup|Route|Precalc|Render)' -benchtime=10x -count=1

cd ../backend
cargo build --release --bin evepvpradar-bench
./target/release/evepvpradar-bench
```

Both use 2,449 killmails, 8,490 systems, and six fixed mock Thera links. Live
EVE Scout fetching is disabled so route results are deterministic.

## HTTP throughput

Start both backends with the same corpus:

```bash
cd backend-go
PORT=18080 METRICS_PORT=19090 KILL_CORPUS=../benchdata/kills.json \
  BENCH_MOCK_NAMES=1 USER_AGENT_APP_NAME=bench go run . 18080

cd ../backend
PORT=18081 METRICS_PORT=19091 KILL_CORPUS=../benchdata/kills.json \
  BENCH_MOCK_NAMES=1 USER_AGENT_APP_NAME=bench ./target/release/evepvpradar
```

Then:

```bash
go run benchdata/loadgen.go -url http://127.0.0.1:18080/readyz -workers 32 -warmup 1s -duration 3s
```

See `RESULTS.md` for the measured numbers and caveats.

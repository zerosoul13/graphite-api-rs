# graphite-api-rs performance and soak harness

Reproducible query/render benchmarks, a soak run, performance budgets, and
CI/regression gates for `graphite-api-rs`.

- **Oracle:** pinned upstream `graphite-web` **1.1.10**
  (`6d5d845303eba9d1a2feeec58176420543374991`) reading Whisper files with
  `whisper` **1.1.10** (`60s:24h` archive shape).
- **Subject:** the `graphite-api-rs` release binary reading ClickHouse.
- **Profile:** Graphite-web behavior (`GRAPHITE_API_PROFILE=graphite-web`), the
  primary contract oracle. The legacy `graphite-api` 1.1.3 `movingAverage`
  override is covered by conformance; it is not part of this benchmark.
- **Query timing:** ClickHouse `system.query_log` exact SELECT
  `query_duration_ms` quantiles when available, otherwise the shared
  `brownfield_graphite_api_clickhouse_query_duration_seconds` Prometheus
  histogram (interpolated buckets).

## Prerequisites

The benchmark installs its own oracle data and starts both servers; it needs:

- a reachable ClickHouse HTTP endpoint with a user that can create/drop the
  benchmark database (default `graphite_bench`, or `graphite_bench_soak` for
  soak), by default `brownfield` / `brownfield-demo` like the stack;
- a Python 3.9 environment with the pinned oracle packages:

```bash
python3.9 -m venv .venv-oracle
.venv-oracle/bin/pip install "Django==2.2.28" "whisper==1.1.10" "graphite-web==1.1.10"
export GRAPHITE_WEB_PYTHON="$PWD/.venv-oracle/bin/python"
```

- the subject build:

```bash
cargo build --release --locked --bin graphite-api
```

`GRAPHITE_WEB_PYTHONPATH` optionally adds a source checkout of graphite-web to
`PYTHONPATH` (for example `/tmp/graphite-web-1.1.10/webapp` when running from
an extracted source tree instead of a pip install).

Cairo is not used by the JSON/msgpack/CSV render paths. The harness places
import-only stubs for `cairo`/`cairocffi` first on the oracle `PYTHONPATH` so
graphite-web can import its unused image renderer on hosts without Cairo
libraries.

## Run

```bash
export CLICKHOUSE_URL=http://127.0.0.1:8123
export CLICKHOUSE_USER=brownfield
export CLICKHOUSE_PASSWORD=brownfield-demo
export GRAPHITE_WEB_PYTHON="$PWD/.venv-oracle/bin/python"

# Short CI gate (~30–60 s): 5 functions, parity + budget checks.
python3 bench/bench.py

# Full side-by-side benchmark (all 18 render queries, 3 alternating repeats),
# checked against the published baseline and budgets.
python3 bench/loadtest.py \
  --baseline bench/results/baseline.json \
  --gate

# Soak: sustained load, retention/window probes, restart (~4 min default).
python3 bench/soak.py --duration 180
```

Outputs:

- `bench/bench.py` → `bench/results/gate.json`, `gate.md` (not committed)
- `bench/loadtest.py` → `bench/results/latest.json`, `latest.md`
- `bench/soak.py` → `bench/results/soak-latest.json`, `soak-latest.md`

All scripts exit non-zero on setup error, parity mismatch, request/ClickHouse
errors, or a failed budget/regression check.

Useful options: `--server-cpus 0,1` (server affinity, default), `--load-cpus`
(load generator affinity, default all other CPUs), `--runs`, `--latency-iterations`,
`--throughput-seconds`, `--throughput-concurrency`, `--functions a,b,c`,
`--oracle-port`, `--subject-port`, `--subject-prometheus-port`, `--work-dir`.
The scripts wipe and recreate only their own `--work-dir` and the configured
benchmark database; protected database names (`graphite`, `default`, `system`)
are refused.

## Dataset and verification

The harness builds one deterministic dataset and writes it to both backends:

- 20 hosts × 3 metrics (`cpu`, `memory`, `requests` with a counter reset) = 60
  series, `bench.gaps.value` (missing every fourth slot), and two tagged
  series (`bench.tagged.cpu;host=web01;region=us`, `...web02...`) = **63 series**.
- 360 one-minute slots (**6 hours**); query window is `(from, until]` with
  `from = anchor - 6h`, `until = anchor`, where `anchor` is a 10-minute-aligned
  timestamp one hour in the past at run start. **22,590 stored points**
  (360 × 63 minus the 90 missing gap slots).
- Whisper files are created with archive `(60, 1440)` (24h retention) and
  `whisper.update_many`; tagged series are written at graphite-web's
  `_tagged/<sha[:3]>/<sha[3:6]>/<name>.wsp` path and registered in
  graphite-web's local tag database via `/tags/tagMultiSeries`.
- ClickHouse uses the stack schema: `ReplacingMergeTree(received_at)`,
  `PARTITION BY toYYYYMM(timestamp)`, `ORDER BY (metric, timestamp)`.

Before timing, every query runs against both servers and responses must match
exactly: same series count, ordered target names, timestamps, null positions,
tag maps for tagged series, and values within `1e-6`. The benchmark aborts on
any mismatch. The grid-window and function set mirror the starter contract:
`raw` passthrough plus `alias`, `aliasByNode`, `scale`, `offset`, `sumSeries`,
`averageSeries`, `maxSeries`, `minSeries`, `diffSeries`, `keepLastValue`,
`transformNull`, `derivative`, `nonNegativeDerivative`, `divideSeries`,
`movingAverage`, `summarize`, and `seriesByTag`.

## What is measured

### Query latency

Sequential requests per function per server per repeat (default 25 iterations
in the full run, 10 in the CI gate). Each request uses a **fresh loopback TCP
connection** and a fresh GET with no client cache; elapsed time covers connect,
request, and full response body read. Reports p50/p95/p99/mean. A warmup pass
of all queries precedes measurement, and repeats alternate oracle/subject
order (`oracle→subject` on even repeats, `subject→oracle` on odd repeats) so
drift affects both similarly.

### Throughput per function

Closed-loop clients (default 4 concurrent clients for 1.5 s per function per
server per repeat) issue the same query as fast as the server responds. Reports
completed requests per second, loaded p50/p95 latency, and CPU ms per request.
Graphite-web's dev server is threaded; `graphite-api-rs` serves requests on one
`tiny_http` thread. Both run as shipped with the same CPU affinity budget
(`taskset -c 0,1` by default, Go/Python process and Rust process each pinned to
the same set; the load generator runs on disjoint CPUs).

### CPU, RSS, and ClickHouse query time

- CPU seconds come from summing `/proc/<pid>/task/*/stat` ticks before/after
  each phase; CPU ms/request = delta CPU / completed requests.
- Peak RSS comes from `VmHWM` for each server process; the soak also samples
  `VmRSS` every 5 s and reports baseline, peak, final, and growth.
- For each subject throughput phase the harness snapshots the Prometheus
  listener before/after for `brownfield_graphite_api_clickhouse_queries_total`,
  query error counters, HTTP counters, and the ClickHouse query duration
  histogram. It then queries `system.query_log` for `QueryFinish` SELECT rows
  from the subject within the exact microsecond wall-clock window
  (`FORMAT TabSeparatedRaw` queries against the benchmark database), polling up
  to `--query-log-timeout` seconds for the query_log flush. Rows report count,
  p50/p95/p99, and mean `query_duration_ms` (1 ms server-side granularity).
  When `query_log` is disabled or its flush interval exceeds the poll timeout
  (for example the default service-container setting), the script falls back
  to the Prometheus histogram and records `source: prometheus_histogram`.
- Each render issues a ClickHouse metadata query plus one fetch query per
  evaluated series expression, so ClickHouse query counts include both.

### Sink boundary and caveats

The pinned Graphite-web oracle renders from local **Whisper files** inside the
Python process; `graphite-api-rs` renders from **ClickHouse over HTTP**. Query
latency, throughput, and CPU therefore compare complete render paths over
different storage engines, not identical storage backends. ClickHouse query
latency is subject-only and is **not** a Python-vs-Rust storage-latency
comparison. Graphite-web caches are disabled (`DEFAULT_CACHE_DURATION=0`,
`FIND_CACHE_DURATION=0`, `TAGDB_CACHE_DURATION=0`, `CARBONLINK_HOSTS=[]`) so
every request is computed. Numbers describe the recorded shared host and
configuration, not a production SLA.

## Soak (`bench/soak.py`)

Default: **40 req/s for 180 s** (7,200 scheduled requests) of open-loop mixed
traffic across all 18 queries with 4 client threads, then a second phase after
restart (10 s / 400 requests). Every request checks HTTP 200, JSON validity,
and the known series/point shape for that function. Prometheus counters and
ClickHouse query errors are checked before/after; RSS is sampled every 5 s.

1. **Sustained load:** all scheduled requests complete with zero errors and
   zero ClickHouse query errors; sustained p95 latency, peak RSS, and RSS
   growth stay within `soak` budgets.
2. **Retention/window probes (before and after restart):**
   - in-window marker series returns both expected points;
   - `from` is exclusive and `until` is inclusive;
   - a seeded 25h-old stale point is absent from the active 6h window;
   - a seeded future-dated point is clipped (DROP-TIME-03): the probe accepts
     `[]` or the contract v0.3.0 aligned all-null grid (DROP-API-02), and
     rejects any non-null value such as the future point itself;
   - a request exceeding `MAX_RANGE_SECONDS` is rejected with HTTP 400.
   Effective 24h ingest retention (`DROP-STO-02`) is enforced by ingest and
   covered by the go-carbon-rs BRO-19 soak; the API is read-only at query time.
3. **Restart:** sends SIGTERM, records exit status (`graphite-api-rs` has no
   custom shutdown handler, so it terminates by signal), verifies ClickHouse
   row statistics are unchanged while stopped, restarts on the same database
   and ports, requires readiness, compares canonical responses before/after
   (raw, `sumSeries`, `movingAverage`, `seriesByTag`), repeats all probes, and
   runs the post-restart load phase. Final ClickHouse row statistics must be
   unchanged (the API performs no writes).

Probe predicate unit tests (including the negative future-value case):
`python3 -m unittest discover -s bench -p 'test_*.py'`.

## Budgets, baseline, and CI

`bench/budgets.json` holds:

- `reference`: oracle/ClickHouse/hardware pins for published evidence;
- `benchmark`: full-run defaults (repeats, iterations, throughput duration);
- `ci_gate`: short-gate function subset and absolute/relative budgets
  (subject p95 latency and ratio vs oracle, throughput floor, ClickHouse query
  p95/mean and errors, peak RSS);
- `regression`: maximum allowed regressions versus the committed baseline
  (latency p50/p95, throughput drop, CPU per request, ClickHouse query p95,
  peak RSS);
- `soak`: duration/rate defaults and RSS/latency/error budgets.

`bench/results/baseline.json` is the published baseline used by
`loadtest.py --baseline bench/results/baseline.json --gate`. To refresh it
after an intentional performance change, run the full benchmark on a quiet host
and copy `latest.json` to `baseline.json`; the gate then records every
regression check (baseline, current, change %, threshold, pass/fail) in
`latest.md`. A regression vs baseline is visible before release because the
same gate runs on every PR (`ci.yml` `performance-gate` job, short form) and in
the weekly/manual `Performance` workflow (`.github/workflows/bench.yml`, full
benchmark + baseline gate + soak, with reports on the job summary and
artifacts). The weekly workflow is a scheduled trend report; it has not been
executed from the local sandbox, so hosted-runner calibration remains pending.

#!/usr/bin/env python3
"""Short Go-vs-Rust performance gate for graphite-api-rs CI.

Runs a reduced subset of the render benchmark against the pinned graphite-web
oracle and graphite-api-rs, verifies response parity, and enforces the
`ci_gate` budgets in `bench/budgets.json`:

* every measured function's response matches the oracle,
* subject sequential p95 latency stays within absolute and oracle-relative bounds,
* subject closed-loop throughput stays above its floor,
* ClickHouse query latency and errors stay within budget,
* subject peak RSS stays within budget.

Writes `bench/results/gate.json` and `bench/results/gate.md` (override with
`--report`/`--markdown`) and exits non-zero on any failure. Full benchmark,
regression-vs-baseline, and soak live in `loadtest.py` and `soak.py`.
"""

from __future__ import annotations

import argparse
import os
import pathlib
import sys

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
import harness as H  # noqa: E402
import loadtest as L  # noqa: E402

DEFAULT_REPORT = H.ROOT / "bench/results/gate.json"
DEFAULT_MARKDOWN = H.ROOT / "bench/results/gate.md"
DEFAULT_BUDGETS = H.ROOT / "bench/budgets.json"
DEFAULT_WORK_DIR = H.ROOT / "target/bench-work-gate"


def parse_args(argv: list[str] | None = None) -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--subject-bin", type=pathlib.Path, default=L.DEFAULT_SUBJECT)
    parser.add_argument(
        "--clickhouse-url",
        default=os.environ.get("CLICKHOUSE_URL", "http://127.0.0.1:8123"),
    )
    parser.add_argument(
        "--clickhouse-user", default=os.environ.get("CLICKHOUSE_USER", "brownfield")
    )
    parser.add_argument(
        "--clickhouse-password",
        default=os.environ.get("CLICKHOUSE_PASSWORD", "brownfield-demo"),
    )
    parser.add_argument("--clickhouse-database", default="graphite_bench")
    parser.add_argument("--clickhouse-table", default="metrics")
    parser.add_argument("--oracle-python", default=None)
    parser.add_argument("--oracle-pythonpath", default=None)
    parser.add_argument("--oracle-port", type=int, default=18201)
    parser.add_argument("--subject-port", type=int, default=18280)
    parser.add_argument("--subject-prometheus-port", type=int, default=19212)
    parser.add_argument("--server-cpus", default="0,1")
    parser.add_argument("--load-cpus", default=None)
    parser.add_argument("--work-dir", type=pathlib.Path, default=DEFAULT_WORK_DIR)
    parser.add_argument("--functions", default=None)
    parser.add_argument("--runs", type=int, default=None)
    parser.add_argument("--latency-iterations", type=int, default=None)
    parser.add_argument("--throughput-seconds", type=float, default=None)
    parser.add_argument("--throughput-concurrency", type=int, default=None)
    parser.add_argument("--query-log-timeout", type=float, default=1.5)
    parser.add_argument("--timeout", type=float, default=30.0)
    parser.add_argument("--budgets", type=pathlib.Path, default=DEFAULT_BUDGETS)
    parser.add_argument("--report", type=pathlib.Path, default=DEFAULT_REPORT)
    parser.add_argument("--markdown", type=pathlib.Path, default=DEFAULT_MARKDOWN)
    return parser.parse_args(argv)


def main(argv: list[str] | None = None) -> int:
    args = parse_args(argv)
    budgets_doc = H.load_json_if_exists(args.budgets) or {}
    gate_budgets = {**L.DEFAULT_CI_GATE, **budgets_doc.get("ci_gate", {})}

    functions = args.functions
    if not functions:
        configured = gate_budgets.get("functions", L.DEFAULT_CI_GATE["functions"])
        if isinstance(configured, str):
            functions = configured
        else:
            functions = ",".join(str(item) for item in configured)
    runs = args.runs if args.runs is not None else int(gate_budgets["runs"])
    iterations = (
        args.latency_iterations
        if args.latency_iterations is not None
        else int(gate_budgets["latency_iterations"])
    )
    seconds = (
        args.throughput_seconds
        if args.throughput_seconds is not None
        else float(gate_budgets["throughput_seconds"])
    )
    concurrency = (
        args.throughput_concurrency
        if args.throughput_concurrency is not None
        else int(gate_budgets["throughput_concurrency"])
    )

    forwarded = [
        "--subject-bin",
        str(args.subject_bin),
        "--clickhouse-url",
        args.clickhouse_url,
        "--clickhouse-user",
        args.clickhouse_user,
        "--clickhouse-password",
        args.clickhouse_password,
        "--clickhouse-database",
        args.clickhouse_database,
        "--clickhouse-table",
        args.clickhouse_table,
        "--oracle-port",
        str(args.oracle_port),
        "--subject-port",
        str(args.subject_port),
        "--subject-prometheus-port",
        str(args.subject_prometheus_port),
        "--server-cpus",
        args.server_cpus,
        "--work-dir",
        str(args.work_dir),
        "--functions",
        functions,
        "--runs",
        str(runs),
        "--latency-iterations",
        str(iterations),
        "--throughput-seconds",
        str(seconds),
        "--throughput-concurrency",
        str(concurrency),
        "--query-log-timeout",
        str(args.query_log_timeout),
        "--timeout",
        str(args.timeout),
        "--budgets",
        str(args.budgets),
        "--gate",
        "--report",
        str(args.report),
        "--markdown",
        str(args.markdown),
    ]
    if args.oracle_python:
        forwarded += ["--oracle-python", args.oracle_python]
    if args.oracle_pythonpath:
        forwarded += ["--oracle-pythonpath", args.oracle_pythonpath]
    if args.load_cpus:
        forwarded += ["--load-cpus", args.load_cpus]
    return L.main(forwarded)


if __name__ == "__main__":
    raise SystemExit(main())

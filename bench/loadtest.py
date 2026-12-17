#!/usr/bin/env python3
"""Go-vs-Rust query/render benchmark for graphite-api-rs.

Runs identical Graphite render queries against:

* the pinned upstream oracle: graphite-web 1.1.10 reading Whisper files, and
* the subject: graphite-api-rs release binary reading ClickHouse.

Measures sequential p50/p95/p99 query latency, closed-loop throughput per
function, CPU per request, peak RSS, and ClickHouse query latency (from
`system.query_log` when available, otherwise the Prometheus histogram).
Responses are compared between oracle and subject for semantic parity before
measurement. Writes JSON and Markdown reports and exits non-zero when
`--gate` checks fail.

See bench/README.md for methodology and setup.
"""

from __future__ import annotations

import argparse
import json
import math
import os
import pathlib
import statistics
import sys
import threading
import time

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
import harness as H  # noqa: E402

DEFAULT_SUBJECT = H.ROOT / "target/release/graphite-api"
DEFAULT_REPORT = H.ROOT / "bench/results/latest.json"
DEFAULT_MARKDOWN = H.ROOT / "bench/results/latest.md"
DEFAULT_BUDGETS = H.ROOT / "bench/budgets.json"
DEFAULT_WORK_DIR = H.ROOT / "target/bench-work"

DEFAULT_BENCHMARK: dict[str, object] = {
    "runs": 3,
    "latency_iterations": 25,
    "throughput_seconds": 1.5,
    "throughput_concurrency": 4,
}

DEFAULT_CI_GATE: dict[str, object] = {
    "functions": [
        "sumSeries",
        "movingAverage",
        "nonNegativeDerivative",
        "keepLastValue",
        "divideSeries",
    ],
    "runs": 2,
    "latency_iterations": 10,
    "throughput_seconds": 0.75,
    "throughput_concurrency": 2,
    "max_subject_latency_p95_ms": 500.0,
    "max_subject_latency_p95_ratio_vs_oracle": 5.0,
    "min_subject_throughput_req_s": 5.0,
    "max_subject_clickhouse_query_p95_ms": 500.0,
    "max_subject_clickhouse_query_mean_ms": 500.0,
    "max_subject_clickhouse_query_errors": 0,
    "max_subject_peak_rss_mb": 256.0,
}

DEFAULT_REGRESSION: dict[str, object] = {
    "latency_p95_increase_pct": 50.0,
    "latency_p50_increase_pct": 50.0,
    "throughput_drop_pct": 35.0,
    "cpu_ms_per_request_increase_pct": 100.0,
    "clickhouse_query_p95_increase_pct": 150.0,
    "peak_rss_increase_pct": 80.0,
}


def parse_args(argv: list[str] | None = None) -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--subject-bin", type=pathlib.Path, default=DEFAULT_SUBJECT)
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
    parser.add_argument("--runs", type=int, default=None)
    parser.add_argument("--latency-iterations", type=int, default=None)
    parser.add_argument("--throughput-seconds", type=float, default=None)
    parser.add_argument("--throughput-concurrency", type=int, default=None)
    parser.add_argument("--functions", default=None)
    parser.add_argument("--query-log-timeout", type=float, default=1.5)
    parser.add_argument("--budgets", type=pathlib.Path, default=DEFAULT_BUDGETS)
    parser.add_argument("--baseline", type=pathlib.Path, default=None)
    parser.add_argument("--gate", action="store_true")
    parser.add_argument("--report", type=pathlib.Path, default=DEFAULT_REPORT)
    parser.add_argument("--markdown", type=pathlib.Path, default=DEFAULT_MARKDOWN)
    parser.add_argument("--timeout", type=float, default=30.0)
    return parser.parse_args(argv)


def selected_queries(functions_arg: str | None) -> list[dict[str, str]]:
    if not functions_arg:
        return list(H.QUERIES)
    names = [name.strip() for name in functions_arg.split(",") if name.strip()]
    unknown = [name for name in names if name not in H.QUERY_BY_NAME]
    if unknown:
        raise H.BenchError(f"unknown function(s) {unknown}; known: {sorted(H.QUERY_BY_NAME)}")
    return [H.QUERY_BY_NAME[name] for name in names]


def measure_latency(
    *,
    base_url: str,
    path: str,
    iterations: int,
    pid: int | None,
    timeout: float,
) -> dict[str, object]:
    latencies_ms: list[float] = []
    errors: list[str] = []
    cpu_before = H.process_cpu_seconds(pid) if pid else None
    for _ in range(iterations):
        try:
            elapsed, status, body = H.timed_get(base_url, path, timeout=timeout)
        except Exception as error:  # noqa: BLE001
            errors.append(f"request error: {error}")
            continue
        if status != 200:
            errors.append(f"HTTP {status}")
            continue
        try:
            H.parse_render_payload(body)
        except H.BenchError as error:
            errors.append(str(error))
            continue
        latencies_ms.append(elapsed * 1000.0)
    cpu_after = H.process_cpu_seconds(pid) if pid else None
    stats = H.summarize_samples(latencies_ms)
    cpu_seconds = (
        round(cpu_after - cpu_before, 4)
        if cpu_before is not None and cpu_after is not None
        else None
    )
    return {
        "iterations": iterations,
        "completed": len(latencies_ms),
        "errors": errors,
        "latency_ms": stats,
        "cpu_seconds": cpu_seconds,
        "cpu_ms_per_request": (
            round(cpu_seconds / len(latencies_ms) * 1000.0, 4)
            if cpu_seconds is not None and latencies_ms
            else None
        ),
    }


def measure_throughput(
    *,
    base_url: str,
    path: str,
    duration: float,
    concurrency: int,
    pid: int | None,
    timeout: float,
    prometheus_url: str | None,
    clickhouse_url: str,
    clickhouse_database: str,
    clickhouse_user: str,
    clickhouse_password: str,
    query_log_timeout: float,
) -> dict[str, object]:
    latencies_ms: list[float] = []
    errors: list[str] = []
    lock = threading.Lock()
    stop_at = time.monotonic() + duration
    stop_event = threading.Event()

    prom_before = (
        H.prometheus_scrape(prometheus_url) if prometheus_url else None
    )
    hist_before = (
        H.histogram_snapshot(prom_before, H.CH_QUERY_HIST) if prom_before else None
    )
    ch_queries_before = (
        H.counter_value(prom_before, H.CH_QUERIES_TOTAL) if prom_before else 0.0
    )
    ch_errors_before = (
        H.counter_value(prom_before, H.CH_QUERY_ERRORS_TOTAL) if prom_before else 0.0
    )
    http_before = (
        H.counter_value(prom_before, H.HTTP_REQUESTS_TOTAL) if prom_before else 0.0
    )
    query_errors_before = (
        H.counter_value(prom_before, H.QUERY_ERRORS_TOTAL) if prom_before else 0.0
    )
    cpu_before = H.process_cpu_seconds(pid) if pid else None
    sampler = H.RssSampler(pid) if pid else None
    if sampler:
        sampler.__enter__()
    wall_start = time.time()
    wall_start_micros = int(wall_start * 1_000_000)

    def worker() -> None:
        local_latencies: list[float] = []
        local_errors: list[str] = []
        while not stop_event.is_set():
            try:
                started = time.perf_counter()
                status, _, body = H.http_get(base_url, path, timeout=timeout)
                elapsed = time.perf_counter() - started
            except Exception as error:  # noqa: BLE001
                local_errors.append(f"request error: {error}")
                continue
            if status != 200:
                local_errors.append(f"HTTP {status}")
                continue
            try:
                H.parse_render_payload(body)
            except H.BenchError as error:
                local_errors.append(str(error))
                continue
            local_latencies.append(elapsed * 1000.0)
            if time.monotonic() >= stop_at:
                break
        with lock:
            latencies_ms.extend(local_latencies)
            errors.extend(local_errors)

    threads = [threading.Thread(target=worker, daemon=True) for _ in range(concurrency)]
    for thread in threads:
        thread.start()
    while time.monotonic() < stop_at:
        time.sleep(min(0.05, max(0.0, stop_at - time.monotonic())))
    stop_event.set()
    for thread in threads:
        thread.join(timeout=timeout + 5.0)
    wall_end = time.time()
    wall_end_micros = int(wall_end * 1_000_000)
    elapsed_seconds = max(wall_end - wall_start, 1e-9)
    if sampler:
        sampler.__exit__()
        sampled_peak_rss_mb = sampler.peak_mb
    else:
        sampled_peak_rss_mb = None
    cpu_after = H.process_cpu_seconds(pid) if pid else None
    cpu_seconds = (
        round(cpu_after - cpu_before, 4)
        if cpu_before is not None and cpu_after is not None
        else None
    )
    completed = len(latencies_ms)
    result: dict[str, object] = {
        "duration_seconds": round(elapsed_seconds, 4),
        "concurrency": concurrency,
        "completed": completed,
        "errors": errors,
        "throughput_req_s": round(completed / elapsed_seconds, 3),
        "latency_ms": H.summarize_samples(latencies_ms),
        "cpu_seconds": cpu_seconds,
        "cpu_ms_per_request": (
            round(cpu_seconds / completed * 1000.0, 4)
            if cpu_seconds is not None and completed
            else None
        ),
        "sampled_peak_rss_mb": sampled_peak_rss_mb,
    }
    if prometheus_url:
        prom_after = H.prometheus_scrape(prometheus_url)
        hist_after = H.histogram_snapshot(prom_after, H.CH_QUERY_HIST)
        ch_queries_delta = H.counter_value(prom_after, H.CH_QUERIES_TOTAL) - ch_queries_before
        ch_errors_delta = H.counter_value(prom_after, H.CH_QUERY_ERRORS_TOTAL) - ch_errors_before
        http_delta = H.counter_value(prom_after, H.HTTP_REQUESTS_TOTAL) - http_before
        query_errors_delta = (
            H.counter_value(prom_after, H.QUERY_ERRORS_TOTAL) - query_errors_before
        )
        expected_queries = int(round(max(0.0, ch_queries_delta)))
        query_stats = None
        if expected_queries > 0:
            query_stats = H.query_log_stats(
                clickhouse_url=clickhouse_url,
                database=clickhouse_database,
                user=clickhouse_user,
                password=clickhouse_password,
                start_micros=wall_start_micros,
                end_micros=wall_end_micros,
                expected_count=expected_queries,
                timeout=query_log_timeout,
            )
        if query_stats is None:
            hist_stats = H.histogram_delta(hist_before, hist_after)  # type: ignore[arg-type]
            hist_stats.update(
                {
                    "source": "prometheus_histogram",
                    "query_count": expected_queries,
                    "prometheus_query_count": expected_queries,
                }
            )
            query_stats = hist_stats
        result["clickhouse_query"] = query_stats
        result["prometheus"] = {
            "clickhouse_queries": expected_queries,
            "clickhouse_query_errors": int(round(max(0.0, ch_errors_delta))),
            "http_requests": int(round(max(0.0, http_delta))),
            "query_errors": int(round(max(0.0, query_errors_delta))),
        }
    return result


def warmup_and_verify(
    queries: list[dict[str, str]],
    oracle_url: str,
    subject_url: str,
    start: int,
    until: int,
    timeout: float,
    rounds: int = 2,
) -> dict[str, dict[str, object]]:
    verification: dict[str, dict[str, object]] = {}
    for query in queries:
        path = H.render_path(query["target"], start, until)
        oracle_payload = None
        subject_payload = None
        last_error = ""
        for _ in range(rounds):
            try:
                oracle_elapsed, oracle_status, oracle_body = H.timed_get(
                    oracle_url, path, timeout=timeout
                )
                subject_elapsed, subject_status, subject_body = H.timed_get(
                    subject_url, path, timeout=timeout
                )
            except Exception as error:  # noqa: BLE001
                last_error = str(error)
                continue
            if oracle_status != 200 or subject_status != 200:
                last_error = f"oracle HTTP {oracle_status}, subject HTTP {subject_status}"
                continue
            oracle_payload = H.parse_render_payload(oracle_body)
            subject_payload = H.parse_render_payload(subject_body)
            last_error = ""
            # Second pass both warms caches and confirms stability.
            del oracle_elapsed, subject_elapsed
        if oracle_payload is None or subject_payload is None:
            raise H.BenchError(
                f"warmup failed for {query['name']} ({query['target']}): {last_error}"
            )
        comparison = H.compare_render_payloads(oracle_payload, subject_payload)
        comparison["query"] = query["target"]
        verification[query["name"]] = comparison
    return verification


def run_workload(args: argparse.Namespace) -> int:
    budgets_doc = H.load_json_if_exists(args.budgets) or {}
    benchmark_budgets = {**DEFAULT_BENCHMARK, **budgets_doc.get("benchmark", {})}
    gate_budgets = {**DEFAULT_CI_GATE, **budgets_doc.get("ci_gate", {})}
    regression_budgets = {**DEFAULT_REGRESSION, **budgets_doc.get("regression", {})}

    runs = args.runs if args.runs is not None else int(benchmark_budgets["runs"])
    latency_iterations = (
        args.latency_iterations
        if args.latency_iterations is not None
        else int(benchmark_budgets["latency_iterations"])
    )
    throughput_seconds = (
        args.throughput_seconds
        if args.throughput_seconds is not None
        else float(benchmark_budgets["throughput_seconds"])
    )
    throughput_concurrency = (
        args.throughput_concurrency
        if args.throughput_concurrency is not None
        else int(benchmark_budgets["throughput_concurrency"])
    )
    if runs < 1 or latency_iterations < 1 or throughput_seconds <= 0 or throughput_concurrency < 1:
        raise H.BenchError("runs, iterations, throughput seconds and concurrency must be positive")

    queries = selected_queries(args.functions)
    server_cpus = H.parse_cpu_list(args.server_cpus)
    load_cpus = (
        H.parse_cpu_list(args.load_cpus)
        if args.load_cpus
        else H.load_cpus_for(server_cpus)
    )
    H.pin_current_process(load_cpus)

    oracle_python, oracle_pythonpath = H.resolve_oracle_defaults(args)
    if not args.subject_bin.exists():
        raise H.BenchError(f"missing subject binary: {args.subject_bin}")
    work_dir = H.prepare_work_dir(args.work_dir)
    oracle_dir = work_dir / "oracle"
    whisper_dir = oracle_dir / "whisper"
    storage_dir = oracle_dir / "storage"
    conf_dir = oracle_dir / "conf"
    pyth_dir = H.write_oracle_settings(oracle_dir, whisper_dir, storage_dir, conf_dir)

    anchor = H.make_anchor()
    start, until = H.query_window_from_dataset(anchor)
    _, series = H.build_dataset(anchor)
    print(
        f"bench start: {len(series)} series x {H.SLOTS} slots, window ({start}, {until}], "
        f"functions={[q['name'] for q in queries]}, runs={runs}",
        file=sys.stderr,
        flush=True,
    )

    H.migrate_oracle(oracle_python, pyth_dir, oracle_pythonpath, cwd=work_dir)
    H.seed_whisper(oracle_python, whisper_dir, series)
    print("seeded Whisper oracle data", file=sys.stderr, flush=True)
    seed_info = H.seed_clickhouse(
        args.clickhouse_url,
        args.clickhouse_database,
        args.clickhouse_table,
        series,
        args.clickhouse_user,
        args.clickhouse_password,
    )
    print(
        f"seeded ClickHouse: {seed_info['rows']} rows, {seed_info['series']} series",
        file=sys.stderr,
        flush=True,
    )

    oracle_process = None
    subject_process = None
    report: dict[str, object] = {}
    try:
        oracle_base = f"http://127.0.0.1:{args.oracle_port}"
        subject_base = f"http://127.0.0.1:{args.subject_port}"
        prometheus_url = f"http://127.0.0.1:{args.subject_prometheus_port}"
        oracle_process = H.start_oracle_and_wait(
            oracle_python=oracle_python,
            pyth_dir=pyth_dir,
            oracle_pythonpath=oracle_pythonpath,
            cwd=work_dir,
            port=args.oracle_port,
            server_cpus=server_cpus,
            log_path=work_dir / "oracle.log",
        )
        H.register_oracle_tags(oracle_base, list(H.TAGGED_METRICS))
        subject_process = H.start_subject_and_wait(
            binary=args.subject_bin,
            clickhouse_url=args.clickhouse_url,
            database=args.clickhouse_database,
            table=args.clickhouse_table,
            user=args.clickhouse_user,
            password=args.clickhouse_password,
            http_port=args.subject_port,
            prometheus_port=args.subject_prometheus_port,
            server_cpus=server_cpus,
            log_path=work_dir / "subject.log",
        )
        oracle_started_version = H.oracle_version(oracle_base)
        subject_started_version = H.http_get(subject_base, "/version")[2].decode(
            "utf-8", errors="replace"
        ).strip()
        clickhouse_info = H.clickhouse_info(
            args.clickhouse_url, args.clickhouse_user, args.clickhouse_password
        )
        subject_oracle_rss_baseline = {
            "oracle": H.process_rss_mb(oracle_process.pid),
            "subject": H.process_rss_mb(subject_process.pid),
        }
        print("servers ready; verifying responses", file=sys.stderr, flush=True)
        verification = warmup_and_verify(
            queries, oracle_base, subject_base, start, until, args.timeout
        )
        mismatched = [
            name for name, item in verification.items() if not item.get("matched")
        ]
        if mismatched:
            details = "; ".join(
                f"{name}: {verification[name]['differences'][:2]}" for name in mismatched
            )
            raise H.BenchError(f"oracle/subject response parity mismatch: {details}")
        print("parity verified for all queries", file=sys.stderr, flush=True)

        raw: dict[str, dict[str, list[dict[str, object]]]] = {
            query["name"]: {"oracle": [], "subject": []} for query in queries
        }
        loadavg_start = list(os.getloadavg())
        for run_index in range(runs):
            order = ["oracle", "subject"] if run_index % 2 == 0 else ["subject", "oracle"]
            print(
                f"run {run_index + 1}/{runs}: {order[0]} first",
                file=sys.stderr,
                flush=True,
            )
            for query in queries:
                path = H.render_path(query["target"], start, until)
                for target in order:
                    if target == "oracle":
                        base_url = oracle_base
                        pid = oracle_process.pid
                        prom_url = None
                    else:
                        base_url = subject_base
                        pid = subject_process.pid
                        prom_url = prometheus_url
                    latency = measure_latency(
                        base_url=base_url,
                        path=path,
                        iterations=latency_iterations,
                        pid=pid,
                        timeout=args.timeout,
                    )
                    throughput = measure_throughput(
                        base_url=base_url,
                        path=path,
                        duration=throughput_seconds,
                        concurrency=throughput_concurrency,
                        pid=pid,
                        timeout=args.timeout,
                        prometheus_url=prom_url,
                        clickhouse_url=args.clickhouse_url,
                        clickhouse_database=args.clickhouse_database,
                        clickhouse_user=args.clickhouse_user,
                        clickhouse_password=args.clickhouse_password,
                        query_log_timeout=args.query_log_timeout,
                    )
                    raw[query["name"]][target].append(
                        {"latency": latency, "throughput": throughput}
                    )
                    errors = latency["errors"] + throughput["errors"]  # type: ignore[operator]
                    if errors:
                        raise H.BenchError(
                            f"{target} errors for {query['name']}: {errors[:3]}"
                        )
        loadavg_end = list(os.getloadavg())

        oracle_peak_rss = H.process_peak_rss_mb(oracle_process.pid)
        subject_peak_rss = H.process_peak_rss_mb(subject_process.pid)
        oracle_cpu = H.process_cpu_seconds(oracle_process.pid)
        subject_cpu = H.process_cpu_seconds(subject_process.pid)

        scenarios: dict[str, object] = {}
        for query in queries:
            name = query["name"]
            oracle_runs = raw[name]["oracle"]
            subject_runs = raw[name]["subject"]

            def collect(
                runs_list: list[dict[str, object]],
                section: str,
                metric_path: list[str],
            ) -> dict[str, object]:
                values: list[float] = []
                for run in runs_list:
                    node: object = run[section]
                    for key in metric_path:
                        node = node[key]  # type: ignore[index]
                    values.append(float(node))
                return H.aggregate_runs(values)

            def build_target(runs_list: list[dict[str, object]]) -> dict[str, object]:
                summary: dict[str, object] = {
                    "latency_p50_ms": collect(runs_list, "latency", ["latency_ms", "p50"]),
                    "latency_p95_ms": collect(runs_list, "latency", ["latency_ms", "p95"]),
                    "latency_p99_ms": collect(runs_list, "latency", ["latency_ms", "p99"]),
                    "latency_mean_ms": collect(runs_list, "latency", ["latency_ms", "mean"]),
                    "throughput_req_s": collect(runs_list, "throughput", ["throughput_req_s"]),
                    "loaded_p50_ms": collect(runs_list, "throughput", ["latency_ms", "p50"]),
                    "loaded_p95_ms": collect(runs_list, "throughput", ["latency_ms", "p95"]),
                    "cpu_ms_per_request": collect(
                        runs_list, "throughput", ["cpu_ms_per_request"]
                    ),
                    "cpu_seconds": collect(runs_list, "throughput", ["cpu_seconds"]),
                    "completed_requests": sum(
                        int(run["throughput"]["completed"]) for run in runs_list  # type: ignore[index]
                    ),
                }
                return summary

            oracle_summary = build_target(oracle_runs)
            subject_summary = build_target(subject_runs)
            ch_query_runs = [
                run["throughput"]["clickhouse_query"]  # type: ignore[index]
                for run in subject_runs
            ]
            ch_p50 = H.aggregate_runs([float(r["p50_ms"]) for r in ch_query_runs if r.get("p50_ms") is not None])
            ch_p95 = H.aggregate_runs([float(r["p95_ms"]) for r in ch_query_runs if r.get("p95_ms") is not None])
            ch_p99 = H.aggregate_runs([float(r["p99_ms"]) for r in ch_query_runs if r.get("p99_ms") is not None])
            ch_mean = H.aggregate_runs([float(r["mean_ms"]) for r in ch_query_runs if r.get("mean_ms") is not None])
            subject_summary["clickhouse_query"] = {
                "p50_ms": ch_p50,
                "p95_ms": ch_p95,
                "p99_ms": ch_p99,
                "mean_ms": ch_mean,
                "query_count": H.aggregate_runs(
                    [float(r.get("query_count", 0)) for r in ch_query_runs]
                ),
                "sources": sorted({str(r.get("source")) for r in ch_query_runs}),
            }
            comparison = {
                "latency_p50_ratio": (
                    round(
                        float(subject_summary["latency_p50_ms"]["median"])  # type: ignore[index]
                        / float(oracle_summary["latency_p50_ms"]["median"]),  # type: ignore[index]
                        3,
                    )
                    if oracle_summary["latency_p50_ms"]["median"]  # type: ignore[index]
                    else None
                ),
                "latency_p95_ratio": (
                    round(
                        float(subject_summary["latency_p95_ms"]["median"])  # type: ignore[index]
                        / float(oracle_summary["latency_p95_ms"]["median"]),  # type: ignore[index]
                        3,
                    )
                    if oracle_summary["latency_p95_ms"]["median"]  # type: ignore[index]
                    else None
                ),
                "throughput_ratio": (
                    round(
                        float(subject_summary["throughput_req_s"]["median"])  # type: ignore[index]
                        / float(oracle_summary["throughput_req_s"]["median"]),  # type: ignore[index]
                        3,
                    )
                    if oracle_summary["throughput_req_s"]["median"]  # type: ignore[index]
                    else None
                ),
            }
            scenarios[name] = {
                "function": name,
                "target": query["target"],
                "verification": verification[name],
                "oracle": oracle_summary,
                "subject": subject_summary,
                "comparison": comparison,
                "raw_runs": {"oracle": oracle_runs, "subject": subject_runs},
            }

        environment = {
            "generated_at": H.now_iso(),
            "os": {
                "system": H.platform.system(),
                "release": H.platform.release(),
                "kernel": H.platform.release(),
                "machine": H.platform.machine(),
                "cpu_model": H.cpu_model(),
                "cpu_count": os.cpu_count(),
                "loadavg_start": loadavg_start,
                "loadavg_end": loadavg_end,
            },
            "python": H.platform.python_version(),
            "server_cpus": server_cpus,
            "load_cpus": load_cpus,
            "git": H.git_info(),
            "oracle": {
                "profile": "graphite-web",
                "endpoint_version": oracle_started_version,
                "python": oracle_python,
                "pythonpath": oracle_pythonpath,
                "settings": {
                    "DEFAULT_CACHE_DURATION": 0,
                    "FIND_CACHE_DURATION": 0,
                    "TAGDB_CACHE_DURATION": 0,
                    "CARBONLINK_HOSTS": [],
                    "STORAGE": "Whisper files (archive 60s x 1440 points)",
                },
            },
            "subject": {
                "path": str(args.subject_bin),
                "sha256": H.sha256_file(args.subject_bin),
                "endpoint_version": subject_started_version,
                "profile": "graphite-web",
            },
            "clickhouse": {
                "url": args.clickhouse_url,
                "database": args.clickhouse_database,
                "table": args.clickhouse_table,
                **clickhouse_info,
            },
            "processes": {
                "oracle_baseline_rss_mb": subject_oracle_rss_baseline["oracle"],
                "subject_baseline_rss_mb": subject_oracle_rss_baseline["subject"],
                "oracle_peak_rss_mb": oracle_peak_rss,
                "subject_peak_rss_mb": subject_peak_rss,
                "oracle_cpu_seconds_total": oracle_cpu,
                "subject_cpu_seconds_total": subject_cpu,
            },
        }

        summary = {
            "functions": [q["name"] for q in queries],
            "runs": runs,
            "oracle_peak_rss_mb": oracle_peak_rss,
            "subject_peak_rss_mb": subject_peak_rss,
            "all_parity_matched": all(
                bool(item.get("matched")) for item in verification.values()
            ),
            "total_requests": sum(
                int(scenarios[q["name"]]["oracle"]["completed_requests"])  # type: ignore[index]
                + int(scenarios[q["name"]]["subject"]["completed_requests"])  # type: ignore[index]
                for q in queries
            ),
        }

        report = {
            "schema": 1,
            "kind": "graphite-api-rs-benchmark",
            "generated_at": H.now_iso(),
            "environment": environment,
            "dataset": {
                "series": len(series),
                "slots_per_series": H.SLOTS,
                "step_seconds": H.STEP_SECONDS,
                "window_seconds": H.LOOKBACK_SECONDS,
                "anchor": anchor,
                "from": start,
                "until": until,
                "rows": seed_info["rows"],
                "series_names": {
                    "count": len(series),
                    "hosts": H.HOSTS,
                    "metrics_per_host": ["cpu", "memory", "requests"],
                    "extra": ["bench.gaps.value"] + H.TAGGED_METRICS,
                },
            },
            "configuration": {
                "runs": runs,
                "latency_iterations": latency_iterations,
                "throughput_seconds": throughput_seconds,
                "throughput_concurrency": throughput_concurrency,
                "timeout_seconds": args.timeout,
                "query_log_timeout_seconds": args.query_log_timeout,
                "budgets": str(args.budgets),
                "baseline": str(args.baseline) if args.baseline else None,
                "gate_enabled": bool(args.gate),
            },
            "reference": budgets_doc.get("reference"),
            "ordered_functions": [q["name"] for q in queries],
            "scenarios": scenarios,
            "summary": summary,
        }

        if args.gate:
            gate_result = evaluate_gate(
                report=report,
                queries=queries,
                gate_budgets=gate_budgets,
                regression_budgets=regression_budgets,
                baseline_path=args.baseline,
                subject_peak_rss_mb=subject_peak_rss,
            )
            report["gate"] = gate_result
        H.write_json(args.report, report)
        markdown = render_markdown(report)
        args.markdown.parent.mkdir(parents=True, exist_ok=True)
        args.markdown.write_text(markdown, encoding="utf-8")
        print(f"wrote {args.report} and {args.markdown}", file=sys.stderr, flush=True)
        exit_code = 0
        if args.gate and not report["gate"]["passed"]:  # type: ignore[index]
            failed = [
                check
                for check in report["gate"]["checks"]  # type: ignore[index]
                if not check["passed"]
            ]
            print(f"GATE FAILED: {len(failed)} check(s)", file=sys.stderr)
            for check in failed[:20]:
                print(
                    f"  - {check['scope']} {check['metric']}: {check['detail']}",
                    file=sys.stderr,
                )
            exit_code = 1
        return exit_code
    finally:
        H.cleanup_process(oracle_process)
        H.cleanup_process(subject_process)


def _median(scenario: dict[str, object], target: str, metric: str) -> float | None:
    summary = scenario.get(target)
    if not isinstance(summary, dict):
        return None
    node = summary.get(metric)
    if node is None:
        return None
    if isinstance(node, dict):
        return node.get("median")  # type: ignore[return-value]
    return None


def _nested_median(scenario: dict[str, object], target: str, path: list[str]) -> float | None:
    summary = scenario.get(target)
    if not isinstance(summary, dict):
        return None
    node: object = summary
    for key in path:
        if not isinstance(node, dict) or key not in node:
            return None
        node = node[key]
    if isinstance(node, dict) and "median" in node:
        return node["median"]  # type: ignore[return-value]
    return None


def evaluate_gate(
    *,
    report: dict[str, object],
    queries: list[dict[str, str]],
    gate_budgets: dict[str, object],
    regression_budgets: dict[str, object],
    baseline_path: pathlib.Path | None,
    subject_peak_rss_mb: float | None,
) -> dict[str, object]:
    checks: list[dict[str, object]] = []
    scenarios: dict[str, object] = report["scenarios"]  # type: ignore[assignment]

    def add_check(
        *,
        name: str,
        scope: str,
        metric: str,
        current: float | None,
        threshold: float | None,
        passed: bool,
        detail: str,
        baseline: float | None = None,
        change_pct: float | None = None,
    ) -> None:
        checks.append(
            {
                "name": name,
                "scope": scope,
                "metric": metric,
                "baseline": baseline,
                "current": current,
                "change_pct": change_pct,
                "threshold": threshold,
                "passed": bool(passed),
                "detail": detail,
            }
        )

    # Parity and error checks.
    for query in queries:
        scenario = scenarios[query["name"]]
        verification = scenario["verification"]
        matched = bool(verification.get("matched"))
        add_check(
            name="parity",
            scope=query["name"],
            metric="response_parity",
            current=1.0 if matched else 0.0,
            threshold=1.0,
            passed=matched,
            detail=(
                f"series {verification.get('oracle_series')}/{verification.get('subject_series')}, "
                f"max_abs_diff={verification.get('max_abs_diff')}"
                if matched
                else f"mismatch: {verification.get('differences')}"
            ),
        )
        oracle = scenario["oracle"]
        subject = scenario["subject"]
        subject_p95 = _median(scenario, "subject", "latency_p95_ms")
        oracle_p95 = _median(scenario, "oracle", "latency_p95_ms")
        subject_throughput = _median(scenario, "subject", "throughput_req_s")
        ch_p95 = _nested_median(scenario, "subject", ["clickhouse_query", "p95_ms"])
        ch_mean = _nested_median(scenario, "subject", ["clickhouse_query", "mean_ms"])
        errors = 0
        for target in ("oracle", "subject"):
            for run in scenario["raw_runs"][target]:
                errors += len(run["latency"]["errors"]) + len(run["throughput"]["errors"])
                if "prometheus" in run["throughput"]:
                    errors += int(run["throughput"]["prometheus"].get("clickhouse_query_errors", 0))
        add_check(
            name="errors",
            scope=query["name"],
            metric="request_and_clickhouse_errors",
            current=float(errors),
            threshold=0.0,
            passed=errors == 0,
            detail=f"{errors} errors across both targets",
        )

        max_p95 = gate_budgets.get("max_subject_latency_p95_ms")
        if max_p95:
            limit = float(max_p95)
            add_check(
                name="absolute_latency",
                scope=query["name"],
                metric="subject_latency_p95_ms",
                current=subject_p95,
                threshold=limit,
                passed=subject_p95 is not None and subject_p95 <= limit,
                detail=f"{subject_p95} ms <= {limit} ms",
            )
        max_ratio = gate_budgets.get("max_subject_latency_p95_ratio_vs_oracle")
        if max_ratio:
            limit = float(max_ratio)
            ratio = (
                subject_p95 / oracle_p95
                if subject_p95 is not None and oracle_p95 not in (None, 0)
                else None
            )
            add_check(
                name="relative_latency",
                scope=query["name"],
                metric="subject_over_oracle_latency_p95",
                current=round(ratio, 3) if ratio is not None else None,
                threshold=limit,
                passed=ratio is not None and ratio <= limit,
                detail=f"{round(ratio, 3) if ratio else ratio}x <= {limit}x",
            )
        min_throughput = gate_budgets.get("min_subject_throughput_req_s")
        if min_throughput:
            floor = float(min_throughput)
            add_check(
                name="absolute_throughput",
                scope=query["name"],
                metric="subject_throughput_req_s",
                current=subject_throughput,
                threshold=floor,
                passed=subject_throughput is not None and subject_throughput >= floor,
                detail=f"{subject_throughput} req/s >= {floor} req/s",
            )
        ch_p95_limit = gate_budgets.get("max_subject_clickhouse_query_p95_ms")
        if ch_p95_limit and ch_p95 is not None:
            limit = float(ch_p95_limit)
            add_check(
                name="clickhouse_query_latency",
                scope=query["name"],
                metric="subject_clickhouse_query_p95_ms",
                current=ch_p95,
                threshold=limit,
                passed=ch_p95 <= limit,
                detail=f"{ch_p95} ms <= {limit} ms",
            )
        ch_mean_limit = gate_budgets.get("max_subject_clickhouse_query_mean_ms")
        if ch_mean_limit and ch_mean is not None:
            limit = float(ch_mean_limit)
            add_check(
                name="clickhouse_query_mean",
                scope=query["name"],
                metric="subject_clickhouse_query_mean_ms",
                current=ch_mean,
                threshold=limit,
                passed=ch_mean <= limit,
                detail=f"{ch_mean} ms <= {limit} ms",
            )

    rss_limit = gate_budgets.get("max_subject_peak_rss_mb")
    if rss_limit and subject_peak_rss_mb is not None:
        limit = float(rss_limit)
        add_check(
            name="peak_rss",
            scope="subject",
            metric="subject_peak_rss_mb",
            current=subject_peak_rss_mb,
            threshold=limit,
            passed=subject_peak_rss_mb <= limit,
            detail=f"{subject_peak_rss_mb} MB <= {limit} MB",
        )

    # Regression checks against published baseline.
    baseline_report = H.load_json_if_exists(baseline_path)
    if baseline_path and baseline_report is None:
        add_check(
            name="baseline",
            scope="baseline",
            metric="baseline_file",
            current=None,
            threshold=None,
            passed=False,
            detail=f"baseline file not found: {baseline_path}",
        )
    elif baseline_report:
        baseline_scenarios = baseline_report.get("scenarios", {})
        for query in queries:
            name = query["name"]
            if name not in baseline_scenarios:
                continue
            base_scenario = baseline_scenarios[name]
            current_scenario = scenarios[name]
            baseline_metrics = [
                (
                    "latency_p95_ms",
                    ["subject", "latency_p95_ms"],
                    "latency_p95_increase_pct",
                    "max",
                ),
                (
                    "latency_p50_ms",
                    ["subject", "latency_p50_ms"],
                    "latency_p50_increase_pct",
                    "max",
                ),
                (
                    "throughput_req_s",
                    ["subject", "throughput_req_s"],
                    "throughput_drop_pct",
                    "min",
                ),
                (
                    "cpu_ms_per_request",
                    ["subject", "cpu_ms_per_request"],
                    "cpu_ms_per_request_increase_pct",
                    "max",
                ),
                (
                    "clickhouse_query_p95_ms",
                    ["subject", "clickhouse_query", "p95_ms"],
                    "clickhouse_query_p95_increase_pct",
                    "max",
                ),
            ]
            for metric_name, path, budget_key, direction in baseline_metrics:
                baseline_value = _nested_median(base_scenario, path[0], path[1:])
                current_value = _nested_median(current_scenario, path[0], path[1:])
                limit_pct = regression_budgets.get(budget_key)
                if baseline_value is None or current_value is None or limit_pct is None:
                    continue
                limit = float(limit_pct)
                if direction == "max":
                    threshold = baseline_value * (1.0 + limit / 100.0)
                    passed = current_value <= threshold
                else:
                    threshold = baseline_value * (1.0 - limit / 100.0)
                    passed = current_value >= threshold
                change = H.pct_change(current_value, baseline_value)
                add_check(
                    name="regression",
                    scope=name,
                    metric=metric_name,
                    current=current_value,
                    baseline=baseline_value,
                    change_pct=round(change, 2) if change is not None else None,
                    threshold=round(threshold, 3),
                    passed=passed,
                    detail=(
                        f"baseline={baseline_value}, current={current_value}, "
                        f"change={round(change, 2) if change is not None else None}%, "
                        f"limit={limit}% ({'>=' if direction == 'min' else '<='} {round(threshold, 3)})"
                    ),
                )
        baseline_peak = baseline_scenario_peak_rss(baseline_report)
        limit_pct = regression_budgets.get("peak_rss_increase_pct")
        if baseline_peak is not None and subject_peak_rss_mb is not None and limit_pct is not None:
            limit = float(limit_pct)
            threshold = baseline_peak * (1.0 + limit / 100.0)
            change = H.pct_change(subject_peak_rss_mb, baseline_peak)
            add_check(
                name="regression",
                scope="subject",
                metric="peak_rss_mb",
                current=subject_peak_rss_mb,
                baseline=baseline_peak,
                change_pct=round(change, 2) if change is not None else None,
                threshold=round(threshold, 3),
                passed=subject_peak_rss_mb <= threshold,
                detail=(
                    f"baseline={baseline_peak}, current={subject_peak_rss_mb}, "
                    f"limit=+{limit}%"
                ),
            )
    elif baseline_path:
        pass

    failed = [check for check in checks if not check["passed"]]
    return {
        "enabled": True,
        "passed": not failed,
        "checks_total": len(checks),
        "checks_failed": len(failed),
        "checks": checks,
        "budgets": {
            "ci_gate": gate_budgets,
            "regression": regression_budgets,
            "baseline": str(baseline_path) if baseline_path else None,
        },
    }


def baseline_scenario_peak_rss(report: dict[str, object]) -> float | None:
    summary = report.get("summary")
    if isinstance(summary, dict):
        value = summary.get("subject_peak_rss_mb")
        if value is not None:
            return float(value)
    environment = report.get("environment")
    if isinstance(environment, dict):
        processes = environment.get("processes")
        if isinstance(processes, dict) and processes.get("subject_peak_rss_mb") is not None:
            return float(processes["subject_peak_rss_mb"])
    return None


def _fmt_nested(scenario: dict[str, object], target: str, path: list[str]) -> str:
    value = _nested_median(scenario, target, path)
    return "n/a" if value is None else f"{value:.2f}"


def _fmt_range(scenario: dict[str, object], target: str, path: list[str]) -> str:
    node: object = scenario[target]
    for key in path:
        node = node[key]  # type: ignore[index]
    if not isinstance(node, dict):
        return "n/a"
    return f"{node['median']:.2f} ({node['min']:.2f}–{node['max']:.2f})"


def render_markdown(report: dict[str, object]) -> str:
    env = report["environment"]
    dataset = report["dataset"]
    config = report["configuration"]
    ordered = report["ordered_functions"]
    scenarios = report["scenarios"]
    summary = report["summary"]
    git = env["git"]
    lines: list[str] = []
    lines.append("# graphite-api-rs query/render benchmark")
    lines.append("")
    dirty = "dirty" if git.get("dirty") else "clean"
    lines.append(
        f"Generated {report['generated_at']} from `graphite-api-rs` commit "
        f"`{git.get('commit')}` ({dirty})."
    )
    lines.append("")
    oracle_version = env["oracle"].get("endpoint_version") or "unknown"
    lines.append(
        f"Oracle: graphite-web 1.1.10 (endpoint version `{oracle_version}`) reading Whisper; "
        f"subject: `graphite-api-rs` reading ClickHouse "
        f"{env['clickhouse']['version']} at `{env['clickhouse']['url']}` "
        f"(database `{env['clickhouse']['database']}`, table `{env['clickhouse']['table']}`)."
    )
    lines.append("")
    lines.append(
        f"Machine: {env['os']['cpu_model']}, {env['os']['cpu_count']} CPUs, kernel "
        f"{env['os']['release']}, Python {env['python']}; server processes pinned to CPUs "
        f"{env['server_cpus']}; load generator pinned to CPUs {env['load_cpus']}."
    )
    lines.append("")
    lines.append(
        "Both servers received identical deterministic render queries over the same "
        "6-hour / 60-second grid dataset (63 series, 360 slots, 22,590 stored points). "
        "Response parity is verified before measurement. Repeats alternate server order; "
        "values shown are medians (min–max) over "
        f"{config['runs']} repeats unless noted. Query latency uses a fresh loopback TCP "
        "connection per request; throughput is closed-loop with "
        f"{config['throughput_concurrency']} concurrent clients for "
        f"{config['throughput_seconds']} s per function."
    )
    lines.append("")
    lines.append("**Storage boundary:** the oracle renders from local Whisper files inside the "
                 "Python process; the subject renders from ClickHouse over HTTP. Query latency, "
                 "throughput, and CPU therefore compare the complete render paths over different "
                 "storage engines, not two identical storage backends. ClickHouse query latency "
                 "is subject-only (not a Go/Python-vs-Rust comparison). Graphite-web caches are "
                 "disabled (`DEFAULT_CACHE_DURATION=0`, `FIND_CACHE_DURATION=0`, "
                 "`TAGDB_CACHE_DURATION=0`) so both servers compute every request.")
    lines.append("")
    lines.append("## Environment")
    lines.append("")
    settings = env["clickhouse"].get("settings", {})
    lines.append("```text")
    lines.append(f"server CPUs:    {env['server_cpus']}")
    lines.append(f"load CPUs:      {env['load_cpus']}")
    lines.append(f"repeats:        {config['runs']}")
    lines.append(
        f"latency iters:  {config['latency_iterations']} per function per server per repeat"
    )
    lines.append(
        f"throughput:     {config['throughput_concurrency']} clients x "
        f"{config['throughput_seconds']} s per function per server per repeat"
    )
    lines.append(f"loadavg start:  {env['os']['loadavg_start']}")
    lines.append(f"loadavg end:    {env['os']['loadavg_end']}")
    lines.append(
        f"oracle:         graphite-web endpoint={oracle_version}, python={env['oracle']['python']}, "
        f"Whisper archive=60s x 1440 (24h)"
    )
    lines.append(
        f"subject:        graphite-api-rs {env['subject'].get('endpoint_version')} "
        f"sha256={env['subject']['sha256'][:16]}…"
    )
    lines.append(f"clickhouse:     {env['clickhouse']['version']} query_log={env['clickhouse'].get('query_log')}")
    lines.append(f"CH settings:    {json.dumps(settings, sort_keys=True)}")
    lines.append(
        f"process RSS:    oracle baseline={env['processes']['oracle_baseline_rss_mb']} MB "
        f"peak={env['processes']['oracle_peak_rss_mb']} MB; "
        f"subject baseline={env['processes']['subject_baseline_rss_mb']} MB "
        f"peak={env['processes']['subject_peak_rss_mb']} MB"
    )
    lines.append(f"dataset:        {dataset['series']} series, {dataset['slots_per_series']} slots, "
                 f"rows={dataset['rows']}, window=({dataset['from']}, {dataset['until']}]")
    lines.append("```")
    lines.append("")
    lines.append("## Summary by function")
    lines.append("")
    lines.append(
        "Latency is sequential p50/p95 in ms; throughput is requests/s; ClickHouse query "
        "p50/p95 is ms per SELECT issued by the subject during the throughput phase."
    )
    lines.append("")
    lines.append(
        "| Function | Oracle p50 / p95 ms | Subject p50 / p95 ms | Latency p95 ratio | "
        "Oracle req/s | Subject req/s | Subject CH query p50 / p95 ms | Parity |"
    )
    lines.append("| --- | --- | --- | --- | --- | --- | --- | --- |")
    for name in ordered:
        scenario = scenarios[name]
        oracle_p50 = _fmt_range(scenario, "oracle", ["latency_p50_ms"])
        oracle_p95 = _fmt_range(scenario, "oracle", ["latency_p95_ms"])
        subject_p50 = _fmt_range(scenario, "subject", ["latency_p50_ms"])
        subject_p95 = _fmt_range(scenario, "subject", ["latency_p95_ms"])
        oracle_rps = _fmt_range(scenario, "oracle", ["throughput_req_s"])
        subject_rps = _fmt_range(scenario, "subject", ["throughput_req_s"])
        ch_p50 = _fmt_nested(scenario, "subject", ["clickhouse_query", "p50_ms"])
        ch_p95 = _fmt_nested(scenario, "subject", ["clickhouse_query", "p95_ms"])
        ratio = scenario["comparison"].get("latency_p95_ratio")
        parity = "match" if scenario["verification"].get("matched") else "MISMATCH"
        lines.append(
            f"| `{name}` | {oracle_p50} / {oracle_p95} | {subject_p50} / {subject_p95} | "
            f"{ratio if ratio is not None else 'n/a'}x | {oracle_rps} | {subject_rps} | "
            f"{ch_p50} / {ch_p95} | {parity} |"
        )
    lines.append("")
    lines.append("## Per-function details")
    lines.append("")
    lines.append(
        "| Function | Oracle loaded p95 ms | Subject loaded p95 ms | Oracle CPU ms/req | "
        "Subject CPU ms/req | Subject CH query p99 ms | Subject CH queries/run | Verification |"
    )
    lines.append("| --- | --- | --- | --- | --- | --- | --- | --- |")
    for name in ordered:
        scenario = scenarios[name]
        oracle_loaded = _fmt_nested(scenario, "oracle", ["loaded_p95_ms"])
        subject_loaded = _fmt_nested(scenario, "subject", ["loaded_p95_ms"])
        oracle_cpu = _fmt_nested(scenario, "oracle", ["cpu_ms_per_request"])
        subject_cpu = _fmt_nested(scenario, "subject", ["cpu_ms_per_request"])
        ch_p99 = _fmt_nested(scenario, "subject", ["clickhouse_query", "p99_ms"])
        ch_count = _fmt_nested(scenario, "subject", ["clickhouse_query", "query_count"])
        verification = scenario["verification"]
        lines.append(
            f"| `{name}` | {oracle_loaded} | {subject_loaded} | {oracle_cpu} | "
            f"{subject_cpu} | {ch_p99} | {ch_count} | "
            f"{verification.get('oracle_series')}/{verification.get('subject_series')} series, "
            f"{verification.get('points_compared')} pts, max diff "
            f"{verification.get('max_abs_diff')} |"
        )
    lines.append("")
    lines.append(
        f"All {len(summary['functions'])} functions matched oracle output "
        f"({summary['total_requests']} measured requests total). "
        "ClickHouse query timing source(s): "
        + ", ".join(
            sorted(
                {
                    str(source)
                    for name in ordered
                    for source in scenarios[name]["subject"]["clickhouse_query"].get("sources", [])
                }
            )
        )
        + ". `system.query_log` uses exact quantiles of SELECT `query_duration_ms`; the "
        "Prometheus histogram fallback interpolates the shared `brownfield_graphite_api_"
        "clickhouse_query_duration_seconds` buckets."
    )
    lines.append("")
    if "gate" in report:
        gate = report["gate"]
        lines.append("## Gate")
        lines.append("")
        lines.append(
            f"**{'PASS' if gate['passed'] else 'FAIL'}** — "
            f"{gate['checks_total'] - gate['checks_failed']}/{gate['checks_total']} checks passed."
        )
        lines.append("")
        failed = [check for check in gate["checks"] if not check["passed"]]
        if failed:
            lines.append("Failed checks:")
            lines.append("")
            for check in failed:
                lines.append(
                    f"- `{check['name']}` `{check['scope']}` `{check['metric']}`: {check['detail']}"
                )
            lines.append("")
        regression_checks = [check for check in gate["checks"] if check["name"] == "regression"]
        if regression_checks:
            lines.append("### Regression vs baseline")
            lines.append("")
            lines.append("| Scope | Metric | Baseline | Current | Change % | Threshold | Status |")
            lines.append("| --- | --- | --- | --- | --- | --- | --- |")
            for check in regression_checks:
                lines.append(
                    f"| `{check['scope']}` | `{check['metric']}` | {check['baseline']} | "
                    f"{check['current']} | {check['change_pct']} | {check['threshold']} | "
                    f"{'PASS' if check['passed'] else 'FAIL'} |"
                )
            lines.append("")
    lines.append("## Notes")
    lines.append("")
    lines.append(
        "- Graphite-web's `runserver` is threaded; `graphite-api-rs`'s `tiny_http` server "
        "handles requests on one thread. Throughput reflects the implementations as shipped."
    )
    lines.append(
        "- Each subject render performs a ClickHouse metadata query plus data fetch "
        "query(ies); ClickHouse query counts and latencies include both."
    )
    lines.append(
        "- Numbers describe the recorded shared sandbox host and configuration, not a "
        "production SLA. See `bench/README.md` for caveats and baseline reproducibility."
    )
    lines.append("")
    return "\n".join(lines)


def main(argv: list[str] | None = None) -> int:
    args = parse_args(argv)
    try:
        return run_workload(args)
    except H.BenchError as error:
        print(f"benchmark failed: {error}", file=sys.stderr)
        return 2


if __name__ == "__main__":
    raise SystemExit(main())

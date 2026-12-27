#!/usr/bin/env python3
"""graphite-api-rs soak: sustained query load, retention/window probes, restart.

Phases:
  1. sustained       fixed-rate open-loop mixed render traffic with RSS/CPU and
                     Prometheus/ClickHouse error monitoring
  2. retention       Graphite window/retention probes against the API contract:
                     in-window marker returned, stale point outside the active
                     window hidden, future point clipped, from-exclusive grid
                     boundary, and MAX_RANGE_SECONDS rejection
  3. restart         SIGTERM stop, verify ClickHouse data unchanged while
                     stopped, restart on the same database/ports, compare
                     canonical responses, and run a post-restart load phase
  4. post checks     repeat all retention/window probes and verify final row
                     statistics are unchanged

The API is read-only: effective 24h ingest retention is enforced by ingest and
covered by the go-carbon-rs soak (BRO-19 counterpart). This soak verifies the
API's query-time window, future-clipping, and range bounds plus data stability
across restart.

Writes bench/results/soak-latest.json and .md and exits non-zero if any
assertion fails. See bench/README.md for methodology.
"""

from __future__ import annotations

import argparse
import json
import os
import pathlib
import platform
import statistics
import sys
import threading
import time

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
import harness as H  # noqa: E402

DEFAULT_SUBJECT = H.ROOT / "target/release/graphite-api"
DEFAULT_REPORT = H.ROOT / "bench/results/soak-latest.json"
DEFAULT_MARKDOWN = H.ROOT / "bench/results/soak-latest.md"
DEFAULT_BUDGETS = H.ROOT / "bench/budgets.json"
DEFAULT_WORK_DIR = H.ROOT / "target/soak-work"

DEFAULT_SOAK: dict[str, object] = {
    "duration_seconds": 180.0,
    "rate_req_s": 40.0,
    "concurrency": 4,
    "post_restart_seconds": 10.0,
    "sample_interval_seconds": 5.0,
    "stop_timeout_seconds": 10.0,
    "max_peak_rss_mb": 128.0,
    "max_rss_growth_mb": 32.0,
    "max_sustained_p95_ms": 500.0,
    "max_query_errors": 0,
    "max_http_errors": 0,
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
    parser.add_argument("--clickhouse-database", default="graphite_bench_soak")
    parser.add_argument("--clickhouse-table", default="metrics")
    parser.add_argument("--subject-port", type=int, default=18280)
    parser.add_argument("--subject-prometheus-port", type=int, default=19212)
    parser.add_argument("--server-cpus", default="0,1")
    parser.add_argument("--load-cpus", default=None)
    parser.add_argument("--work-dir", type=pathlib.Path, default=DEFAULT_WORK_DIR)
    parser.add_argument("--duration", type=float, default=None)
    parser.add_argument("--rate", type=float, default=None)
    parser.add_argument("--concurrency", type=int, default=None)
    parser.add_argument("--post-restart-seconds", type=float, default=None)
    parser.add_argument("--sample-interval", type=float, default=None)
    parser.add_argument("--stop-timeout", type=float, default=None)
    parser.add_argument("--budgets", type=pathlib.Path, default=DEFAULT_BUDGETS)
    parser.add_argument("--report", type=pathlib.Path, default=DEFAULT_REPORT)
    parser.add_argument("--markdown", type=pathlib.Path, default=DEFAULT_MARKDOWN)
    parser.add_argument("--timeout", type=float, default=30.0)
    return parser.parse_args(argv)


def expected_shape(name: str) -> tuple[int, int]:
    if name == "summarize":
        return 1, 37
    if name == "seriesByTag":
        return 2, 720
    return 1, H.SLOTS


def validate_payload(name: str, payload: list[dict[str, object]]) -> str | None:
    expected_series, expected_points = expected_shape(name)
    if len(payload) != expected_series:
        return f"{name}: expected {expected_series} series, got {len(payload)}"
    points = 0
    for item in payload:
        datapoints = item.get("datapoints")
        if not isinstance(datapoints, list):
            return f"{name}: series datapoints is not a list"
        points += len(datapoints)
    if points != expected_points:
        return f"{name}: expected {expected_points} points, got {points}"
    return None


def build_soak_dataset(
    anchor: int, now: int
) -> tuple[int, dict[str, list[tuple[int, float]]], dict[str, int]]:
    start, series = H.build_dataset(anchor)
    markers = {
        "bench.soak.marker": [(anchor - 60, 100.0), (anchor, 200.0)],
        "bench.soak.old": [(anchor - 25 * 3600, 42.0)],
        "bench.soak.future": [(now + 1800, 777.0)],
    }
    series.update(markers)
    extra = {
        "anchor": anchor,
        "from": start,
        "until": anchor,
        "now": now,
        "stale_timestamp": anchor - 25 * 3600,
        "future_timestamp": now + 1800,
    }
    return start, series, extra


def probe_once(
    base_url: str,
    query_path: str,
    timeout: float,
) -> tuple[int, list[dict[str, object]] | None, str]:
    try:
        _, status, body = H.timed_get(base_url, query_path, timeout=timeout)
    except Exception as error:  # noqa: BLE001
        return 0, None, f"request error: {error}"
    if status != 200:
        return status, None, body.decode("utf-8", errors="replace")[:400]
    try:
        payload = H.parse_render_payload(body)
    except H.BenchError as error:
        return status, None, str(error)
    return status, payload, ""


def marker_probe(name: str, payload: list[dict[str, object]] | None, expected: list[tuple[int, float]]) -> dict[str, object]:
    if payload is None:
        return {"name": name, "passed": False, "detail": "no payload"}
    if len(payload) != 1:
        return {
            "name": name,
            "passed": False,
            "detail": f"expected 1 series, got {len(payload)}",
        }
    points = payload[0].get("datapoints", [])
    actual = [(int(ts), float(value)) for value, ts in points]  # type: ignore[union-attr]
    passed = len(actual) == len(expected) and all(
        ts == expected_ts and abs(value - expected_value) < 1e-9
        for (ts, value), (expected_ts, expected_value) in zip(actual, expected)
    )
    return {
        "name": name,
        "passed": passed,
        "expected": [{"timestamp": ts, "value": value} for ts, value in expected],
        "actual": [{"timestamp": ts, "value": value} for ts, value in actual],
        "detail": "ok" if passed else f"expected {expected}, got {actual}",
    }


def _all_null(series_list: list[dict[str, object]] | None) -> bool:
    if series_list is None:
        return False
    if not series_list:
        return True
    for series in series_list:
        if not isinstance(series, dict):
            return False
        points = series.get("datapoints", [])
        if not isinstance(points, list) or not points:
            return False
        for point in points:
            if not isinstance(point, list) or len(point) < 2 or point[0] is not None:
                return False
    return True


def future_point_clipped_ok(
    status: int, payload: list[dict[str, object]] | None
) -> bool:
    # Contract v0.3.0 (BRO-49): DROP-API-02 renders an existing series over a
    # window with no stored samples as the aligned all-null grid, while
    # DROP-TIME-03 keeps the future-dated point hidden. Accept [] or all-null
    # series, and fail on any non-null value (including the future point 777).
    return status == 200 and _all_null(payload)


def run_retention_probes(
    *,
    base_url: str,
    start: int,
    anchor: int,
    now: int,
    timeout: float,
) -> dict[str, object]:
    probes: list[dict[str, object]] = []

    status, payload, detail = probe_once(
        base_url,
        H.render_path("bench.soak.marker", anchor - 120, anchor),
        timeout,
    )
    probe = marker_probe(
        "active_in_window",
        payload if status == 200 else None,
        [(anchor - 60, 100.0), (anchor, 200.0)],
    )
    if status != 200:
        probe["passed"] = False
        probe["detail"] = f"HTTP {status}: {detail}"
    probes.append(probe)

    status, payload, detail = probe_once(
        base_url,
        H.render_path("bench.soak.marker", anchor - 60, anchor),
        timeout,
    )
    probe = marker_probe(
        "from_is_exclusive",
        payload if status == 200 else None,
        [(anchor, 200.0)],
    )
    if status != 200:
        probe["passed"] = False
        probe["detail"] = f"HTTP {status}: {detail}"
    probes.append(probe)

    status, payload, detail = probe_once(
        base_url,
        H.render_path("bench.soak.marker", anchor - 120, anchor - 60),
        timeout,
    )
    probe = marker_probe(
        "until_is_inclusive",
        payload if status == 200 else None,
        [(anchor - 60, 100.0)],
    )
    if status != 200:
        probe["passed"] = False
        probe["detail"] = f"HTTP {status}: {detail}"
    probes.append(probe)

    status, payload, detail = probe_once(
        base_url,
        H.render_path("bench.soak.old", anchor - 120, anchor),
        timeout,
    )
    # Contract v0.3.0 (BRO-49): an existing series over a window with no stored
    # samples renders the aligned all-null grid, so absence of the stale value
    # is shown by either [] or an all-null series (never the 25h-old value 42).
    passed = status == 200 and _all_null(payload)
    probes.append(
        {
            "name": "stale_point_outside_active_window",
            "passed": passed,
            "status": status,
            "detail": (
                "stale 25h-old point not visible in active 6h window"
                if passed
                else f"HTTP {status}, payload={payload}, {detail}"
            ),
        }
    )

    status, payload, detail = probe_once(
        base_url,
        H.render_path("bench.soak.future", now - 300, now + 3600),
        timeout,
    )
    passed = future_point_clipped_ok(status, payload)
    probes.append(
        {
            "name": "future_point_clipped",
            "passed": passed,
            "status": status,
            "detail": (
                "future-dated point hidden by render future clipping; "
                "response is [] or an all-null series"
                if passed
                else f"HTTP {status}, payload={payload}, {detail}"
            ),
        }
    )

    status, payload, detail = probe_once(
        base_url,
        H.render_path("bench.soak.marker", now - 32 * 86400, now),
        timeout,
    )
    passed = status == 400 and "MAX_RANGE_SECONDS" in detail
    probes.append(
        {
            "name": "range_cap_rejected",
            "passed": passed,
            "status": status,
            "detail": (
                "request exceeding MAX_RANGE_SECONDS rejected with 400"
                if passed
                else f"HTTP {status}: {detail}"
            ),
        }
    )

    return {
        "passed": all(bool(probe["passed"]) for probe in probes),
        "probes": probes,
    }


def capture_canonical_responses(
    base_url: str, start: int, until: int, timeout: float
) -> dict[str, list[dict[str, object]]]:
    responses: dict[str, list[dict[str, object]]] = {}
    for name in ["raw", "sumSeries", "movingAverage", "seriesByTag"]:
        query = H.QUERY_BY_NAME[name]
        status, payload, detail = probe_once(
            base_url, H.render_path(query["target"], start, until), timeout
        )
        if status != 200 or payload is None:
            raise H.BenchError(f"canonical probe {name} failed: HTTP {status} {detail}")
        responses[name] = payload
    return responses


def run_load_phase(
    *,
    name: str,
    base_url: str,
    prometheus_url: str,
    clickhouse_url: str,
    clickhouse_database: str,
    clickhouse_user: str,
    clickhouse_password: str,
    rate: float,
    duration: float,
    concurrency: int,
    timeout: float,
    pid: int,
    sample_interval: float,
    start: int,
    until: int,
) -> dict[str, object]:
    total = max(1, int(round(rate * duration)))
    queries = H.QUERIES
    request_paths = {
        query["name"]: H.render_path(query["target"], start, until) for query in queries
    }

    latencies_ms: list[float] = []
    errors: list[str] = []
    shape_errors: list[str] = []
    schedule_lags_ms: list[float] = []
    lock = threading.Lock()
    next_index = 0
    abort = threading.Event()

    prom_before = H.prometheus_scrape(prometheus_url)
    hist_before = H.histogram_snapshot(prom_before, H.CH_QUERY_HIST)
    counters_before = {
        "clickhouse_queries": H.counter_value(prom_before, H.CH_QUERIES_TOTAL),
        "clickhouse_query_errors": H.counter_value(prom_before, H.CH_QUERY_ERRORS_TOTAL),
        "http_requests": H.counter_value(prom_before, H.HTTP_REQUESTS_TOTAL),
        "http_errors": H.counter_value(prom_before, H.HTTP_ERRORS_TOTAL),
        "query_errors": H.counter_value(prom_before, H.QUERY_ERRORS_TOTAL),
    }
    cpu_before = H.process_cpu_seconds(pid)
    rss_baseline = H.process_rss_mb(pid)
    rss_samples: list[dict[str, float]] = []
    sampler_stop = threading.Event()
    sampler_start = time.monotonic()

    def sample_rss() -> None:
        while not sampler_stop.is_set():
            value = H.process_rss_mb(pid)
            if value is not None:
                rss_samples.append(
                    {"elapsed_s": round(time.monotonic() - sampler_start, 2), "rss_mb": value}
                )
            sampler_stop.wait(sample_interval)

    sampler_thread = threading.Thread(target=sample_rss, daemon=True)
    sampler_thread.start()

    def claim() -> tuple[int, str] | None:
        nonlocal next_index
        with lock:
            if abort.is_set() or next_index >= total:
                return None
            index = next_index
            next_index += 1
            query = queries[index % len(queries)]
            return index, query["name"]

    start_mono = time.monotonic()
    start_wall = time.time()

    def worker() -> None:
        while True:
            claimed = claim()
            if claimed is None:
                return
            index, query_name = claimed
            due = start_mono + index / rate
            now_mono = time.monotonic()
            if due > now_mono:
                time.sleep(due - now_mono)
            lag_ms = max(0.0, (time.monotonic() - due) * 1000.0)
            try:
                elapsed, status, body = H.timed_get(
                    base_url, request_paths[query_name], timeout=timeout
                )
            except Exception as error:  # noqa: BLE001
                with lock:
                    errors.append(f"{query_name}: request error: {error}")
                    if len(errors) >= 20:
                        abort.set()
                continue
            local_shape_error = None
            if status != 200:
                local_error = f"{query_name}: HTTP {status}"
            else:
                try:
                    payload = H.parse_render_payload(body)
                    local_shape_error = validate_payload(query_name, payload)
                    local_error = (
                        f"{query_name}: {local_shape_error}" if local_shape_error else ""
                    )
                except H.BenchError as error:
                    local_error = f"{query_name}: {error}"
            with lock:
                schedule_lags_ms.append(lag_ms)
                if local_error:
                    errors.append(local_error)
                    if len(errors) >= 20:
                        abort.set()
                else:
                    latencies_ms.append(elapsed * 1000.0)
                if local_shape_error:
                    shape_errors.append(local_shape_error)

    threads = [threading.Thread(target=worker, daemon=True) for _ in range(concurrency)]
    for thread in threads:
        thread.start()
    for thread in threads:
        thread.join()
    wall_end = time.time()
    elapsed_wall = max(wall_end - start_wall, 1e-9)
    sampler_stop.set()
    sampler_thread.join(timeout=2.0)
    peak_rss = max([sample["rss_mb"] for sample in rss_samples], default=H.process_rss_mb(pid))
    final_rss = H.process_rss_mb(pid)
    if rss_samples and final_rss is not None:
        rss_samples.append(
            {"elapsed_s": round(time.monotonic() - sampler_start, 2), "rss_mb": final_rss}
        )
    cpu_after = H.process_cpu_seconds(pid)
    prom_after = H.prometheus_scrape(prometheus_url)
    hist_after = H.histogram_snapshot(prom_after, H.CH_QUERY_HIST)
    hist_stats = H.histogram_delta(hist_before, hist_after)
    counters_after = {
        "clickhouse_queries": H.counter_value(prom_after, H.CH_QUERIES_TOTAL),
        "clickhouse_query_errors": H.counter_value(prom_after, H.CH_QUERY_ERRORS_TOTAL),
        "http_requests": H.counter_value(prom_after, H.HTTP_REQUESTS_TOTAL),
        "http_errors": H.counter_value(prom_after, H.HTTP_ERRORS_TOTAL),
        "query_errors": H.counter_value(prom_after, H.QUERY_ERRORS_TOTAL),
    }
    deltas = {
        key: int(round(max(0.0, counters_after[key] - counters_before[key])))
        for key in counters_before
    }
    latency_stats = H.summarize_samples(latencies_ms)
    lag_stats = H.summarize_samples(schedule_lags_ms)
    completed = len(latencies_ms)
    cpu_seconds = round(cpu_after - cpu_before, 4)
    rss_peak = round(float(peak_rss), 2) if peak_rss is not None else None
    rss_final = round(float(final_rss), 2) if final_rss is not None else None
    rss_growth = (
        round(float(final_rss) - float(rss_baseline), 2)
        if final_rss is not None and rss_baseline is not None
        else None
    )
    return {
        "name": name,
        "planned_requests": total,
        "completed_requests": completed,
        "failed_requests": len(errors),
        "errors": errors[:20],
        "shape_errors": shape_errors[:20],
        "duration_seconds": round(duration, 3),
        "elapsed_wall_seconds": round(elapsed_wall, 3),
        "offered_rate_req_s": rate,
        "achieved_rate_req_s": round(completed / elapsed_wall, 3) if completed else 0.0,
        "concurrency": concurrency,
        "latency_ms": latency_stats,
        "schedule_lag_ms": lag_stats,
        "cpu_seconds": cpu_seconds,
        "cpu_ms_per_request": (
            round(cpu_seconds / completed * 1000.0, 4) if completed else None
        ),
        "rss": {
            "baseline_mb": rss_baseline,
            "final_mb": rss_final,
            "peak_mb": rss_peak,
            "growth_mb": rss_growth,
            "samples": rss_samples,
        },
        "prometheus": {
            "deltas": deltas,
            "clickhouse_query_histogram": hist_stats,
        },
    }


def make_environment(
    subject_bin: pathlib.Path,
    clickhouse_url: str,
    clickhouse_database: str,
    clickhouse_user: str,
    clickhouse_password: str,
    server_cpus: list[int],
    load_cpus: list[int],
) -> dict[str, object]:
    info = H.clickhouse_info(clickhouse_url, clickhouse_user, clickhouse_password)
    return {
        "generated_at": H.now_iso(),
        "os": {
            "system": platform.system(),
            "kernel": platform.release(),
            "machine": platform.machine(),
            "cpu_model": H.cpu_model(),
            "cpu_count": os.cpu_count(),
            "loadavg_start": list(os.getloadavg()),
        },
        "python": platform.python_version(),
        "server_cpus": server_cpus,
        "load_cpus": load_cpus,
        "git": H.git_info(),
        "subject": {
            "path": str(subject_bin),
            "sha256": H.sha256_file(subject_bin),
        },
        "clickhouse": {
            "url": clickhouse_url,
            "database": clickhouse_database,
            **info,
        },
    }


def _fmt2(value: object) -> str:
    if value is None:
        return "n/a"
    return f"{float(value):.2f}"


def render_markdown(report: dict[str, object]) -> str:
    env = report["environment"]
    config = report["config"]
    phases = report["phases"]
    sustained = phases["sustained"]
    post = phases["restart"]["post_restart_load"]
    retention = phases["retention"]
    retention_post = phases["retention_after_restart"]
    assertions = report["assertions"]
    lines: list[str] = []
    lines.append("# graphite-api-rs soak")
    lines.append("")
    git = env["git"]
    dirty = "dirty" if git.get("dirty") else "clean"
    lines.append(
        f"Generated {report['generated_at']} from `graphite-api-rs` commit "
        f"`{git.get('commit')}` ({dirty}); status **{'PASS' if report['passed'] else 'FAIL'}**."
    )
    lines.append("")
    lines.append(
        f"Subject: `graphite-api-rs` {env['subject']['sha256'][:16]}… reading ClickHouse "
        f"{env['clickhouse']['version']} at `{env['clickhouse']['url']}` "
        f"(database `{env['clickhouse']['database']}`). "
        f"Machine: {env['os']['cpu_model']}, {env['os']['cpu_count']} CPUs, kernel "
        f"{env['os']['kernel']}, Python {env['python']}; server CPUs {env['server_cpus']}, "
        f"load CPUs {env['load_cpus']}."
    )
    lines.append("")
    lines.append(
        "Methodology: open-loop mixed render traffic across all 18 measured queries "
        f"(raw passthrough + starter functions), scheduled at {config['rate_req_s']} req/s "
        f"for {config['duration_seconds']} s with {config['concurrency']} client threads. "
        "RSS is sampled every "
        f"{config['sample_interval_seconds']} s; request validity checks HTTP 200, JSON shape, "
        "series and point counts. Retention probes cover the API's query-time contract "
        "(active window, `from` exclusive / `until` inclusive, stale point outside the active "
        "window hidden, future clipping, `MAX_RANGE_SECONDS` rejection); ingest-side 24h "
        "retention is owned by go-carbon-rs and its BRO-19 soak."
    )
    lines.append("")
    lines.append("## Sustained load")
    lines.append("")
    lines.append("| Metric | Sustained phase | Post-restart phase |")
    lines.append("| --- | --- | --- |")
    lines.append(
        f"| Planned / completed requests | {sustained['planned_requests']} / "
        f"{sustained['completed_requests']} | {post['planned_requests']} / "
        f"{post['completed_requests']} |"
    )
    lines.append(
        f"| Failed requests | {sustained['failed_requests']} | {post['failed_requests']} |"
    )
    lines.append(
        f"| Achieved rate req/s | {sustained['achieved_rate_req_s']} | "
        f"{post['achieved_rate_req_s']} |"
    )
    lines.append(
        f"| Latency p50 / p95 / p99 ms | {sustained['latency_ms']['p50']} / "
        f"{sustained['latency_ms']['p95']} / {sustained['latency_ms']['p99']} | "
        f"{post['latency_ms']['p50']} / {post['latency_ms']['p95']} / "
        f"{post['latency_ms']['p99']} |"
    )
    lines.append(
        f"| Latency max ms | {_fmt2(sustained['latency_ms']['max'])} | "
        f"{_fmt2(post['latency_ms']['max'])} |"
    )
    lines.append(
        f"| Schedule lag p95 / max ms | {_fmt2(sustained['schedule_lag_ms']['p95'])} / "
        f"{_fmt2(sustained['schedule_lag_ms']['max'])} | {_fmt2(post['schedule_lag_ms']['p95'])} / "
        f"{_fmt2(post['schedule_lag_ms']['max'])} |"
    )
    lines.append(
        f"| CPU s / CPU ms per request | {sustained['cpu_seconds']} / "
        f"{sustained['cpu_ms_per_request']} | {post['cpu_seconds']} / "
        f"{post['cpu_ms_per_request']} |"
    )
    lines.append(
        f"| RSS baseline / final / peak / growth MB | "
        f"{sustained['rss']['baseline_mb']} / {sustained['rss']['final_mb']} / "
        f"{sustained['rss']['peak_mb']} / {sustained['rss']['growth_mb']} | "
        f"{post['rss']['baseline_mb']} / {post['rss']['final_mb']} / "
        f"{post['rss']['peak_mb']} / {post['rss']['growth_mb']} |"
    )
    sustained_deltas = sustained["prometheus"]["deltas"]
    post_deltas = post["prometheus"]["deltas"]
    lines.append(
        f"| ClickHouse queries / errors | {sustained_deltas['clickhouse_queries']} / "
        f"{sustained_deltas['clickhouse_query_errors']} | "
        f"{post_deltas['clickhouse_queries']} / {post_deltas['clickhouse_query_errors']} |"
    )
    lines.append(
        f"| HTTP requests/errors counter delta | {sustained_deltas['http_requests']} / "
        f"{sustained_deltas['http_errors']} | {post_deltas['http_requests']} / "
        f"{post_deltas['http_errors']} |"
    )
    lines.append(
        f"| ClickHouse query histogram p50 / p95 ms | "
        f"{_fmt2(sustained['prometheus']['clickhouse_query_histogram']['p50_ms'])} / "
        f"{_fmt2(sustained['prometheus']['clickhouse_query_histogram']['p95_ms'])} | "
        f"{_fmt2(post['prometheus']['clickhouse_query_histogram']['p50_ms'])} / "
        f"{_fmt2(post['prometheus']['clickhouse_query_histogram']['p95_ms'])} |"
    )
    lines.append("")
    lines.append("## Retention and window probes")
    lines.append("")
    lines.append("| Probe | Before restart | After restart | Detail |")
    lines.append("| --- | --- | --- | --- |")
    before_by_name = {probe["name"]: probe for probe in retention["probes"]}
    after_by_name = {probe["name"]: probe for probe in retention_post["probes"]}
    for name in before_by_name:
        before = before_by_name[name]
        after = after_by_name.get(name, {})
        lines.append(
            f"| `{name}` | {'PASS' if before['passed'] else 'FAIL'} | "
            f"{'PASS' if after.get('passed') else 'FAIL'} | "
            f"{before.get('detail', '')} |"
        )
    lines.append("")
    lines.append("## Restart")
    lines.append("")
    restart = phases["restart"]
    stop = restart["stop"]
    lines.append(
        f"- Stop: exit status `{stop.get('returncode')}` within {restart['stop_seconds']} s "
        f"(killed={stop.get('killed', False)}); no graceful-shutdown hook, so SIGTERM "
        "terminates the stateless process."
    )
    lines.append(
        f"- ClickHouse rows unchanged while stopped: "
        f"{'PASS' if restart['stats_unchanged_while_stopped'] else 'FAIL'} "
        f"({restart['stats_before']['rows']} rows)."
    )
    lines.append(
        f"- Restart readiness: {restart['ready_seconds']} s; canonical responses identical: "
        f"{'PASS' if restart['responses_unchanged'] else 'FAIL'}."
    )
    lines.append(
        f"- ClickHouse rows unchanged after post-restart load: "
        f"{'PASS' if restart['stats_unchanged_after'] else 'FAIL'} "
        f"({restart['stats_after']['rows']} rows)."
    )
    lines.append("")
    lines.append("## Assertions")
    lines.append("")
    lines.append(
        f"**{'PASS' if report['passed'] else 'FAIL'}** — "
        f"{sum(1 for item in assertions if item['passed'])}/{len(assertions)} assertions passed."
    )
    lines.append("")
    lines.append("| Assertion | Status | Detail |")
    lines.append("| --- | --- | --- |")
    for item in assertions:
        lines.append(
            f"| `{item['name']}` | {'PASS' if item['passed'] else 'FAIL'} | {item['detail']} |"
        )
    lines.append("")
    lines.append("## Notes")
    lines.append("")
    lines.append(
        "- The subject API is read-only; ClickHouse data is shared with the benchmark setup and "
        "must be unchanged across the entire soak. Effective retention is enforced at ingest "
        "(go-carbon-rs); query-time window/future-clipping/range bounds are asserted here."
    )
    lines.append(
        "- SIGTERM has no custom handler in `graphite-api-rs`; the process exits via signal and "
        "restarts cleanly from stateless configuration. Exit status is recorded rather than "
        "requiring exit code 0."
    )
    lines.append("")
    return "\n".join(lines)


def main(argv: list[str] | None = None) -> int:
    args = parse_args(argv)
    budgets_doc = H.load_json_if_exists(args.budgets) or {}
    soak_budgets = {**DEFAULT_SOAK, **budgets_doc.get("soak", {})}
    duration = args.duration if args.duration is not None else float(soak_budgets["duration_seconds"])
    rate = args.rate if args.rate is not None else float(soak_budgets["rate_req_s"])
    concurrency = (
        args.concurrency if args.concurrency is not None else int(soak_budgets["concurrency"])
    )
    post_seconds = (
        args.post_restart_seconds
        if args.post_restart_seconds is not None
        else float(soak_budgets["post_restart_seconds"])
    )
    sample_interval = (
        args.sample_interval
        if args.sample_interval is not None
        else float(soak_budgets["sample_interval_seconds"])
    )
    stop_timeout = (
        args.stop_timeout
        if args.stop_timeout is not None
        else float(soak_budgets["stop_timeout_seconds"])
    )
    if not args.subject_bin.exists():
        print(f"missing subject binary: {args.subject_bin}", file=sys.stderr)
        return 2
    server_cpus = H.parse_cpu_list(args.server_cpus)
    load_cpus = (
        H.parse_cpu_list(args.load_cpus)
        if args.load_cpus
        else H.load_cpus_for(server_cpus)
    )
    H.pin_current_process(load_cpus)
    work_dir = H.prepare_work_dir(args.work_dir)
    now = int(time.time())
    anchor = H.make_anchor()
    start, series, extra = build_soak_dataset(anchor, now)
    print(
        f"soak start: {len(series)} series, window ({start}, {anchor}], "
        f"duration={duration}s rate={rate}/s concurrency={concurrency}",
        file=sys.stderr,
        flush=True,
    )
    seed_info = H.seed_clickhouse(
        args.clickhouse_url,
        args.clickhouse_database,
        args.clickhouse_table,
        series,
        args.clickhouse_user,
        args.clickhouse_password,
    )
    subject_base = f"http://127.0.0.1:{args.subject_port}"
    prometheus_url = f"http://127.0.0.1:{args.subject_prometheus_port}"
    environment = make_environment(
        args.subject_bin,
        args.clickhouse_url,
        args.clickhouse_database,
        args.clickhouse_user,
        args.clickhouse_password,
        server_cpus,
        load_cpus,
    )
    process = None
    assertions: list[dict[str, object]] = []
    phases: dict[str, object] = {}
    report: dict[str, object] = {}
    try:
        process = H.start_subject_and_wait(
            binary=args.subject_bin,
            clickhouse_url=args.clickhouse_url,
            database=args.clickhouse_database,
            table=args.clickhouse_table,
            user=args.clickhouse_user,
            password=args.clickhouse_password,
            http_port=args.subject_port,
            prometheus_port=args.subject_prometheus_port,
            server_cpus=server_cpus,
            log_path=work_dir / "subject-initial.log",
        )
        stats_before = H.clickhouse_table_stats(
            args.clickhouse_url,
            args.clickhouse_database,
            args.clickhouse_table,
            args.clickhouse_user,
            args.clickhouse_password,
        )
        retention_before = run_retention_probes(
            base_url=subject_base,
            start=start,
            anchor=anchor,
            now=now,
            timeout=args.timeout,
        )
        canonical_before = capture_canonical_responses(
            subject_base, start, anchor, args.timeout
        )
        print("running sustained load phase", file=sys.stderr, flush=True)
        sustained = run_load_phase(
            name="sustained",
            base_url=subject_base,
            prometheus_url=prometheus_url,
            clickhouse_url=args.clickhouse_url,
            clickhouse_database=args.clickhouse_database,
            clickhouse_user=args.clickhouse_user,
            clickhouse_password=args.clickhouse_password,
            rate=rate,
            duration=duration,
            concurrency=concurrency,
            timeout=args.timeout,
            pid=process.pid,
            sample_interval=sample_interval,
            start=start,
            until=anchor,
        )
        print("sustained load phase complete; stopping subject", file=sys.stderr, flush=True)
        stop_started = time.monotonic()
        stop_result = H.stop_process(process, timeout=stop_timeout)
        stop_seconds = round(time.monotonic() - stop_started, 3)
        process = None
        stats_during = H.clickhouse_table_stats(
            args.clickhouse_url,
            args.clickhouse_database,
            args.clickhouse_table,
            args.clickhouse_user,
            args.clickhouse_password,
        )
        restart_started = time.monotonic()
        process = H.start_subject_and_wait(
            binary=args.subject_bin,
            clickhouse_url=args.clickhouse_url,
            database=args.clickhouse_database,
            table=args.clickhouse_table,
            user=args.clickhouse_user,
            password=args.clickhouse_password,
            http_port=args.subject_port,
            prometheus_port=args.subject_prometheus_port,
            server_cpus=server_cpus,
            log_path=work_dir / "subject-restarted.log",
        )
        ready_seconds = round(time.monotonic() - restart_started, 3)
        canonical_after = capture_canonical_responses(
            subject_base, start, anchor, args.timeout
        )
        responses_unchanged = True
        response_diffs: dict[str, object] = {}
        for name, before_payload in canonical_before.items():
            comparison = H.compare_render_payloads(before_payload, canonical_after[name])
            response_diffs[name] = comparison
            if not comparison["matched"]:
                responses_unchanged = False
        retention_after = run_retention_probes(
            base_url=subject_base,
            start=start,
            anchor=anchor,
            now=int(time.time()),
            timeout=args.timeout,
        )
        print("running post-restart load phase", file=sys.stderr, flush=True)
        post = run_load_phase(
            name="post_restart",
            base_url=subject_base,
            prometheus_url=prometheus_url,
            clickhouse_url=args.clickhouse_url,
            clickhouse_database=args.clickhouse_database,
            clickhouse_user=args.clickhouse_user,
            clickhouse_password=args.clickhouse_password,
            rate=rate,
            duration=post_seconds,
            concurrency=concurrency,
            timeout=args.timeout,
            pid=process.pid,
            sample_interval=sample_interval,
            start=start,
            until=anchor,
        )
        stats_after = H.clickhouse_table_stats(
            args.clickhouse_url,
            args.clickhouse_database,
            args.clickhouse_table,
            args.clickhouse_user,
            args.clickhouse_password,
        )
        # Assertions.
        def assert_item(name: str, passed: bool, detail: str) -> None:
            assertions.append({"name": name, "passed": bool(passed), "detail": detail})

        assert_item(
            "sustained_all_completed",
            sustained["completed_requests"] == sustained["planned_requests"],
            f"{sustained['completed_requests']}/{sustained['planned_requests']} requests completed",
        )
        assert_item(
            "sustained_zero_request_errors",
            sustained["failed_requests"] == 0,
            f"{sustained['failed_requests']} failed requests",
        )
        assert_item(
            "sustained_response_shapes",
            not sustained["shape_errors"],
            f"{len(sustained['shape_errors'])} shape errors",
        )
        assert_item(
            "sustained_clickhouse_errors",
            sustained["prometheus"]["deltas"]["clickhouse_query_errors"]
            <= int(soak_budgets["max_query_errors"]),
            f"{sustained['prometheus']['deltas']['clickhouse_query_errors']} ClickHouse query errors",
        )
        assert_item(
            "sustained_http_errors",
            sustained["prometheus"]["deltas"]["http_errors"]
            <= int(soak_budgets["max_http_errors"]),
            f"{sustained['prometheus']['deltas']['http_errors']} HTTP errors counter delta",
        )
        assert_item(
            "sustained_counters_match_requests",
            sustained["prometheus"]["deltas"]["http_requests"] >= sustained["completed_requests"],
            f"http_requests delta={sustained['prometheus']['deltas']['http_requests']} "
            f"completed={sustained['completed_requests']}",
        )
        assert_item(
            "sustained_latency_budget",
            sustained["latency_ms"]["p95"] is not None
            and sustained["latency_ms"]["p95"] <= float(soak_budgets["max_sustained_p95_ms"]),
            f"p95={sustained['latency_ms']['p95']} ms <= "
            f"{soak_budgets['max_sustained_p95_ms']} ms",
        )
        assert_item(
            "peak_rss_budget",
            sustained["rss"]["peak_mb"] is not None
            and sustained["rss"]["peak_mb"] <= float(soak_budgets["max_peak_rss_mb"]),
            f"peak={sustained['rss']['peak_mb']} MB <= "
            f"{soak_budgets['max_peak_rss_mb']} MB",
        )
        assert_item(
            "rss_growth_budget",
            sustained["rss"]["growth_mb"] is not None
            and abs(sustained["rss"]["growth_mb"]) <= float(soak_budgets["max_rss_growth_mb"]),
            f"growth={sustained['rss']['growth_mb']} MB <= +/-"
            f"{soak_budgets['max_rss_growth_mb']} MB",
        )
        assert_item(
            "retention_probes_before_restart",
            bool(retention_before["passed"]),
            f"{sum(1 for p in retention_before['probes'] if p['passed'])}/"
            f"{len(retention_before['probes'])} probes passed",
        )
        assert_item(
            "retention_probes_after_restart",
            bool(retention_after["passed"]),
            f"{sum(1 for p in retention_after['probes'] if p['passed'])}/"
            f"{len(retention_after['probes'])} probes passed",
        )
        assert_item(
            "process_stopped",
            stop_result.get("returncode") is not None,
            f"returncode={stop_result.get('returncode')}, killed={stop_result.get('killed', False)}",
        )
        assert_item(
            "data_unchanged_while_stopped",
            stats_before == stats_during,
            f"before={stats_before}, during={stats_during}",
        )
        assert_item(
            "responses_unchanged_across_restart",
            responses_unchanged,
            "canonical probe responses identical" if responses_unchanged else str(response_diffs),
        )
        assert_item(
            "post_restart_all_completed",
            post["completed_requests"] == post["planned_requests"]
            and post["failed_requests"] == 0
            and not post["shape_errors"],
            f"{post['completed_requests']}/{post['planned_requests']} completed, "
            f"{post['failed_requests']} failed, {len(post['shape_errors'])} shape errors",
        )
        assert_item(
            "post_restart_clickhouse_errors",
            post["prometheus"]["deltas"]["clickhouse_query_errors"]
            <= int(soak_budgets["max_query_errors"]),
            f"{post['prometheus']['deltas']['clickhouse_query_errors']} ClickHouse query errors",
        )
        assert_item(
            "data_unchanged_after_soak",
            stats_before == stats_after,
            f"before={stats_before}, after={stats_after}",
        )
        phases = {
            "sustained": sustained,
            "retention": retention_before,
            "restart": {
                "stop": stop_result,
                "stop_seconds": stop_seconds,
                "stats_before": stats_before,
                "stats_during_stop": stats_during,
                "stats_unchanged_while_stopped": stats_before == stats_during,
                "ready_seconds": ready_seconds,
                "responses_unchanged": responses_unchanged,
                "canonical_comparisons": response_diffs,
                "retention": retention_after,
                "post_restart_load": post,
                "stats_after": stats_after,
                "stats_unchanged_after": stats_before == stats_after,
            },
            "retention_after_restart": retention_after,
        }
        report = {
            "schema": 1,
            "kind": "graphite-api-rs-soak",
            "generated_at": H.now_iso(),
            "passed": all(item["passed"] for item in assertions),
            "environment": environment,
            "dataset": {
                "series": len(series),
                "slots_per_series": H.SLOTS,
                "step_seconds": H.STEP_SECONDS,
                "rows": seed_info["rows"],
                **extra,
            },
            "config": {
                "duration_seconds": duration,
                "rate_req_s": rate,
                "concurrency": concurrency,
                "post_restart_seconds": post_seconds,
                "sample_interval_seconds": sample_interval,
                "stop_timeout_seconds": stop_timeout,
                "budgets": soak_budgets,
            },
            "phases": phases,
            "assertions": assertions,
        }
        H.write_json(args.report, report)
        args.markdown.parent.mkdir(parents=True, exist_ok=True)
        args.markdown.write_text(render_markdown(report), encoding="utf-8")
        print(
            f"soak {'PASS' if report['passed'] else 'FAIL'}: wrote {args.report} and {args.markdown}",
            file=sys.stderr,
            flush=True,
        )
        return 0 if report["passed"] else 1
    finally:
        H.cleanup_process(process)


if __name__ == "__main__":
    try:
        raise SystemExit(main())
    except H.BenchError as error:
        print(f"soak failed: {error}", file=sys.stderr)
        raise SystemExit(2)

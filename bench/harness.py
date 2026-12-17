#!/usr/bin/env python3
"""Shared benchmark harness for graphite-api-rs.

Seeds an identical deterministic dataset into two storage backends:

* Oracle: pinned upstream graphite-web 1.1.10 reading Whisper files.
* Subject: graphite-api-rs release binary reading ClickHouse.

Starts both HTTP servers pinned to the same CPU budget, provides HTTP,
process, Prometheus, and ClickHouse query-log measurement helpers, and verifies
that oracle and subject render responses carry identical series.

See bench/README.md for methodology and reproduction steps.
"""

from __future__ import annotations

import datetime as dt
import hashlib
import http.client
import json
import math
import os
import pathlib
import platform
import re
import shutil
import signal
import statistics
import subprocess
import sys
import threading
import time
import urllib.error
import urllib.parse
import urllib.request

ROOT = pathlib.Path(__file__).resolve().parents[1]

# ---------------------------------------------------------------------------
# Dataset
# ---------------------------------------------------------------------------

STEP_SECONDS = 60
SLOTS = 360  # 6 hours at 60s
LOOKBACK_SECONDS = SLOTS * STEP_SECONDS
HOSTS = 20

WHISPER_ARCHIVE = [(60, 1440)]  # 24h retention, 60s step (stack 60s:24h schema)

TAGGED_METRICS = [
    "bench.tagged.cpu;host=web01;region=us",
    "bench.tagged.cpu;host=web02;region=us",
]

# One render query per Graphite function in the starter contract, plus a raw
# passthrough baseline. Names double as report labels.
QUERIES: list[dict[str, str]] = [
    {"name": "raw", "target": "bench.host01.cpu"},
    {"name": "alias", "target": "alias(bench.host01.cpu,'CPU')"},
    {"name": "aliasByNode", "target": "aliasByNode(bench.host01.cpu,1)"},
    {"name": "scale", "target": "scale(bench.host01.cpu,2)"},
    {"name": "offset", "target": "offset(bench.host01.cpu,5)"},
    {"name": "sumSeries", "target": "sumSeries(bench.host*.cpu)"},
    {"name": "averageSeries", "target": "averageSeries(bench.host*.cpu)"},
    {"name": "maxSeries", "target": "maxSeries(bench.host*.cpu)"},
    {"name": "minSeries", "target": "minSeries(bench.host*.cpu)"},
    {"name": "diffSeries", "target": "diffSeries(bench.host01.cpu,bench.host02.cpu)"},
    {"name": "keepLastValue", "target": "keepLastValue(bench.gaps.value)"},
    {"name": "transformNull", "target": "transformNull(bench.gaps.value,-1)"},
    {"name": "derivative", "target": "derivative(bench.host01.requests)"},
    {
        "name": "nonNegativeDerivative",
        "target": "nonNegativeDerivative(bench.host01.requests)",
    },
    {
        "name": "divideSeries",
        "target": "divideSeries(bench.host01.requests,bench.host01.cpu)",
    },
    {"name": "movingAverage", "target": "movingAverage(bench.host01.cpu,10)"},
    {
        "name": "summarize",
        "target": 'summarize(bench.host01.requests,"10min","sum")',
    },
    {"name": "seriesByTag", "target": "seriesByTag('name=bench.tagged.cpu')"},
]

QUERY_BY_NAME = {query["name"]: query for query in QUERIES}

CH_QUERY_HIST = "brownfield_graphite_api_clickhouse_query_duration_seconds"
CH_QUERIES_TOTAL = "brownfield_graphite_api_clickhouse_queries_total"
CH_QUERY_ERRORS_TOTAL = "brownfield_graphite_api_clickhouse_query_errors_total"
CH_QUERY_ROWS_TOTAL = "brownfield_graphite_api_clickhouse_query_rows_total"
HTTP_REQUEST_DURATION_HIST = "brownfield_graphite_api_http_request_duration_seconds"
HTTP_REQUESTS_TOTAL = "brownfield_graphite_api_http_requests_total"
HTTP_ERRORS_TOTAL = "brownfield_graphite_api_http_errors_total"
QUERY_ERRORS_TOTAL = "brownfield_graphite_api_query_errors_total"

IDENTIFIER_RE = re.compile(r"^[A-Za-z_][A-Za-z0-9_]*$")


class BenchError(RuntimeError):
    """Fatal benchmark setup or measurement error."""


# ---------------------------------------------------------------------------
# Generic helpers
# ---------------------------------------------------------------------------


def now_iso() -> str:
    return dt.datetime.now(dt.timezone.utc).isoformat(timespec="seconds")


def make_anchor() -> int:
    """Return a 10-minute-aligned anchor one hour in the past."""
    return (int(time.time()) // 600) * 600 - 3600


def sha256_file(path: pathlib.Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1 << 20), b""):
            digest.update(chunk)
    return digest.hexdigest()


def parse_cpu_list(value: str) -> list[int]:
    cpus: list[int] = []
    for part in value.split(","):
        part = part.strip()
        if not part:
            continue
        if "-" in part:
            start_text, end_text = part.split("-", 1)
            for cpu in range(int(start_text), int(end_text) + 1):
                if cpu not in cpus:
                    cpus.append(cpu)
        else:
            cpu = int(part)
            if cpu not in cpus:
                cpus.append(cpu)
    if not cpus:
        raise BenchError("CPU list is empty")
    return cpus


def pin_current_process(cpus: list[int]) -> None:
    try:
        available = os.sched_getaffinity(0)
    except AttributeError:
        return
    usable = [cpu for cpu in cpus if cpu in available]
    if usable:
        os.sched_setaffinity(0, usable)


def load_cpus_for(server_cpus: list[int]) -> list[int]:
    try:
        available = sorted(os.sched_getaffinity(0))
    except AttributeError:
        available = list(range(os.cpu_count() or 1))
    load = [cpu for cpu in available if cpu not in server_cpus]
    return load or available


def git_info(root: pathlib.Path = ROOT) -> dict[str, object]:
    def run(*args: str) -> str | None:
        try:
            result = subprocess.run(
                ["git", *args],
                cwd=root,
                capture_output=True,
                text=True,
                timeout=10,
            )
        except (OSError, subprocess.SubprocessError):
            return None
        return result.stdout.strip() if result.returncode == 0 else None

    commit = run("rev-parse", "HEAD")
    status = run("status", "--porcelain")
    return {
        "commit": commit,
        "branch": run("rev-parse", "--abbrev-ref", "HEAD"),
        "dirty": bool(status) if status is not None else None,
        "describe": run("describe", "--always", "--dirty"),
    }


def cpu_model() -> str:
    try:
        with open("/proc/cpuinfo", encoding="utf-8") as handle:
            for line in handle:
                if line.startswith("model name"):
                    return line.split(":", 1)[1].strip()
    except OSError:
        pass
    return platform.processor() or "unknown"


def load_json_if_exists(path: pathlib.Path | None) -> dict | None:
    if path is None or not path.exists():
        return None
    with path.open(encoding="utf-8") as handle:
        return json.load(handle)


def write_json(path: pathlib.Path, payload: object) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(payload, indent=2, sort_keys=False) + "\n", encoding="utf-8")


# ---------------------------------------------------------------------------
# Statistics
# ---------------------------------------------------------------------------


def percentile(values: list[float], q: float) -> float | None:
    if not values:
        return None
    ordered = sorted(values)
    if len(ordered) == 1:
        return ordered[0]
    position = (len(ordered) - 1) * q
    lower = math.floor(position)
    upper = math.ceil(position)
    if lower == upper:
        return ordered[lower]
    fraction = position - lower
    return ordered[lower] + (ordered[upper] - ordered[lower]) * fraction


def summarize_samples(values: list[float]) -> dict[str, float | None]:
    if not values:
        return {
            "count": 0,
            "mean": None,
            "p50": None,
            "p95": None,
            "p99": None,
            "min": None,
            "max": None,
        }
    return {
        "count": len(values),
        "mean": statistics.fmean(values),
        "p50": round(percentile(values, 0.50), 3),
        "p95": round(percentile(values, 0.95), 3),
        "p99": round(percentile(values, 0.99), 3),
        "min": min(values),
        "max": max(values),
    }


def aggregate_runs(values: list[float]) -> dict[str, object]:
    clean = [float(value) for value in values]
    return {
        "median": round(statistics.median(clean), 3) if clean else None,
        "min": round(min(clean), 3) if clean else None,
        "max": round(max(clean), 3) if clean else None,
        "values": [round(value, 3) for value in clean],
    }


def pct_change(current: float | None, baseline: float | None) -> float | None:
    if current is None or baseline is None or baseline == 0:
        return None
    return (current - baseline) / baseline * 100.0


# ---------------------------------------------------------------------------
# Dataset construction and seeding
# ---------------------------------------------------------------------------


def build_dataset(anchor: int) -> tuple[int, dict[str, list[tuple[int, float]]]]:
    """Build deterministic series aligned to the 60s grid.

    Query window is `(from, until]` with `from = anchor - 6h` and
    `until = anchor`; every series has a sample at each slot timestamp
    `from + 60 .. until`, except `bench.gaps.value` which drops every fourth
    slot (and one counter reset for derivative functions).
    """
    start = anchor - LOOKBACK_SECONDS
    series: dict[str, list[tuple[int, float]]] = {}
    for host_index in range(1, HOSTS + 1):
        host = f"host{host_index:02d}"
        cpu: list[tuple[int, float]] = []
        memory: list[tuple[int, float]] = []
        requests: list[tuple[int, float]] = []
        counter = 1000.0 + host_index * 100.0
        for slot in range(SLOTS):
            timestamp = start + (slot + 1) * STEP_SECONDS
            cpu.append((timestamp, float(20 + host_index + (slot * 7 + host_index * 13) % 37)))
            memory.append((timestamp, float(1000 + host_index * 11 + (slot % 17))))
            counter += 5 + (slot % 7)
            if slot == 180:
                counter = 500.0 + host_index
            requests.append((timestamp, float(counter)))
        series[f"bench.{host}.cpu"] = cpu
        series[f"bench.{host}.memory"] = memory
        series[f"bench.{host}.requests"] = requests

    gaps: list[tuple[int, float]] = []
    for slot in range(SLOTS):
        if slot % 4 == 1:
            continue
        timestamp = start + (slot + 1) * STEP_SECONDS
        gaps.append((timestamp, float(50 + slot % 23)))
    series["bench.gaps.value"] = gaps

    for host_index, name in enumerate(TAGGED_METRICS, start=1):
        points: list[tuple[int, float]] = []
        for slot in range(SLOTS):
            timestamp = start + (slot + 1) * STEP_SECONDS
            points.append((timestamp, float(10 + host_index + (slot % 5) * 2)))
        series[name] = points
    return start, series


def query_window_from_dataset(anchor: int) -> tuple[int, int]:
    return anchor - LOOKBACK_SECONDS, anchor


def render_path(target: str, start: int, until: int, fmt: str = "json") -> str:
    query = urllib.parse.urlencode(
        {"target": target, "from": str(start), "until": str(until), "format": fmt}
    )
    return f"/render?{query}"


def tagged_storage_path(whisper_dir: pathlib.Path, name: str) -> pathlib.Path:
    """Mirror graphite-web TaggedSeries.encode(name, sep=os.sep, hash_only=False)."""
    digest = hashlib.sha256(name.encode("utf-8")).hexdigest()
    return whisper_dir / "_tagged" / digest[0:3] / digest[3:6] / (
        name.replace(".", "_DOT_") + ".wsp"
    )


def whisper_storage_path(whisper_dir: pathlib.Path, name: str) -> pathlib.Path:
    if ";" in name:
        return tagged_storage_path(whisper_dir, name)
    return whisper_dir / (name.replace(".", os.sep) + ".wsp")


def seed_whisper(
    oracle_python: str,
    whisper_dir: pathlib.Path,
    series: dict[str, list[tuple[int, float]]],
) -> None:
    payload = json.dumps(series)
    code = r"""
import hashlib, json, os, sys, whisper
root = sys.argv[1]
data = json.load(sys.stdin)
written = 0
for name, pts in data.items():
    if ";" in name:
        import hashlib as _h
        digest = _h.sha256(name.encode("utf-8")).hexdigest()
        rel = os.path.join("_tagged", digest[0:3], digest[3:6], name.replace(".", "_DOT_") + ".wsp")
    else:
        rel = name.replace(".", os.sep) + ".wsp"
    path = os.path.join(root, rel)
    os.makedirs(os.path.dirname(path), exist_ok=True)
    if os.path.exists(path):
        os.unlink(path)
    whisper.create(path, [(60, 1440)], xFilesFactor=0.5, aggregationMethod="average")
    whisper.update_many(path, [(ts, val) for ts, val in pts])
    written += 1
print(json.dumps({"series": written}))
"""
    result = subprocess.run(
        [oracle_python, "-c", code, str(whisper_dir)],
        input=payload,
        text=True,
        capture_output=True,
        timeout=300,
    )
    if result.returncode != 0:
        raise BenchError(
            "failed to seed Whisper files with oracle python "
            f"`{oracle_python}` (is whisper==1.1.10 installed?):\n"
            + result.stderr[-2000:]
        )


def ch_query(
    clickhouse_url: str,
    sql: str,
    *,
    user: str,
    password: str,
    body: str | None = None,
    timeout: float = 120.0,
) -> str:
    headers = {"Content-Type": "text/plain; charset=utf-8"}
    if user:
        headers["X-ClickHouse-User"] = user
    if password:
        headers["X-ClickHouse-Key"] = password
    request = urllib.request.Request(
        clickhouse_url.rstrip("/") + "/",
        data=(body if body is not None else sql).encode("utf-8"),
        method="POST",
        headers=headers,
    )
    try:
        with urllib.request.urlopen(request, timeout=timeout) as response:
            return response.read().decode("utf-8")
    except urllib.error.HTTPError as error:
        detail = error.read().decode("utf-8", errors="replace")[:800]
        raise BenchError(f"ClickHouse HTTP {error.code}: {detail}") from error
    except urllib.error.URLError as error:
        raise BenchError(f"ClickHouse request failed: {error}") from error


def clickhouse_info(clickhouse_url: str, user: str, password: str) -> dict[str, object]:
    version = ch_query(
        clickhouse_url, "SELECT version()", user=user, password=password, timeout=10
    ).strip()
    settings_text = ch_query(
        clickhouse_url,
        "SELECT name, value FROM system.settings "
        "WHERE name IN ('max_threads','max_execution_time','log_queries','async_insert',"
        "'max_memory_usage','readonly') ORDER BY name FORMAT TabSeparatedRaw",
        user=user,
        password=password,
        timeout=10,
    )
    settings: dict[str, str] = {}
    for line in settings_text.splitlines():
        if "\t" in line:
            key, value = line.split("\t", 1)
            settings[key] = value
    query_log = False
    try:
        ch_query(
            clickhouse_url,
            "SELECT 1 FROM system.query_log LIMIT 1",
            user=user,
            password=password,
            timeout=10,
        )
        query_log = True
    except BenchError:
        query_log = False
    return {
        "version": version,
        "settings": settings,
        "query_log": query_log,
    }


def seed_clickhouse(
    clickhouse_url: str,
    database: str,
    table: str,
    series: dict[str, list[tuple[int, float]]],
    user: str,
    password: str,
) -> dict[str, object]:
    if not IDENTIFIER_RE.match(database) or not IDENTIFIER_RE.match(table):
        raise BenchError("ClickHouse database/table must be simple identifiers")
    if database in {"default", "system", "graphite", "information_schema"}:
        raise BenchError(f"refusing to drop protected ClickHouse database `{database}`")
    ch_query(
        clickhouse_url,
        f"DROP DATABASE IF EXISTS `{database}` SYNC",
        user=user,
        password=password,
    )
    ch_query(clickhouse_url, f"CREATE DATABASE `{database}`", user=user, password=password)
    ch_query(
        clickhouse_url,
        f"""CREATE TABLE `{database}`.`{table}` (
    metric String,
    value Float64,
    timestamp DateTime('UTC'),
    received_at DateTime64(3, 'UTC') DEFAULT now64(3)
) ENGINE = ReplacingMergeTree(received_at)
  PARTITION BY toYYYYMM(timestamp)
  ORDER BY (metric, timestamp)""",
        user=user,
        password=password,
    )
    rows: list[str] = []
    for name, points in series.items():
        for timestamp, value in points:
            rows.append(
                json.dumps({"metric": name, "value": value, "timestamp": timestamp})
            )
    total = len(rows)
    for index in range(0, total, 10000):
        chunk = "\n".join(rows[index : index + 10000])
        ch_query(
            clickhouse_url,
            f"INSERT INTO `{database}`.`{table}` (metric, value, timestamp) FORMAT JSONEachRow\n"
            + chunk,
            user=user,
            password=password,
        )
    inserted = ch_query(
        clickhouse_url,
        f"SELECT count(), uniqExact(metric), uniqExact(metric, timestamp) "
        f"FROM `{database}`.`{table}` FORMAT TabSeparatedRaw",
        user=user,
        password=password,
    ).strip()
    count, metrics, unique_pairs = (int(part) for part in inserted.split("\t"))
    if count != total or unique_pairs != total:
        raise BenchError(
            f"ClickHouse seed mismatch: expected {total} rows/pairs, "
            f"got count={count}, unique_pairs={unique_pairs}"
        )
    return {
        "rows": count,
        "series": metrics,
        "unique_pairs": unique_pairs,
    }


def clickhouse_table_stats(
    clickhouse_url: str, database: str, table: str, user: str, password: str
) -> dict[str, object]:
    output = ch_query(
        clickhouse_url,
        f"SELECT count(), uniqExact(metric, timestamp), "
        f"round(sum(value), 6), toUnixTimestamp(min(timestamp)), toUnixTimestamp(max(timestamp)) "
        f"FROM `{database}`.`{table}` FORMAT TabSeparatedRaw",
        user=user,
        password=password,
    ).strip()
    count, unique_pairs, value_sum, min_ts, max_ts = output.split("\t")
    return {
        "rows": int(count),
        "unique_pairs": int(unique_pairs),
        "value_sum": float(value_sum),
        "min_timestamp": int(min_ts),
        "max_timestamp": int(max_ts),
    }


# ---------------------------------------------------------------------------
# Oracle (graphite-web 1.1.10) process management
# ---------------------------------------------------------------------------


def write_oracle_settings(
    oracle_dir: pathlib.Path,
    whisper_dir: pathlib.Path,
    storage_dir: pathlib.Path,
    conf_dir: pathlib.Path,
) -> pathlib.Path:
    pyth_dir = oracle_dir / "pyth"
    pyth_dir.mkdir(parents=True, exist_ok=True)
    (storage_dir / "log" / "webapp").mkdir(parents=True, exist_ok=True)
    conf_dir.mkdir(parents=True, exist_ok=True)
    settings = f"""# Generated by graphite-api-rs bench harness (graphite-web oracle).
STORAGE_DIR = {str(storage_dir)!r}
WHISPER_DIR = {str(whisper_dir)!r}
CONF_DIR = {str(conf_dir)!r}
TAGDB = "graphite.tags.localdatabase.LocalDatabaseTagDB"
TIME_ZONE = "UTC"
SECRET_KEY = "benchmark-only-not-secret"
ALLOWED_HOSTS = ["*"]
DEFAULT_CACHE_DURATION = 0
FIND_CACHE_DURATION = 0
TAGDB_CACHE_DURATION = 0
CARBONLINK_HOSTS = []
USE_WORKER_POOL = True
POOL_MAX_WORKERS = 4
"""
    (pyth_dir / "bench_gw_settings.py").write_text(settings, encoding="utf-8")
    # Graphite-web imports cairo at module import even for JSON renders. Place
    # import-only stubs first on PYTHONPATH so the oracle works on hosts
    # without Cairo shared libraries; image rendering is out of scope and the
    # benchmark only exercises JSON/msgpack/CSV render paths.
    stub = (
        '"""Import stub for graphite-web image rendering (unused by JSON bench)."""\n\n'
        "def __getattr__(name):\n    return 0\n"
    )
    (pyth_dir / "cairo.py").write_text(stub, encoding="utf-8")
    (pyth_dir / "cairocffi.py").write_text(stub, encoding="utf-8")
    return pyth_dir


def oracle_env(
    pyth_dir: pathlib.Path,
    oracle_pythonpath: str | None,
    extra_env: dict[str, str] | None = None,
) -> dict[str, str]:
    env = os.environ.copy()
    paths = [str(pyth_dir)]
    if oracle_pythonpath:
        paths.extend(part for part in oracle_pythonpath.split(os.pathsep) if part)
    existing = env.get("PYTHONPATH")
    if existing:
        paths.extend(part for part in existing.split(os.pathsep) if part)
    env["PYTHONPATH"] = os.pathsep.join(paths)
    env["GRAPHITE_SETTINGS_MODULE"] = "bench_gw_settings"
    env["DJANGO_SETTINGS_MODULE"] = "graphite.settings"
    env["PYTHONUNBUFFERED"] = "1"
    if extra_env:
        env.update(extra_env)
    return env


def migrate_oracle(
    oracle_python: str,
    pyth_dir: pathlib.Path,
    oracle_pythonpath: str | None,
    cwd: pathlib.Path,
) -> None:
    result = subprocess.run(
        [oracle_python, "-m", "django", "migrate", "--noinput"],
        cwd=cwd,
        env=oracle_env(pyth_dir, oracle_pythonpath),
        capture_output=True,
        text=True,
        timeout=120,
    )
    if result.returncode != 0:
        raise BenchError(
            "graphite-web oracle migrate failed (is graphite-web 1.1.10 with Django<3 "
            f"importable by `{oracle_python}`?):\n{result.stderr[-2000:]}"
        )


def oracle_script_args() -> list[str]:
    return ["-m", "django", "runserver"]


def start_oracle(
    oracle_python: str,
    pyth_dir: pathlib.Path,
    oracle_pythonpath: str | None,
    cwd: pathlib.Path,
    port: int,
    server_cpus: list[int],
    log_path: pathlib.Path,
    extra_env: dict[str, str] | None = None,
) -> subprocess.Popen:
    command = ["taskset", "-c", ",".join(map(str, server_cpus)), oracle_python, *oracle_script_args(), f"127.0.0.1:{port}", "--noreload"]
    log_handle = log_path.open("wb")
    process = subprocess.Popen(
        command,
        cwd=cwd,
        env=oracle_env(pyth_dir, oracle_pythonpath, extra_env),
        stdout=log_handle,
        stderr=subprocess.STDOUT,
        start_new_session=True,
    )
    process._bench_log_handle = log_handle  # type: ignore[attr-defined]
    process._bench_log_path = log_path  # type: ignore[attr-defined]
    return process


def oracle_version(oracle_url: str) -> str | None:
    try:
        status, _, body = http_get(oracle_url, "/version")
    except Exception:  # noqa: BLE001
        return None
    if status == 200:
        return body.decode("utf-8", errors="replace").strip()
    return None


def register_oracle_tags(oracle_url: str, names: list[str]) -> None:
    if not names:
        return
    body = urllib.parse.urlencode([("path", name) for name in names]).encode("utf-8")
    request = urllib.request.Request(
        oracle_url.rstrip("/") + "/tags/tagMultiSeries",
        data=body,
        method="POST",
        headers={"Content-Type": "application/x-www-form-urlencoded"},
    )
    with urllib.request.urlopen(request, timeout=15) as response:
        response.read()
    found = urllib.request.urlopen(
        oracle_url.rstrip("/") + "/tags/findSeries?expr=" + urllib.parse.quote("name=bench.tagged.cpu"),
        timeout=15,
    ).read().decode("utf-8")
    registered = json.loads(found)
    missing = sorted(set(names) - set(registered))
    if missing:
        raise BenchError(f"oracle tagdb registration incomplete: missing {missing}")


# ---------------------------------------------------------------------------
# Subject process management
# ---------------------------------------------------------------------------


def start_subject(
    binary: pathlib.Path,
    clickhouse_url: str,
    database: str,
    table: str,
    user: str,
    password: str,
    http_port: int,
    prometheus_port: int,
    server_cpus: list[int],
    log_path: pathlib.Path,
    profile: str = "graphite-web",
) -> subprocess.Popen:
    env = os.environ.copy()
    env.update(
        {
            "CLICKHOUSE_URL": clickhouse_url,
            "CLICKHOUSE_DATABASE": database,
            "CLICKHOUSE_TABLE": table,
            "CLICKHOUSE_USER": user,
            "CLICKHOUSE_PASSWORD": password,
            "HTTP_ADDR": f"127.0.0.1:{http_port}",
            "PROMETHEUS_ADDR": f"127.0.0.1:{prometheus_port}",
            "GRAPHITE_API_PROFILE": profile,
            "DEFAULT_STEP_SECONDS": "60",
            "MAX_RANGE_SECONDS": str(31 * 24 * 60 * 60),
        }
    )
    command = ["taskset", "-c", ",".join(map(str, server_cpus)), str(binary)]
    log_handle = log_path.open("wb")
    process = subprocess.Popen(
        command,
        env=env,
        stdout=log_handle,
        stderr=subprocess.STDOUT,
        start_new_session=True,
    )
    process._bench_log_handle = log_handle  # type: ignore[attr-defined]
    process._bench_log_path = log_path  # type: ignore[attr-defined]
    return process


def stop_process(process: subprocess.Popen, timeout: float = 10.0) -> dict[str, object]:
    """Terminate a managed process and return its exit status."""
    result: dict[str, object] = {
        "already_exited": process.poll() is not None,
    }
    if process.poll() is None:
        process.terminate()
        try:
            process.wait(timeout=timeout)
        except subprocess.TimeoutExpired:
            process.kill()
            process.wait(timeout=5)
            result["killed"] = True
    result["returncode"] = process.returncode
    result["exit_zero"] = process.returncode == 0
    log_handle = getattr(process, "_bench_log_handle", None)
    if log_handle is not None:
        try:
            log_handle.close()
        except OSError:
            pass
    return result


def wait_for_http(
    url: str,
    process: subprocess.Popen,
    timeout: float,
    label: str,
) -> float:
    deadline = time.monotonic() + timeout
    started = time.monotonic()
    last_error = ""
    while time.monotonic() < deadline:
        if process.poll() is not None:
            log_tail = log_tail_text(getattr(process, "_bench_log_path", None))
            raise BenchError(
                f"{label} exited with code {process.returncode} before becoming ready\n{log_tail}"
            )
        try:
            status, _, _ = http_get_url(url, timeout=2.0)
            if status == 200:
                return time.monotonic() - started
            last_error = f"HTTP {status}"
        except Exception as error:  # noqa: BLE001
            last_error = str(error)
        time.sleep(0.15)
    log_tail = log_tail_text(getattr(process, "_bench_log_path", None))
    raise BenchError(
        f"{label} did not become ready at {url} within {timeout}s ({last_error})\n{log_tail}"
    )


def log_tail_text(path: pathlib.Path | None, lines: int = 30) -> str:
    if path is None or not path.exists():
        return ""
    try:
        text = path.read_text(encoding="utf-8", errors="replace")
    except OSError:
        return ""
    tail = "\n".join(text.splitlines()[-lines:])
    return f"--- {path} (tail) ---\n{tail}"


# ---------------------------------------------------------------------------
# Process/resource sampling
# ---------------------------------------------------------------------------

CLK_TCK = os.sysconf("SC_CLK_TCK") if hasattr(os, "sysconf") else 100


def process_cpu_seconds(pid: int) -> float:
    total_ticks = 0
    try:
        tids = os.listdir(f"/proc/{pid}/task")
    except OSError:
        tids = []
    if not tids:
        try:
            with open(f"/proc/{pid}/stat", encoding="utf-8") as handle:
                text = handle.read()
            fields = text.rsplit(")", 1)[1].split()
            return (int(fields[11]) + int(fields[12])) / CLK_TCK
        except (OSError, IndexError, ValueError):
            return 0.0
    for tid in tids:
        try:
            with open(f"/proc/{pid}/task/{tid}/stat", encoding="utf-8") as handle:
                text = handle.read()
            fields = text.rsplit(")", 1)[1].split()
            total_ticks += int(fields[11]) + int(fields[12])
        except (OSError, IndexError, ValueError):
            continue
    return total_ticks / CLK_TCK


def process_status_kb(pid: int, key: str) -> float | None:
    try:
        with open(f"/proc/{pid}/status", encoding="utf-8") as handle:
            for line in handle:
                if line.startswith(key + ":"):
                    return float(line.split()[1])
    except (OSError, ValueError, IndexError):
        return None
    return None


def process_rss_mb(pid: int) -> float | None:
    value = process_status_kb(pid, "VmRSS")
    return round(value / 1024.0, 2) if value is not None else None


def process_peak_rss_mb(pid: int) -> float | None:
    value = process_status_kb(pid, "VmHWM")
    if value is None:
        value = process_status_kb(pid, "VmRSS")
    return round(value / 1024.0, 2) if value is not None else None


def process_baseline_mb(pid: int) -> float | None:
    return process_rss_mb(pid)


class RssSampler:
    """Sample a process RSS periodically in a background thread."""

    def __init__(self, pid: int, interval: float = 0.1) -> None:
        self.pid = pid
        self.interval = interval
        self.samples: list[float] = []
        self._stop = threading.Event()
        self._thread = threading.Thread(target=self._run, daemon=True)

    def _run(self) -> None:
        while not self._stop.is_set():
            value = process_rss_mb(self.pid)
            if value is not None:
                self.samples.append(value)
            self._stop.wait(self.interval)

    def __enter__(self) -> "RssSampler":
        self._thread.start()
        return self

    def __exit__(self, *exc: object) -> None:
        self._stop.set()
        self._thread.join(timeout=2.0)

    @property
    def peak_mb(self) -> float | None:
        return max(self.samples) if self.samples else process_rss_mb(self.pid)


# ---------------------------------------------------------------------------
# HTTP
# ---------------------------------------------------------------------------


def http_get_url(url: str, timeout: float = 30.0) -> tuple[int, dict[str, str], bytes]:
    parsed = urllib.parse.urlsplit(url)
    host = parsed.hostname or "127.0.0.1"
    port = parsed.port or (443 if parsed.scheme == "https" else 80)
    path = parsed.path or "/"
    if parsed.query:
        path += "?" + parsed.query
    connection = http.client.HTTPConnection(host, port, timeout=timeout)
    try:
        connection.request("GET", path, headers={"Connection": "close"})
        response = connection.getresponse()
        body = response.read()
        headers = {key.lower(): value for key, value in response.getheaders()}
        return response.status, headers, body
    finally:
        connection.close()


def http_get(
    base_url: str, path: str, timeout: float = 30.0
) -> tuple[int, dict[str, str], bytes]:
    return http_get_url(base_url.rstrip("/") + path, timeout=timeout)


def timed_get(
    base_url: str, path: str, timeout: float = 30.0
) -> tuple[float, int, bytes]:
    """Issue one GET over a fresh loopback connection; return elapsed seconds."""
    started = time.perf_counter()
    status, _, body = http_get(base_url, path, timeout=timeout)
    elapsed = time.perf_counter() - started
    return elapsed, status, body


# ---------------------------------------------------------------------------
# Response verification
# ---------------------------------------------------------------------------


def parse_render_payload(body: bytes) -> list[dict[str, object]]:
    try:
        payload = json.loads(body.decode("utf-8"))
    except (UnicodeDecodeError, json.JSONDecodeError) as error:
        raise BenchError(f"response is not valid JSON: {error}") from error
    if not isinstance(payload, list):
        raise BenchError("render response is not a JSON array")
    return payload


def compare_render_payloads(
    oracle_payload: list[dict[str, object]],
    subject_payload: list[dict[str, object]],
    tolerance: float = 1e-6,
) -> dict[str, object]:
    oracle_items = sorted(oracle_payload, key=lambda item: str(item.get("target", "")))
    subject_items = sorted(subject_payload, key=lambda item: str(item.get("target", "")))
    result: dict[str, object] = {
        "matched": True,
        "oracle_series": len(oracle_items),
        "subject_series": len(subject_items),
        "points_compared": 0,
        "max_abs_diff": 0.0,
        "differences": [],
    }
    differences: list[str] = result["differences"]  # type: ignore[assignment]
    if len(oracle_items) != len(subject_items):
        result["matched"] = False
        differences.append(
            f"series count differs: oracle={len(oracle_items)} subject={len(subject_items)}"
        )
        return result
    max_diff = 0.0
    compared = 0
    for oracle_item, subject_item in zip(oracle_items, subject_items):
        oracle_name = str(oracle_item.get("target", ""))
        subject_name = str(subject_item.get("target", ""))
        if oracle_name != subject_name:
            result["matched"] = False
            differences.append(f"target differs: oracle={oracle_name!r} subject={subject_name!r}")
            continue
        if ";" in oracle_name:
            if oracle_item.get("tags") != subject_item.get("tags"):
                result["matched"] = False
                differences.append(
                    f"tags differ for {oracle_name!r}: "
                    f"oracle={oracle_item.get('tags')} subject={subject_item.get('tags')}"
                )
        oracle_points = oracle_item.get("datapoints", [])
        subject_points = subject_item.get("datapoints", [])
        if not isinstance(oracle_points, list) or not isinstance(subject_points, list):
            result["matched"] = False
            differences.append(f"datapoints is not a list for {oracle_name!r}")
            continue
        if len(oracle_points) != len(subject_points):
            result["matched"] = False
            differences.append(
                f"point count differs for {oracle_name!r}: "
                f"oracle={len(oracle_points)} subject={len(subject_points)}"
            )
            continue
        for (oracle_value, oracle_ts), (subject_value, subject_ts) in zip(
            oracle_points, subject_points
        ):
            if int(oracle_ts) != int(subject_ts):
                result["matched"] = False
                differences.append(
                    f"timestamp differs for {oracle_name!r}: oracle={oracle_ts} subject={subject_ts}"
                )
                break
            if oracle_value is None or subject_value is None:
                if oracle_value is not subject_value:
                    result["matched"] = False
                    differences.append(
                        f"null mismatch for {oracle_name!r} at {oracle_ts}: "
                        f"oracle={oracle_value} subject={subject_value}"
                    )
                    break
                continue
            diff = abs(float(oracle_value) - float(subject_value))
            max_diff = max(max_diff, diff)
            compared += 1
            if diff > tolerance:
                result["matched"] = False
                differences.append(
                    f"value differs for {oracle_name!r} at {oracle_ts}: "
                    f"oracle={oracle_value} subject={subject_value} diff={diff}"
                )
                break
    result["points_compared"] = compared
    result["max_abs_diff"] = round(max_diff, 9)
    if len(differences) > 10:
        del differences[10:]
    return result


# ---------------------------------------------------------------------------
# Prometheus scraping
# ---------------------------------------------------------------------------


def parse_prometheus(text: str) -> list[tuple[str, dict[str, str], float]]:
    samples: list[tuple[str, dict[str, str], float]] = []
    for raw_line in text.splitlines():
        line = raw_line.strip()
        if not line or line.startswith("#"):
            continue
        if "{" in line:
            name, rest = line.split("{", 1)
            labels_text, value_text = rest.rsplit("}", 1)
            labels = _parse_prometheus_labels(labels_text)
            value_parts = value_text.strip().split()
            if not value_parts:
                continue
            try:
                value = float(value_parts[0])
            except ValueError:
                continue
        else:
            parts = line.split()
            if len(parts) < 2:
                continue
            name, labels = parts[0], {}
            try:
                value = float(parts[1])
            except ValueError:
                continue
        samples.append((name, labels, value))
    return samples


def _parse_prometheus_labels(text: str) -> dict[str, str]:
    labels: dict[str, str] = {}
    index = 0
    length = len(text)
    while index < length:
        while index < length and text[index] in " ,":
            index += 1
        if index >= length:
            break
        equals = text.find("=", index)
        if equals < 0:
            break
        key = text[index:equals].strip()
        index = equals + 1
        while index < length and text[index] == " ":
            index += 1
        if index >= length or text[index] != '"':
            break
        index += 1
        value_chars: list[str] = []
        while index < length:
            char = text[index]
            if char == "\\" and index + 1 < length:
                next_char = text[index + 1]
                value_chars.append(
                    {"n": "\n", "t": "\t", "r": "\r"}.get(next_char, next_char)
                )
                index += 2
                continue
            if char == '"':
                index += 1
                break
            value_chars.append(char)
            index += 1
        labels[key] = "".join(value_chars)
    return labels


def prometheus_scrape(prometheus_url: str, timeout: float = 5.0) -> list[tuple[str, dict[str, str], float]]:
    status, _, body = http_get_url(
        prometheus_url.rstrip("/") + "/metrics", timeout=timeout
    )
    if status != 200:
        raise BenchError(f"Prometheus scrape returned HTTP {status}")
    return parse_prometheus(body.decode("utf-8", errors="replace"))


def counter_value(
    samples: list[tuple[str, dict[str, str], float]], name: str, **filters: str
) -> float:
    total = 0.0
    for metric_name, labels, value in samples:
        if metric_name != name:
            continue
        if any(labels.get(key) != str(want) for key, want in filters.items()):
            continue
        total += value
    return total


def histogram_snapshot(
    samples: list[tuple[str, dict[str, str], float]], base: str
) -> dict[str, object]:
    buckets: dict[str, float] = {}
    for name, labels, value in samples:
        if name == f"{base}_bucket":
            le = labels.get("le", "")
            buckets[le] = buckets.get(le, 0.0) + value
    return {
        "buckets": buckets,
        "sum": counter_value(samples, f"{base}_sum"),
        "count": counter_value(samples, f"{base}_count"),
    }


def histogram_quantile(q: float, buckets: dict[str, float], count: float) -> float | None:
    if count <= 0:
        return None
    items: list[tuple[float, float]] = []
    for le_text, cumulative in buckets.items():
        le = math.inf if le_text.lower() in ("+inf", "inf") else float(le_text)
        items.append((le, cumulative))
    items.sort()
    rank = q * count
    previous_le = 0.0
    previous_cumulative = 0.0
    for le, cumulative in items:
        if cumulative >= rank:
            if math.isinf(le):
                return previous_le
            if cumulative == previous_cumulative:
                return le
            return previous_le + (le - previous_le) * (
                (rank - previous_cumulative) / (cumulative - previous_cumulative)
            )
        previous_le = le
        previous_cumulative = cumulative
    return None


def histogram_delta(
    before: dict[str, object], after: dict[str, object]
) -> dict[str, float | int | None]:
    before_buckets = before["buckets"]
    after_buckets = after["buckets"]
    assert isinstance(before_buckets, dict) and isinstance(after_buckets, dict)
    deltas: dict[str, float] = {}
    for le in set(before_buckets) | set(after_buckets):
        delta = float(after_buckets.get(le, 0.0)) - float(before_buckets.get(le, 0.0))
        deltas[le] = max(0.0, delta)
    count = float(after["count"]) - float(before["count"])
    total_seconds = float(after["sum"]) - float(before["sum"])
    p50 = histogram_quantile(0.50, deltas, count)
    p95 = histogram_quantile(0.95, deltas, count)
    p99 = histogram_quantile(0.99, deltas, count)
    return {
        "count": int(round(count)),
        "sum_seconds": total_seconds,
        "mean_ms": (total_seconds / count * 1000.0) if count > 0 else None,
        "p50_ms": (p50 * 1000.0) if p50 is not None else None,
        "p95_ms": (p95 * 1000.0) if p95 is not None else None,
        "p99_ms": (p99 * 1000.0) if p99 is not None else None,
    }


# ---------------------------------------------------------------------------
# ClickHouse query log timing
# ---------------------------------------------------------------------------


def query_log_stats(
    clickhouse_url: str,
    database: str,
    user: str,
    password: str,
    start_micros: int,
    end_micros: int,
    expected_count: int,
    timeout: float,
) -> dict[str, object] | None:
    """Query `system.query_log` for SELECT measurements in a time window.

    Returns None when query_log is unavailable or the expected rows never
    appear (for example a service container whose query_log flush interval is
    longer than the poll timeout); callers fall back to the Prometheus
    histogram.
    """
    sql = (
        "SELECT count(), "
        "quantileExact(0.5)(query_duration_ms), "
        "quantileExact(0.95)(query_duration_ms), "
        "quantileExact(0.99)(query_duration_ms), "
        "avg(query_duration_ms), "
        "sum(query_duration_ms) "
        "FROM system.query_log "
        "WHERE type = 'QueryFinish' AND query_kind = 'Select' "
        f"AND toUnixTimestamp64Micro(event_time_microseconds) >= {int(start_micros)} "
        f"AND toUnixTimestamp64Micro(event_time_microseconds) <= {int(end_micros)} "
        "AND position(query, 'FORMAT TabSeparatedRaw') > 0 "
        f"AND position(query, '{database}') > 0"
    )
    deadline = time.monotonic() + timeout
    last_error = ""
    while True:
        try:
            output = ch_query(
                clickhouse_url, sql, user=user, password=password, timeout=30
            ).strip()
            if output:
                parts = output.split("\t")
                count = int(parts[0])
                if count > 0 and count >= expected_count:
                    return {
                        "source": "system.query_log",
                        "query_count": count,
                        "prometheus_query_count": expected_count,
                        "p50_ms": round(float(parts[1]), 3),
                        "p95_ms": round(float(parts[2]), 3),
                        "p99_ms": round(float(parts[3]), 3),
                        "mean_ms": round(float(parts[4]), 3),
                    }
                if count > 0 and time.monotonic() >= deadline:
                    # query_log exists but count lags expected; if close enough
                    # still usable, otherwise fall back.
                    if count * 0.9 >= expected_count:
                        return {
                            "source": "system.query_log",
                            "query_count": count,
                            "prometheus_query_count": expected_count,
                            "p50_ms": round(float(parts[1]), 3),
                            "p95_ms": round(float(parts[2]), 3),
                            "p99_ms": round(float(parts[3]), 3),
                            "mean_ms": round(float(parts[4]), 3),
                        }
                    return None
        except (BenchError, ValueError) as error:
            last_error = str(error)
            # query_log unavailable (disabled or no table yet).
            if "UNKNOWN_TABLE" in last_error or "Unknown table" in last_error or "doesn't exist" in last_error:
                return None
        if time.monotonic() >= deadline:
            return None
        time.sleep(0.15)


# ---------------------------------------------------------------------------
# Server lifecycle helpers used by loadtest/bench/soak
# ---------------------------------------------------------------------------


def resolve_oracle_defaults(args) -> tuple[str, str]:
    oracle_python = getattr(args, "oracle_python", None)
    if oracle_python is None:
        oracle_python = os.environ.get("GRAPHITE_WEB_PYTHON")
    if not oracle_python:
        default = pathlib.Path("/tmp/gw-venv/bin/python")
        oracle_python = str(default) if default.exists() else sys.executable
    oracle_pythonpath = getattr(args, "oracle_pythonpath", None)
    if oracle_pythonpath is None:
        oracle_pythonpath = os.environ.get("GRAPHITE_WEB_PYTHONPATH")
    if oracle_pythonpath is None:
        default_path = pathlib.Path("/tmp/graphite-web-1.1.10/webapp")
        oracle_pythonpath = str(default_path) if default_path.exists() else ""
    return oracle_python, oracle_pythonpath


def prepare_work_dir(work_dir: pathlib.Path) -> pathlib.Path:
    resolved = work_dir.resolve()
    if resolved == pathlib.Path("/") or resolved == ROOT.resolve():
        raise BenchError(f"refusing to use unsafe work directory {resolved}")
    if resolved.exists():
        shutil.rmtree(resolved)
    resolved.mkdir(parents=True, exist_ok=True)
    return resolved


def start_subject_and_wait(
    *,
    binary: pathlib.Path,
    clickhouse_url: str,
    database: str,
    table: str,
    user: str,
    password: str,
    http_port: int,
    prometheus_port: int,
    server_cpus: list[int],
    log_path: pathlib.Path,
    profile: str = "graphite-web",
    timeout: float = 20.0,
) -> subprocess.Popen:
    process = start_subject(
        binary=binary,
        clickhouse_url=clickhouse_url,
        database=database,
        table=table,
        user=user,
        password=password,
        http_port=http_port,
        prometheus_port=prometheus_port,
        server_cpus=server_cpus,
        log_path=log_path,
        profile=profile,
    )
    wait_for_http(f"http://127.0.0.1:{http_port}/readyz", process, timeout, "graphite-api")
    wait_for_http(f"http://127.0.0.1:{prometheus_port}/healthz", process, timeout, "graphite-api prometheus")
    return process


def start_oracle_and_wait(
    *,
    oracle_python: str,
    pyth_dir: pathlib.Path,
    oracle_pythonpath: str | None,
    cwd: pathlib.Path,
    port: int,
    server_cpus: list[int],
    log_path: pathlib.Path,
    timeout: float = 60.0,
) -> subprocess.Popen:
    process = start_oracle(
        oracle_python=oracle_python,
        pyth_dir=pyth_dir,
        oracle_pythonpath=oracle_pythonpath,
        cwd=cwd,
        port=port,
        server_cpus=server_cpus,
        log_path=log_path,
    )
    wait_for_http(
        f"http://127.0.0.1:{port}/render?target=bench.preflight&from=1&until=60&format=json",
        process,
        timeout,
        "graphite-web oracle",
    )
    return process


def cleanup_process(process: subprocess.Popen | None) -> None:
    if process is None:
        return
    try:
        if process.poll() is None:
            process.terminate()
            try:
                process.wait(timeout=5)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait(timeout=5)
    finally:
        log_handle = getattr(process, "_bench_log_handle", None)
        if log_handle is not None:
            try:
                log_handle.close()
            except OSError:
                pass

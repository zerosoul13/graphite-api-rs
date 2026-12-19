#!/usr/bin/env python3
"""Live validation for graphite-api-rs against a real ClickHouse instance.

Seeds the golden-signal fixtures and the draft starter-contract function
signals into `graphite.metrics`, then checks a running `graphite-api` binary:

- health/readiness, Graphite `/metrics` discovery, and the dedicated
  Prometheus surface on `GRAPHITE_API_PROMETHEUS_URL` (`/metrics` on the
  Graphite port is discovery, not Prometheus exposition)
- `/metrics/index.json` and `/metrics/find` (JSON and msgpack)
- all 12 functions in `fixtures/golden/functions.json`
- the draft contract function set (combine, transforms, gaps, counter,
  summarize, movingAverage, tags/seriesByTag) with Graphite-web grid semantics

Environment variables:
  CLICKHOUSE_URL       default http://127.0.0.1:8123
  CLICKHOUSE_USER      default brownfield
  CLICKHOUSE_PASSWORD  default brownfield-demo
  GRAPHITE_API_URL     default http://127.0.0.1:8080
  GRAPHITE_API_PROMETHEUS_URL  default http://127.0.0.1:9112
"""

from __future__ import annotations

import json
import math
import os
import sys
import time
import urllib.error
import urllib.parse
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
TOLERANCE = 1e-9

CLICKHOUSE_URL = os.environ.get("CLICKHOUSE_URL", "http://127.0.0.1:8123").rstrip("/")
CLICKHOUSE_USER = os.environ.get("CLICKHOUSE_USER", "brownfield")
CLICKHOUSE_PASSWORD = os.environ.get("CLICKHOUSE_PASSWORD", "brownfield-demo")
API_URL = os.environ.get("GRAPHITE_API_URL", "http://127.0.0.1:8080").rstrip("/")
PROMETHEUS_URL = os.environ.get(
    "GRAPHITE_API_PROMETHEUS_URL", "http://127.0.0.1:9112"
).rstrip("/")

SCHEMA = """
CREATE DATABASE IF NOT EXISTS graphite;
CREATE TABLE IF NOT EXISTS graphite.metrics
(
    metric String,
    value Float64,
    timestamp DateTime('UTC'),
    received_at DateTime64(3, 'UTC') DEFAULT now64(3)
)
ENGINE = ReplacingMergeTree(received_at)
PARTITION BY toYYYYMM(timestamp)
ORDER BY (metric, timestamp)
TTL toDateTime(timestamp) + INTERVAL 30 DAY DELETE
SETTINGS ttl_only_drop_parts = 1;
"""


class Failure(RuntimeError):
    pass


def require(condition: bool, message: str) -> None:
    if not condition:
        raise Failure(message)


def check(condition: bool, message: str) -> None:
    if condition:
        print(f"PASS: {message}")
    else:
        raise Failure(message)


def clickhouse(sql: str, body: str | None = None) -> str:
    request = urllib.request.Request(
        CLICKHOUSE_URL + "/",
        data=(body if body is not None else sql).encode("utf-8"),
        method="POST",
        headers={
            "X-ClickHouse-User": CLICKHOUSE_USER,
            "X-ClickHouse-Key": CLICKHOUSE_PASSWORD,
            "Content-Type": "text/plain; charset=utf-8",
        },
    )
    try:
        with urllib.request.urlopen(request, timeout=30) as response:
            return response.read().decode("utf-8")
    except urllib.error.HTTPError as error:
        detail = error.read().decode("utf-8", errors="replace")[:500]
        raise Failure(f"ClickHouse HTTP {error.code}: {detail}") from error


def apply_schema() -> None:
    for statement in SCHEMA.split(";"):
        statement = statement.strip()
        if statement:
            clickhouse(statement)


def insert_points(points: list[dict]) -> None:
    rows = "\n".join(json.dumps(point) for point in points)
    clickhouse(
        "INSERT INTO graphite.metrics (metric, value, timestamp) FORMAT JSONEachRow\n" + rows
    )


def get(
    path: str,
    query: dict | list | None = None,
    timeout: float = 20.0,
    base_url: str | None = None,
) -> tuple[int, bytes, dict]:
    url = (base_url or API_URL) + path
    if query:
        url += "?" + urllib.parse.urlencode(query, safe="(),'*:")
    try:
        with urllib.request.urlopen(url, timeout=timeout) as response:
            return response.status, response.read(), dict(response.headers)
    except urllib.error.HTTPError as error:
        return error.code, error.read(), dict(error.headers)


def get_json(path: str, query: dict | None = None):
    status, body, _ = get(path, query)
    if status >= 400:
        raise Failure(f"GET {path} {query} -> HTTP {status}: {body[:300]!r}")
    return json.loads(body.decode("utf-8"))


def render(targets: list[str], start: int, end: int):
    query = [("target", target) for target in targets]
    query += [("from", str(start)), ("until", str(end)), ("format", "json")]
    status, body, _ = get("/render", query)
    if status >= 400:
        raise Failure(f"render {targets} {start}..{end} -> HTTP {status}: {body[:300]!r}")
    return json.loads(body.decode("utf-8"))


def close(actual, expected) -> bool:
    if expected is None:
        return actual is None
    if not isinstance(actual, (int, float)) or isinstance(actual, bool):
        return False
    if not math.isfinite(float(actual)):
        return False
    return abs(float(actual) - float(expected)) <= TOLERANCE


def compare(actual_payload, expected: list[dict], start: int, step: int, label: str, exact_order: bool = False):
    require(
        isinstance(actual_payload, list) and len(actual_payload) == len(expected),
        f"{label}: expected {len(expected)} series, got {len(actual_payload) if isinstance(actual_payload, list) else type(actual_payload).__name__}",
    )
    if exact_order:
        actual_iter = list(zip(actual_payload, expected))
    else:
        by_name = {series.get("target"): series for series in actual_payload}
        actual_iter = []
        for item in expected:
            require(item["name"] in by_name, f"{label}: missing series {item['name']!r}; got {list(by_name)}")
            actual_iter.append((by_name[item["name"]], item))
    for actual, item in actual_iter:
        name = item["name"]
        require(actual.get("target") == name, f"{label}: series name {actual.get('target')!r}, expected {name!r}")
        datapoints = actual.get("datapoints")
        require(isinstance(datapoints, list), f"{label} {name}: datapoints not a list")
        expected_points = item["points"]
        require(
            len(datapoints) == len(expected_points),
            f"{label} {name}: {len(datapoints)} points, expected {len(expected_points)}",
        )
        for index, ((actual_value, actual_ts), (offset, expected_value)) in enumerate(
            zip(datapoints, expected_points)
        ):
            expected_ts = start + offset
            require(
                actual_ts == expected_ts,
                f"{label} {name}: point {index} timestamp {actual_ts}, expected {expected_ts}",
            )
            require(
                close(actual_value, expected_value),
                f"{label} {name}: point {index} value {actual_value!r}, expected {expected_value!r}",
            )
        if "tags" in item:
            require(actual.get("tags") == item["tags"], f"{label} {name}: tags {actual.get('tags')!r} != {item['tags']!r}")


def seed_golden(base: int, signals: dict) -> None:
    points = []
    step = signals["step_seconds"]
    for metric in signals["metrics"]:
        for index, value in enumerate(metric["values"]):
            points.append({"metric": metric["name"], "value": float(value), "timestamp": base + index * step})
    insert_points(points)


def seed_contract(base: int) -> None:
    points = []

    def add(metric: str, offset: int, value: float) -> None:
        points.append({"metric": metric, "value": value, "timestamp": base + offset})

    for offset, value in [(-240, 11), (-180, 12), (-120, 13), (-60, 14)]:
        add("gold.function.a", offset, value)
    for offset, value in [(-180, 21), (-120, 22), (-60, 23), (0, 24)]:
        add("gold.function.b", offset, value)
    for offset, value in [(-180, 10), (-120, 20), (-60, 30), (0, 40)]:
        add("gold.function.gauge", offset, value)
    for offset, value in [(-240, 10), (-120, 20), (0, 30)]:
        add("gold.function.gaps", offset, value)
    for metric in ["gold.function.counter", "gold.summarize.counter", "gold.moving.counter"]:
        for offset, value in [(-240, 100), (-180, 110), (-120, 105), (-60, 120), (0, 130)]:
            add(metric, offset, value)
    for offset, value in [(-120, 10), (-60, 12)]:
        add("gold.tagged.cpu;region=us;host=web2;host=web1", offset, value)
    for offset, value in [(-120, 20), (-60, 22)]:
        add("gold.tagged.cpu;region=us;host=web2", offset, value)
    add("gold.tagged.invalid;host=web1;broken", -120, 99)
    add("gold.tagged.invalid;host=web1;broken", -60, 99)
    insert_points(points)


def run() -> None:
    signals = json.loads((ROOT / "fixtures/golden/signals.json").read_text())
    functions = json.loads((ROOT / "fixtures/golden/functions.json").read_text())

    base = (int(time.time()) // 600) * 600 - 7200
    apply_schema()
    clickhouse(
        "DELETE FROM graphite.metrics WHERE metric LIKE 'golden.%' OR metric LIKE 'gold.%'"
    )
    seed_golden(base, signals)
    seed_contract(base)
    deadline = time.time() + 15
    while True:
        count = clickhouse(
            "SELECT count() FROM graphite.metrics FINAL WHERE metric LIKE 'golden.%' OR metric LIKE 'gold.%'"
        ).strip()
        if int(count) == 80 + 36:
            break
        if time.time() > deadline:
            raise Failure(f"expected 116 seeded rows, ClickHouse has {count}")
        time.sleep(0.2)
    print(f"PASS: seeded 116 points (base={base})")

    status, body, _ = get("/readyz")
    require(status == 200 and body.strip() == b"ready", f"/readyz -> {status} {body!r}")
    print("PASS: /readyz healthy")

    names = get_json("/metrics/index.json")
    for metric in ["golden.counter.requests", "golden.gauge.cpu", "gold.tagged.cpu;host=web1;region=us"]:
        require(metric in names, f"index.json missing {metric}; got {names}")
    require(not any("invalid" in metric for metric in names), f"invalid tagged metric leaked into index: {names}")
    print("PASS: /metrics/index.json")

    query = urllib.parse.urlencode({"query": "golden.*.*", "format": "json"})
    status, body, _ = get("/metrics/find?" + query)
    require(status == 200, f"/metrics/find -> {status}")
    nodes = json.loads(body)
    leaves = {node["path"] for node in nodes if node.get("is_leaf")}
    for metric in [m["name"] for m in signals["metrics"]]:
        require(metric in leaves, f"find missing leaf {metric}; got {sorted(leaves)}")
    print("PASS: /metrics/find json")

    query = urllib.parse.urlencode({"query": "golden.*", "format": "msgpack"})
    status, body, _ = get("/metrics/find?" + query)
    require(status == 200 and body, f"/metrics/find msgpack -> {status}")
    print("PASS: /metrics/find msgpack")

    # Golden fixture functions: the fixture encodes 20 points at base..base+19*60.
    # Graphite-web grid semantics `(from, until]` render that window by querying
    # from base-60 through base+19*60.
    golden_start = base - 60
    golden_end = base + 19 * 60
    for case in functions["functions"]:
        payload = render([case["target"]], golden_start, golden_end)
        expected = [{
            "name": case["expected_name"],
            "points": [(index * 60, value) for index, value in enumerate(case["expected_values"])],
        }]
        compare(payload, expected, base, 60, f"golden {case['name']}")
    print(f"PASS: {len(functions['functions'])} golden fixture functions")

    # Draft starter contract: combine
    payload = render(
        [
            "sumSeries(gold.function.a,gold.function.b)",
            "averageSeries(gold.function.a,gold.function.b)",
            "maxSeries(gold.function.a,gold.function.b)",
            "diffSeries(gold.function.a,gold.function.b)",
        ],
        base - 240,
        base,
    )
    compare(
        payload,
        [
            {"name": "sumSeries(gold.function.a,gold.function.b)", "points": [(-180, 33), (-120, 35), (-60, 37), (0, 24)]},
            {"name": "averageSeries(gold.function.a,gold.function.b)", "points": [(-180, 16.5), (-120, 17.5), (-60, 18.5), (0, 24)]},
            {"name": "maxSeries(gold.function.a,gold.function.b)", "points": [(-180, 21), (-120, 22), (-60, 23), (0, 24)]},
            {"name": "diffSeries(gold.function.a,gold.function.b)", "points": [(-180, -9), (-120, -9), (-60, -9), (0, 24)]},
        ],
        base,
        60,
        "contract combine",
        exact_order=True,
    )
    print("PASS: contract combine functions")

    payload = render(
        [
            "scale(gold.function.gauge,2)",
            "offset(gold.function.gauge,5)",
            "aliasByNode(gold.function.gauge,0)",
            "aliasByNode(gold.function.gauge,1)",
        ],
        base - 240,
        base,
    )
    compare(
        payload,
        [
            {"name": "scale(gold.function.gauge,2)", "points": [(-180, 20), (-120, 40), (-60, 60), (0, 80)]},
            {"name": "offset(gold.function.gauge,5)", "points": [(-180, 15), (-120, 25), (-60, 35), (0, 45)]},
            {"name": "gold", "points": [(-180, 10), (-120, 20), (-60, 30), (0, 40)]},
            {"name": "function", "points": [(-180, 10), (-120, 20), (-60, 30), (0, 40)]},
        ],
        base,
        60,
        "contract transforms",
        exact_order=True,
    )
    print("PASS: contract transform functions")

    payload = render(
        ["keepLastValue(gold.function.gaps)", "transformNull(gold.function.gaps,-1)"],
        base - 300,
        base,
    )
    compare(
        payload,
        [
            {"name": "keepLastValue(gold.function.gaps)", "points": [(-240, 10), (-180, 10), (-120, 20), (-60, 20), (0, 30)]},
            {"name": "transformNull(gold.function.gaps,-1)", "points": [(-240, 10), (-180, -1), (-120, 20), (-60, -1), (0, 30)]},
        ],
        base,
        60,
        "contract gaps",
        exact_order=True,
    )
    print("PASS: contract gap functions")

    payload = render(["nonNegativeDerivative(gold.function.counter)"], base - 300, base)
    compare(
        payload,
        [{"name": "nonNegativeDerivative(gold.function.counter)", "points": [(-240, None), (-180, 10), (-120, None), (-60, 15), (0, 10)]}],
        base,
        60,
        "contract counter",
    )
    print("PASS: contract nonNegativeDerivative")

    payload = render(['summarize(gold.summarize.counter,"2min","sum")'], base - 300, base)
    compare(
        payload,
        [{"name": 'summarize(gold.summarize.counter, "2min", "sum")', "points": [(-240, 210), (-120, 225), (0, 130)]}],
        base,
        120,
        "contract summarize",
    )
    print("PASS: contract summarize")

    payload = render(["movingAverage(gold.moving.counter,2)"], base - 300, base)
    compare(
        payload,
        [{"name": "movingAverage(gold.moving.counter,2)", "points": [(-240, 100), (-180, 105), (-120, 107.5), (-60, 112.5), (0, 125)]}],
        base,
        60,
        "contract movingAverage",
    )
    print("PASS: contract movingAverage (graphite-web trailing window)")

    payload = render(["seriesByTag('name=gold.tagged.cpu','host=web1')"], base - 180, base - 60)
    compare(
        payload,
        [{
            "name": "gold.tagged.cpu;host=web1;region=us",
            "points": [(-120, 10), (-60, 12)],
            "tags": {"name": "gold.tagged.cpu", "host": "web1", "region": "us"},
        }],
        base,
        60,
        "contract seriesByTag host=web1",
    )
    payload = render(["seriesByTag('name=gold.tagged.cpu')"], base - 180, base - 60)
    compare(
        payload,
        [
            {
                "name": "gold.tagged.cpu;host=web1;region=us",
                "points": [(-120, 10), (-60, 12)],
                "tags": {"name": "gold.tagged.cpu", "host": "web1", "region": "us"},
            },
            {
                "name": "gold.tagged.cpu;host=web2;region=us",
                "points": [(-120, 20), (-60, 22)],
                "tags": {"name": "gold.tagged.cpu", "host": "web2", "region": "us"},
            },
        ],
        base,
        60,
        "contract seriesByTag name",
    )
    payload = render(["gold.tagged.cpu;host=web1;region=us"], base - 180, base - 60)
    compare(
        payload,
        [{
            "name": "gold.tagged.cpu;host=web1;region=us",
            "points": [(-120, 10), (-60, 12)],
            "tags": {"name": "gold.tagged.cpu", "host": "web1", "region": "us"},
        }],
        base,
        60,
        "contract direct canonical tagged query",
    )
    payload = render(["seriesByTag('name=gold.tagged.invalid')"], base - 180, base - 60)
    require(payload == [], f"invalid tagged metric returned series: {payload}")
    print("PASS: contract tags/seriesByTag")

    # Graphite-web RemoteFinder tag autocomplete: Grafana's Graphite datasource
    # tag fetch calls GET /tags/autoComplete/tags?tagPrefix=&limit=5000&local=1
    # and decodes the response as a JSON list (BRO-126).
    status, body, headers = get(
        "/tags/autoComplete/tags",
        {"tagPrefix": "", "limit": "5000", "local": "1"},
    )
    require(
        status == 200,
        f"/tags/autoComplete/tags Grafana fetch -> {status} {body[:200]!r}",
    )
    content_type = headers.get("Content-Type") or headers.get("content-type") or ""
    require(
        content_type.startswith("application/json"),
        f"/tags/autoComplete/tags content type {content_type!r}",
    )
    tags_payload = json.loads(body.decode("utf-8"))
    require(
        isinstance(tags_payload, list),
        f"/tags/autoComplete/tags did not return a JSON list: {tags_payload!r}",
    )
    for tag in ("host", "name", "region"):
        require(tag in tags_payload, f"/tags/autoComplete/tags missing {tag!r}: {tags_payload}")
    require(
        tags_payload == sorted(tags_payload),
        f"/tags/autoComplete/tags not deterministically sorted: {tags_payload}",
    )
    status, body, _ = get(
        "/tags/autoComplete/tags",
        {"tagPrefix": "ho", "limit": "5000", "local": "1"},
    )
    require(status == 200 and json.loads(body) == ["host"], f"tagPrefix filter -> {status} {body!r}")
    query = [("expr[]", "name=gold.tagged.cpu"), ("limit", "5000"), ("local", "1")]
    status, body, _ = get("/tags/autoComplete/tags", query)
    require(
        status == 200 and json.loads(body) == ["host", "region"],
        f"expr[] name=gold.tagged.cpu -> {status} {body!r}",
    )
    status, body, _ = get(
        "/tags/autoComplete/tags",
        {"expr": "name=gold.missing", "limit": "5000", "local": "1"},
    )
    require(status == 200 and json.loads(body) == [], f"empty tag result -> {status} {body!r}")

    status, body, _ = get(
        "/tags/autoComplete/values",
        {"tag": "host", "limit": "5000", "local": "1"},
    )
    require(
        status == 200 and json.loads(body) == ["web1", "web2"],
        f"/tags/autoComplete/values tag=host -> {status} {body!r}",
    )
    status, body, _ = get(
        "/tags/autoComplete/values",
        {"tag": "host", "valuePrefix": "web1", "limit": "5000", "local": "1"},
    )
    require(
        status == 200 and json.loads(body) == ["web1"],
        f"valuePrefix filter -> {status} {body!r}",
    )
    query = [("expr", "name=gold.tagged.cpu"), ("tag", "host"), ("limit", "5000"), ("local", "1")]
    status, body, _ = get("/tags/autoComplete/values", query)
    require(
        status == 200 and json.loads(body) == ["web1", "web2"],
        f"values with expr -> {status} {body!r}",
    )
    status, body, _ = get("/tags/autoComplete/values", {"limit": "5000", "local": "1"})
    require(status == 400, f"values without tag -> {status} {body[:200]!r}")
    require(
        json.loads(body) == {"error": "no tag specified"},
        f"values without tag error body: {body!r}",
    )
    print("PASS: /tags/autoComplete/tags and values (Grafana tag fetch)")

    payload = render(["golden.gauge.cpu"], base - 60, base + 19 * 60)
    require(len(payload) == 1 and len(payload[0]["datapoints"]) == 20, "maxDataPoints baseline failed")
    query = [
        ("target", "golden.gauge.cpu"),
        ("from", str(base - 60)),
        ("until", str(base + 19 * 60)),
        ("maxDataPoints", "5"),
        ("format", "json"),
    ]
    status, body, _ = get("/render", query)
    require(status == 200, f"maxDataPoints render -> {status} {body[:200]!r}")
    payload = json.loads(body)
    require(len(payload[0]["datapoints"]) <= 5, f"maxDataPoints=5 returned {len(payload[0]['datapoints'])} points")
    print("PASS: maxDataPoints consolidation")

    status, body, _ = get("/render", {"target": "madeUp(x)", "from": "-1h", "until": "now"})
    require(status == 400, f"unsupported function -> {status} {body!r}")
    status, body, _ = get("/render", {"target": "golden.gauge.cpu", "from": "-60d", "until": "now"})
    require(status == 400, f"range limit -> {status} {body!r}")
    print("PASS: error handling (400 for unsupported function and excessive range)")

    # Graphite `/metrics` discovery must not be shadowed by Prometheus output.
    status, body, _ = get("/metrics")
    require(status == 400, f"/metrics without query -> {status} {body[:200]!r}")
    try:
        metrics_error = json.loads(body)
    except Exception as error:  # noqa: BLE001
        raise Failure(f"/metrics error body is not JSON: {body!r} ({error})")
    require(
        metrics_error == {"errors": {"query": "this parameter is required."}},
        f"/metrics error body: {body!r}",
    )
    query = urllib.parse.urlencode({"query": "golden.gauge.*", "format": "json"})
    status, body, _ = get("/metrics?" + query)
    require(status == 200, f"/metrics discovery -> {status} {body[:200]!r}")
    require(b"golden.gauge.cpu" in body, "/metrics discovery missing golden.gauge.cpu")

    # Dedicated Prometheus listener (PROMETHEUS_ADDR, contract port 9112).
    status, body, _ = get("/healthz", base_url=PROMETHEUS_URL)
    require(status == 200, f"Prometheus listener /healthz -> {status}")
    status, body, _ = get("/metrics", base_url=PROMETHEUS_URL)
    text = body.decode("utf-8")
    require(status == 200, f"Prometheus /metrics -> {status}")
    for needle in [
        'brownfield_graphite_api_http_requests_total{method="GET",route="render",status="200"}',
        'brownfield_graphite_api_query_errors_total{route="render"}',
        'brownfield_graphite_api_http_errors_total',
        'brownfield_graphite_api_render_function_requests_total{function="sumSeries"}',
        'brownfield_graphite_api_render_function_requests_total{function="other"}',
        'brownfield_graphite_api_http_request_duration_seconds_count{method="GET",route="render"}',
        "brownfield_graphite_api_clickhouse_queries_total",
        "brownfield_graphite_api_clickhouse_query_rows_total",
        "brownfield_graphite_api_clickhouse_query_errors_total",
        "brownfield_graphite_api_clickhouse_query_duration_seconds_count",
        "brownfield_graphite_api_build_info",
    ]:
        require(needle in text, f"Prometheus /metrics missing {needle}")
    require(
        "brownfield_graphite_api_http_responses_total" not in text,
        "obsolete http_responses_total metric still exported",
    )
    print(
        "PASS: Prometheus /metrics surface on dedicated listener; "
        "/metrics on Graphite port is discovery"
    )


if __name__ == "__main__":
    try:
        run()
    except Failure as error:
        print(f"FAIL: {error}", file=sys.stderr)
        sys.exit(1)
    print("Live verification passed.")

#!/usr/bin/env python3
"""Generate the request -> response parity fixture for `/metrics/find` and
`/metrics/expand` from the pinned graphite-api 1.1.3 oracle.

Usage:
  python3 scripts/generate_find_expand_parity.py \
      --oracle-dir /path/to/graphite-api-1.1.3 \
      --output fixtures/oracle/metrics-find-expand.json

The pinned oracle checkout is brutasse/graphite-api v1.1.3
(0886b7adcf985a1e8bcb084f6dd1dc166a3f3dff). The generator needs the oracle's
Python dependencies (Flask, PyYAML, pytz, six, structlog, tzlocal); it installs
empty `cairocffi`/`cairo` stub modules when cairo is unavailable so importing
the render module works without native cairo bindings.

Deterministic intervals: graphite-api's Whisper finder derives leaf intervals
from wall-clock time and file mtime. To make `format=json` responses
reproducible and directly comparable to ClickHouse discovery (which reports the
stored data coverage `[min_ts, max_ts + 60]`), this generator pins the finder's
clock and file mtimes to `max_ts + 60` and creates each Whisper archive with
`maxRetention = max_ts + 60 - min_ts`. Every metric in the seed therefore has
`max_ts = BASE + 60` and the oracle interval matches the ClickHouse interval.
"""

from __future__ import annotations

import argparse
import json
import os
import sys
import tempfile
import types
import urllib.parse
from pathlib import Path

ORACLE_VERSION = "1.1.3"
ORACLE_COMMIT = "0886b7adcf985a1e8bcb084f6dd1dc166a3f3dff"
BASE = 1_700_000_040
MAX_TS = BASE + 60
FINDER_NOW = MAX_TS + 60
UPDATE_NOW = MAX_TS + 1


def seed_metrics() -> list[dict[str, object]]:
    return [
        {"name": "test.foo", "points": [(BASE, 1.0), (BASE + 60, 2.0)]},
        {"name": "test.bar.baz", "points": [(BASE + 60, 3.0)]},
        {"name": "test.wat.welp", "points": [(BASE + 60, 4.0)]},
        {"name": "golden.gauge.cpu", "points": [(BASE, 20.0), (BASE + 60, 24.0)]},
        {"name": "golden.gauge.memory", "points": [(BASE, 70.0), (BASE + 60, 68.0)]},
        {"name": "golden.counter.requests", "points": [(BASE + 60, 1000.0)]},
        {"name": "gold.tagged.cpu;host=web1;region=us", "points": [(BASE + 60, 10.0)]},
        {"name": "gold.tagged.cpu;host=web2;region=us", "points": [(BASE + 60, 20.0)]},
        {"name": "dup", "points": [(BASE + 60, 5.0)]},
        {"name": "dup.child", "points": [(BASE + 60, 6.0)]},
        {"name": "top", "points": [(BASE + 60, 7.0)]},
        {"name": "esc.foo*bar", "points": [(BASE + 60, 8.0)]},
        {"name": "esc.fooXbar", "points": [(BASE + 60, 9.0)]},
    ]


def cases() -> list[tuple[str, str, list[tuple[str, str]]]]:
    def get(case_id: str, endpoint: str, params: list[tuple[str, str]] = None):
        return (case_id, endpoint, params or [])

    return [
        get("find-missing-query", "/metrics/find"),
        get(
            "find-validation-errors",
            "/metrics/find",
            [
                ("query", "test.*"),
                ("wildcards", "aaa"),
                ("from", "x"),
                ("until", "y"),
                ("position", "z"),
            ],
        ),
        get("find-invalid-format", "/metrics/find", [("query", "test.*"), ("format", "bogus")]),
        get("find-treejson-default", "/metrics/find", [("query", "test.*")]),
        get(
            "find-treejson-explicit",
            "/metrics/find",
            [("query", "test.*"), ("format", "treejson")],
        ),
        get(
            "find-treejson-wildcards",
            "/metrics/find",
            [("query", "test.*"), ("wildcards", "1")],
        ),
        get(
            "find-treejson-wildcards-all-leaves",
            "/metrics/find",
            [("query", "golden.gauge.*"), ("format", "treejson"), ("wildcards", "1")],
        ),
        get(
            "find-completer-single-no-wildcard",
            "/metrics/find",
            [("query", "golden.gauge.*"), ("format", "completer"), ("wildcards", "1")],
        ),
        get(
            "find-json-from-until-ignored",
            "/metrics/find",
            [("query", "test.*"), ("format", "json"), ("from", "0"), ("until", "100")],
        ),
        get(
            "find-json-position-ignored",
            "/metrics/find",
            [("query", "test.*"), ("format", "json"), ("position", "0")],
        ),
        get(
            "find-treejson-root",
            "/metrics/find",
            [("query", "*"), ("format", "treejson")],
        ),
        get(
            "find-treejson-branch-and-leaf-same-path",
            "/metrics/find",
            [("query", "dup"), ("format", "treejson")],
        ),
        get(
            "find-treejson-jsonp-ignored",
            "/metrics/find",
            [("query", "test.*"), ("format", "treejson"), ("jsonp", "foo")],
        ),
        get("find-completer", "/metrics/find", [("query", "test.*"), ("format", "completer")]),
        get(
            "find-completer-wildcards",
            "/metrics/find",
            [("query", "test.*"), ("format", "completer"), ("wildcards", "1")],
        ),
        get(
            "find-nodelist",
            "/metrics/find",
            [("query", "*.*.*"), ("format", "nodelist")],
        ),
        get(
            "find-nodelist-position",
            "/metrics/find",
            [("query", "*.*.*"), ("format", "nodelist"), ("position", "0")],
        ),
        get(
            "find-nodelist-negative-position",
            "/metrics/find",
            [("query", "test.*"), ("format", "nodelist"), ("position", "-2")],
        ),
        get("find-json", "/metrics/find", [("query", "test.*"), ("format", "json")]),
        get(
            "find-json-tag-wildcard",
            "/metrics/find",
            [("query", "gold.tagged.*"), ("format", "json")],
        ),
        get(
            "find-json-tag-exact",
            "/metrics/find",
            [
                ("query", "gold.tagged.cpu;host=web1;region=us"),
                ("format", "json"),
            ],
        ),
        get(
            "find-json-braces",
            "/metrics/find",
            [("query", "golden.{gauge,counter}.*"), ("format", "json")],
        ),
        get(
            "find-json-globstar",
            "/metrics/find",
            [("query", "golden.**"), ("format", "json")],
        ),
        get(
            "find-json-globstar-middle",
            "/metrics/find",
            [("query", "golden.*.**"), ("format", "json")],
        ),
        get(
            "find-json-char-class",
            "/metrics/find",
            [("query", "t?st.[bf]*"), ("format", "json")],
        ),
        get(
            "find-json-negated-class",
            "/metrics/find",
            [("query", "test.[!b]*"), ("format", "json")],
        ),
        get(
            "find-json-branch-and-leaf-same-path",
            "/metrics/find",
            [("query", "dup"), ("format", "json")],
        ),
        get(
            "find-json-escaped-literal",
            "/metrics/find",
            [("query", "esc.foo\\*bar"), ("format", "json")],
        ),
        get(
            "find-json-unescaped-glob",
            "/metrics/find",
            [("query", "esc.foo*bar"), ("format", "json")],
        ),
        get(
            "find-json-no-match",
            "/metrics/find",
            [("query", "missing.*"), ("format", "json")],
        ),
        get(
            "find-json-jsonp",
            "/metrics/find",
            [("query", "test.*"), ("format", "json"), ("jsonp", "foo")],
        ),
        get("find-metrics-alias", "/metrics", [("query", "test.*"), ("format", "json")]),
        get("find-q-is-not-query", "/metrics/find", [("q", "test.*")]),
        get("find-error-jsonp", "/metrics/find", [("jsonp", "foo")]),
        get(
            "find-wildcards-nonzero-truthy",
            "/metrics/find",
            [("query", "test.*"), ("format", "treejson"), ("wildcards", "2")],
        ),
        get(
            "find-treejson-no-match",
            "/metrics/find",
            [("query", "missing.*"), ("format", "treejson")],
        ),
        get("find-json-globstar-root", "/metrics/find", [("query", "**"), ("format", "json")]),
        get(
            "find-json-globstar-nested",
            "/metrics/find",
            [("query", "golden.**.cpu"), ("format", "json")],
        ),
        get(
            "find-json-globstar-leading",
            "/metrics/find",
            [("query", "**.cpu"), ("format", "json")],
        ),
        get(
            "find-json-brace-nested",
            "/metrics/find",
            [("query", "test.{f{o,oo},bar}"), ("format", "json")],
        ),
        get(
            "find-json-char-range",
            "/metrics/find",
            [("query", "test.[a-z]oo"), ("format", "json")],
        ),
        get(
            "find-json-escaped-glob-trailing",
            "/metrics/find",
            [("query", "esc.foo\\*bar.*"), ("format", "json")],
        ),
        get(
            "find-completer-duplicate-path",
            "/metrics/find",
            [("query", "dup"), ("format", "completer")],
        ),
        get(
            "find-json-empty-query",
            "/metrics/find",
            [("query", ""), ("format", "json")],
        ),
        get(
            "find-json-trailing-dot",
            "/metrics/find",
            [("query", "test."), ("format", "json")],
        ),
        get(
            "find-treejson-trailing-dot",
            "/metrics/find",
            [("query", "dup."), ("format", "treejson")],
        ),
        get(
            "find-completer-trailing-dot",
            "/metrics/find",
            [("query", "test."), ("format", "completer")],
        ),
        get(
            "find-json-empty-middle-segment",
            "/metrics/find",
            [("query", "test..foo"), ("format", "json")],
        ),
        get("find-json-dot", "/metrics/find", [("query", "."), ("format", "json")]),
        get("find-json-double-dot", "/metrics/find", [("query", ".."), ("format", "json")]),
        get("expand-missing-query", "/metrics/expand"),
        get(
            "expand-validation-errors",
            "/metrics/expand",
            [("query", "test.*"), ("leavesOnly", "bbb"), ("groupByExpr", "aaa")],
        ),
        get("expand-branches-and-leaves", "/metrics/expand", [("query", "test.*")]),
        get(
            "expand-leaves-only",
            "/metrics/expand",
            [("query", "test.*"), ("leavesOnly", "1")],
        ),
        get(
            "expand-group-by-expr",
            "/metrics/expand",
            [("query", "test.*"), ("groupByExpr", "1")],
        ),
        get(
            "expand-leaves-only-grouped",
            "/metrics/expand",
            [("query", "test.*"), ("leavesOnly", "1"), ("groupByExpr", "1")],
        ),
        get(
            "expand-multiple-queries",
            "/metrics/expand",
            [("query", "test.*"), ("query", "golden.gauge.*")],
        ),
        get(
            "expand-multiple-queries-grouped",
            "/metrics/expand",
            [("query", "test.*"), ("query", "golden.gauge.*"), ("groupByExpr", "1")],
        ),
        get("expand-tag-query", "/metrics/expand", [("query", "gold.tagged.*")]),
        get("expand-exact-branch", "/metrics/expand", [("query", "test")]),
        get("expand-no-match", "/metrics/expand", [("query", "missing.*")]),
        get("expand-jsonp", "/metrics/expand", [("query", "test.*"), ("jsonp", "foo")]),
        get("expand-error-jsonp", "/metrics/expand", [("jsonp", "foo")]),
        get(
            "expand-leaves-truthy-non-one",
            "/metrics/expand",
            [("query", "test.*"), ("leavesOnly", "2")],
        ),
        get(
            "expand-duplicate-query-grouped",
            "/metrics/expand",
            [("query", "test.*"), ("query", "test.*"), ("groupByExpr", "1")],
        ),
        get("expand-trailing-dot", "/metrics/expand", [("query", "test.")]),
        get(
            "expand-ignores-unknown-params",
            "/metrics/expand",
            [("query", "test.*"), ("format", "json")],
        ),
    ]


def install_cairo_stubs() -> None:
    try:
        import cairocffi  # noqa: F401
    except Exception:  # noqa: BLE001 - stub when native cairo is unavailable
        sys.modules["cairocffi"] = types.ModuleType("cairocffi")
        sys.modules["cairo"] = types.ModuleType("cairo")


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument(
        "--oracle-dir",
        default=os.environ.get("GRAPHITE_API_ORACLE_DIR"),
        help="path to the pinned brutasse/graphite-api v1.1.3 checkout",
    )
    parser.add_argument(
        "--output",
        default="fixtures/oracle/metrics-find-expand.json",
        help="fixture output path",
    )
    args = parser.parse_args()
    if not args.oracle_dir:
        parser.error("--oracle-dir (or GRAPHITE_API_ORACLE_DIR) is required")

    install_cairo_stubs()
    sys.path.insert(0, os.path.abspath(args.oracle_dir))

    data_dir = tempfile.mkdtemp(prefix="graphite-api-find-parity-")
    whisper_dir = os.path.join(data_dir, "whisper")
    os.makedirs(whisper_dir)
    config_path = os.path.join(data_dir, "graphite-api.yaml")
    with open(config_path, "w", encoding="utf-8") as handle:
        handle.write(
            "finders:\n"
            "  - graphite_api.finders.whisper.WhisperFinder\n"
            "whisper:\n"
            "  directories:\n"
            f"    - {whisper_dir}\n"
        )
    os.environ["GRAPHITE_API_CONFIG"] = config_path

    import graphite_api.utils as oracle_utils

    # Flask 3 raises 415 from request.get_json() without a JSON content type;
    # graphite-api was written for Flask 0.x where it returned None.
    oracle_utils.request_json = lambda: None

    from graphite_api._vendor import whisper

    seed = seed_metrics()
    real_time_module = whisper.time
    try:
        whisper.time = types.SimpleNamespace(time=lambda: UPDATE_NOW)
        for metric in seed:
            points = metric["points"]
            min_ts = min(timestamp for timestamp, _ in points)
            max_ts = max(timestamp for timestamp, _ in points)
            retention = max_ts + 60 - min_ts
            path = os.path.join(whisper_dir, metric["name"].replace(".", os.sep) + ".wsp")
            os.makedirs(os.path.dirname(path), exist_ok=True)
            whisper.create(path, [(1, retention)])
            whisper.update_many(path, points)
    finally:
        whisper.time = real_time_module

    from graphite_api.app import app
    import graphite_api.finders.whisper as whisper_finder

    whisper_finder.time = types.SimpleNamespace(time=lambda: FINDER_NOW)
    whisper_finder.stat = lambda _path: types.SimpleNamespace(st_mtime=FINDER_NOW)

    client = app.test_client()
    fixture_cases = []
    for case_id, endpoint, params in cases():
        query = urllib.parse.urlencode(params, doseq=True)
        target = f"{endpoint}?{query}" if query else endpoint
        response = client.get(target)
        content_type = response.headers.get("Content-Type", "")
        raw = response.get_data(as_text=True)
        jsonp = None
        if content_type.startswith("application/json"):
            body = json.loads(raw)
        elif content_type.startswith("text/javascript"):
            prefix, remainder = raw.split("(", 1)
            assert remainder.endswith(")")
            jsonp = prefix
            body = json.loads(remainder[:-1])
        else:
            body = raw
        case = {
            "id": case_id,
            "endpoint": endpoint,
            "query": query,
            "status": response.status_code,
            "content_type": content_type,
        }
        if jsonp is not None:
            case["jsonp"] = jsonp
        case["body"] = body
        fixture_cases.append(case)

    fixture = {
        "oracle": {
            "component": "graphite-api",
            "version": ORACLE_VERSION,
            "commit": ORACLE_COMMIT,
            "source": "brutasse/graphite-api",
            "generator": "scripts/generate_find_expand_parity.py",
            "notes": (
                "Finder clock and mtimes are pinned to max_ts + 60 and each "
                "Whisper archive retention is set to max_ts + 60 - min_ts so "
                "leaf intervals equal ClickHouse data coverage [min_ts, max_ts + 60]."
            ),
        },
        "base": BASE,
        "seed": seed,
        "cases": fixture_cases,
    }
    output = Path(args.output)
    output.parent.mkdir(parents=True, exist_ok=True)
    output.write_text(json.dumps(fixture, indent=2, sort_keys=True) + "\n", encoding="utf-8")
    print(f"wrote {len(fixture_cases)} oracle parity cases to {output}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())

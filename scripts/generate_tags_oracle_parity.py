#!/usr/bin/env python3
"""Generate the request -> response parity fixture for `/tags/autoComplete/tags`
and `/tags/autoComplete/values` from the pinned graphite-web 1.1.10 oracle.

Usage:
  python3 -m venv /tmp/gw-oracle
  /tmp/gw-oracle/bin/pip install "Django==2.2.28" "whisper==1.1.10" "graphite-web==1.1.10"
  /tmp/gw-oracle/bin/python scripts/generate_tags_oracle_parity.py \
      --output fixtures/oracle/tags-autocomplete.json

The pinned oracle is graphite-web 1.1.10 (`6d5d845303eba9d1a2feeec58176420543374991`),
the same tag views/TagDB code shipped by the stack's graphite-web 1.2.1-pre2 image.
The script boots graphite-web's Django tag application with the local SQLite tag
database, registers every seed metric through `/tags/tagSeries` (so the tag
database mirrors the canonical ClickHouse metric catalog: implicit `name` plus
`;k=v` tags), then records each request's status, content type, and JSON body.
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

ORACLE_VERSION = "1.1.10"
ORACLE_COMMIT = "6d5d845303eba9d1a2feeec58176420543374991"
BASE = 1_700_000_040

SEED = [
    "golden.gauge.cpu",
    "golden.gauge.memory",
    "golden.counter.requests",
    "plain.metric",
    "gold.tagged.cpu;region=us;host=web1",
    "gold.tagged.cpu;region=us;host=web2",
    "gold.tagged.cpu;region=eu;host=web3",
    "gold.tagged.mem;region=us;host=web1;env=prod",
    "gold.tagged.mem;region=eu;host=web4;env=staging",
    "gold.tagged.disk;region=us;host=web2;device=sda",
]


def cases() -> list[dict[str, object]]:
    def case(case_id: str, path: str, params: list[tuple[str, str]], method: str = "GET"):
        return {"id": case_id, "method": method, "path": path, "params": params}

    tags = "/tags/autoComplete/tags"
    values = "/tags/autoComplete/values"
    return [
        # Grafana Graphite datasource tag fetch via graphite-web RemoteFinder.
        case(
            "tags-grafana-fetch",
            tags,
            [("tagPrefix", ""), ("limit", "5000"), ("local", "1")],
        ),
        case("tags-prefix-host", tags, [("tagPrefix", "ho")]),
        case("tags-prefix-no-match", tags, [("tagPrefix", "zzz")]),
        case("tags-limit-1", tags, [("limit", "1")]),
        case("tags-limit-2", tags, [("limit", "2")]),
        case("tags-limit-0", tags, [("limit", "0")]),
        case("tags-expr-single", tags, [("expr", "name=gold.tagged.cpu")]),
        case("tags-expr-array", tags, [("expr[]", "name=gold.tagged.cpu")]),
        case(
            "tags-expr-multiple",
            tags,
            [("expr", "name=gold.tagged.cpu"), ("expr", "region=us")],
        ),
        case(
            "tags-expr-array-multiple",
            tags,
            [("expr[]", "name=gold.tagged.cpu"), ("expr[]", "host=web1")],
        ),
        case(
            "tags-expr-inequality",
            tags,
            [("expr", "name=gold.tagged.cpu"), ("expr", "host!=web1")],
        ),
        case(
            "tags-expr-regex",
            tags,
            [("expr", r"name=~gold\.tagged\.(cpu|mem)")],
        ),
        case("tags-expr-host-regex", tags, [("expr", "host=~web[12]")]),
        case("tags-expr-no-match", tags, [("expr", "name=gold.missing")]),
        case(
            "tags-expr-prefix-filter",
            tags,
            [("expr", "name=gold.tagged.cpu"), ("tagPrefix", "hos")],
        ),
        case("tags-expr-exclude-searched", tags, [("expr", "host=web1")]),
        case(
            "tags-expr-precedence",
            tags,
            [("expr", "name=gold.tagged.cpu"), ("expr[]", "region=eu")],
        ),
        case(
            "tags-expr-limit-1",
            tags,
            [("expr", "name=gold.tagged.cpu"), ("limit", "1")],
        ),
        case(
            "tags-expr-limit-2",
            tags,
            [("expr", "name=gold.tagged.cpu"), ("limit", "2")],
        ),
        case("tags-expr-invalid", tags, [("expr", "broken")]),
        case("tags-expr-all-match-empty", tags, [("expr", "name=~.*")]),
        case("tags-expr-empty", tags, [("expr", "")]),
        case("tags-limit-invalid", tags, [("limit", "abc")]),
        case(
            "tags-post-grafana",
            tags,
            [("tagPrefix", ""), ("limit", "5000"), ("local", "1")],
            method="POST",
        ),
        case("values-region", values, [("tag", "region"), ("limit", "5000"), ("local", "1")]),
        case("values-host-prefix", values, [("tag", "host"), ("valuePrefix", "web")]),
        case("values-limit-1", values, [("tag", "region"), ("limit", "1")]),
        case("values-limit-0", values, [("tag", "region"), ("limit", "0")]),
        case("values-name-prefix", values, [("tag", "name"), ("valuePrefix", "gold.tagged.")]),
        case("values-unknown-tag", values, [("tag", "missing")]),
        case(
            "values-expr",
            values,
            [("expr", "name=gold.tagged.cpu"), ("tag", "host"), ("limit", "5000")],
        ),
        case(
            "values-expr-array",
            values,
            [("expr[]", "name=gold.tagged.cpu"), ("tag", "region")],
        ),
        case(
            "values-expr-prefix",
            values,
            [("expr", "name=gold.tagged.cpu"), ("tag", "host"), ("valuePrefix", "web1")],
        ),
        case(
            "values-expr-multiple",
            values,
            [("expr", "name=gold.tagged.cpu"), ("expr", "region=us"), ("tag", "host")],
        ),
        case(
            "values-expr-regex",
            values,
            [("expr", r"name=~gold\.tagged\.(cpu|mem)"), ("tag", "host")],
        ),
        case("values-expr-no-match", values, [("expr", "name=gold.missing"), ("tag", "host")]),
        case("values-name-expr", values, [("expr", "region=us"), ("tag", "name")]),
        case(
            "values-expr-limit-1",
            values,
            [("expr", "name=gold.tagged.cpu"), ("tag", "host"), ("limit", "1")],
        ),
        case(
            "values-expr-all-match-empty",
            values,
            [("expr", "name=~.*"), ("tag", "host")],
        ),
        case("values-expr-unknown-tag", values, [("expr", "name=gold.tagged.cpu"), ("tag", "missing")]),
        case("values-missing-tag", values, []),
        case("values-empty-tag", values, [("tag", "")]),
        case("values-invalid-tagspec", values, [("expr", "broken"), ("tag", "host")]),
        case("values-limit-invalid", values, [("tag", "host"), ("limit", "xyz")]),
        case(
            "values-post",
            values,
            [("expr", "name=gold.tagged.cpu"), ("tag", "host"), ("limit", "5000")],
            method="POST",
        ),
    ]


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument(
        "--output",
        default="fixtures/oracle/tags-autocomplete.json",
        help="fixture output path",
    )
    args = parser.parse_args()

    root = tempfile.mkdtemp(prefix="graphite-web-tags-parity-")
    storage_dir = os.path.join(root, "storage")
    whisper_dir = os.path.join(root, "whisper")
    conf_dir = os.path.join(root, "conf")
    for path in (
        os.path.join(storage_dir, "log", "webapp"),
        os.path.join(storage_dir, "lists"),
        whisper_dir,
        conf_dir,
    ):
        os.makedirs(path, exist_ok=True)
    with open(os.path.join(conf_dir, "storage-schemas.conf"), "w", encoding="utf-8") as handle:
        handle.write("[default]\npattern = .*\nretentions = 60s:1h\n")
    with open(os.path.join(conf_dir, "storage-aggregation.conf"), "w", encoding="utf-8") as handle:
        handle.write("[default]\npattern = .*\nxFilesFactor = 0.5\naggregationMethod = average\n")
    with open(os.path.join(root, "tags_oracle_settings.py"), "w", encoding="utf-8") as handle:
        handle.write(
            "STORAGE_DIR = %r\n"
            "WHISPER_DIR = %r\n"
            "CONF_DIR = %r\n"
            "TAGDB = 'graphite.tags.localdatabase.LocalDatabaseTagDB'\n"
            "TIME_ZONE = 'UTC'\n"
            "SECRET_KEY = 'tags-oracle-parity-only'\n"
            "ALLOWED_HOSTS = ['*']\n"
            "DEFAULT_CACHE_DURATION = 0\n"
            "FIND_CACHE_DURATION = 0\n"
            "USE_WORKER_POOL = False\n"
            "STORAGE_FINDERS = ('graphite.finders.standard.StandardFinder',)\n"
            % (storage_dir, whisper_dir, conf_dir)
        )
    os.environ["GRAPHITE_SETTINGS_MODULE"] = "tags_oracle_settings"
    os.environ["DJANGO_SETTINGS_MODULE"] = "graphite.settings"
    sys.path.insert(0, root)
    try:
        import cairocffi  # noqa: F401
    except Exception:  # noqa: BLE001 - stub when native cairo is unavailable
        sys.modules["cairocffi"] = types.ModuleType("cairocffi")
        sys.modules["cairo"] = types.ModuleType("cairo")

    try:
        import importlib.metadata

        installed_version = importlib.metadata.version("graphite-web")
    except Exception:  # noqa: BLE001
        installed_version = ORACLE_VERSION
    if installed_version != ORACLE_VERSION:
        raise SystemExit(
            f"expected pinned graphite-web {ORACLE_VERSION}, found {installed_version}"
        )

    import django

    django.setup()
    from django.core.management import call_command
    from django.test import Client

    call_command("migrate", "tags", verbosity=0, interactive=False)
    client = Client()
    for name in SEED:
        response = client.post("/tags/tagSeries", {"path": name})
        if response.status_code != 200:
            raise SystemExit(
                f"tagSeries failed for {name}: {response.status_code} {response.content!r}"
            )

    fixture_cases = []
    for item in cases():
        params = item["params"]
        encoded = urllib.parse.urlencode(params, doseq=True)
        method = item["method"]
        if method == "POST":
            response = client.post(
                item["path"],
                data=encoded,
                content_type="application/x-www-form-urlencoded",
            )
            query = encoded
        else:
            target = f"{item['path']}?{encoded}" if encoded else item["path"]
            response = client.get(target)
            query = encoded
        content_type = response.get("Content-Type", "")
        raw = response.content.decode("utf-8")
        if not content_type.startswith("application/json"):
            raise SystemExit(
                f"{item['id']}: expected application/json, got {content_type!r} body {raw[:200]!r}"
            )
        fixture_cases.append(
            {
                "id": item["id"],
                "method": method,
                "path": item["path"],
                "query": query,
                "status": response.status_code,
                "content_type": "application/json",
                "body": json.loads(raw),
            }
        )

    seed = [
        {"name": name, "min_ts": BASE, "max_ts": BASE + 120}
        for name in SEED
    ]
    output = {
        "oracle": f"graphite-web {ORACLE_VERSION}",
        "oracle_commit": ORACLE_COMMIT,
        "seed": seed,
        "cases": fixture_cases,
    }
    output_path = Path(args.output)
    output_path.parent.mkdir(parents=True, exist_ok=True)
    output_path.write_text(json.dumps(output, indent=2, sort_keys=True) + "\n", encoding="utf-8")
    print(f"wrote {len(fixture_cases)} cases to {output_path}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())

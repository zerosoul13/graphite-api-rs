#!/usr/bin/env python3
"""Run the graphite-rs-stack golden-suite render checks against this API.

Uses the sibling `graphite-rs-stack` repository's `scripts/verify.py`
comparator (`check_metric_find` and `compare_render_series`) and the seeded
`fixtures/golden` data placed by `scripts/verify_live.py`.

Graphite-web grid note: the stack fixture stores 20 samples at
`base .. base+19*60`. Under contract `DROP-API-02` (`(from, until]`, lower
bound exclusive), the equivalent render query is `from=base-60` through
`until=base+19*60`. The interim stack `verify.py` hard-codes inclusive-`from`
queries; this script applies the Graphite-web window while reusing the stack
suite's comparator and fixtures.

Environment:
  GRAPHITE_API_URL  default http://127.0.0.1:8080
  STACK_DIR         default ../graphite-rs-stack
"""

from __future__ import annotations

import os
import sys
import time
import urllib.parse
from pathlib import Path

API_URL = os.environ.get("GRAPHITE_API_URL", "http://127.0.0.1:8080").rstrip("/")
STACK_DIR = Path(os.environ.get("STACK_DIR", Path(__file__).resolve().parents[2] / "graphite-rs-stack"))


def main() -> int:
    sys.path.insert(0, str(STACK_DIR / "scripts"))
    import verify  # type: ignore
    from stacklib import decode_json, http_request, load_fixture  # type: ignore

    signals = load_fixture("signals.json")
    functions = load_fixture("functions.json")["functions"]
    golden_names = {metric["name"] for metric in signals["metrics"]}
    base = (int(time.time()) // 600) * 600 - 7200

    verify.check_metric_find(API_URL, golden_names, "graphite-rs-stack suite")
    print("PASS: stack suite check_metric_find")

    expected_window = {"from": base, "until": base + 19 * 60, "step": 60}
    failures = []
    for fixture in functions:
        query = urllib.parse.urlencode(
            {
                "target": fixture["target"],
                "from": base - 60,
                "until": base + 19 * 60,
                "format": "json",
            }
        )
        try:
            payload = decode_json(
                http_request(f"{API_URL}/render?{query}", timeout=20.0),
                fixture["name"],
            )
            verify.compare_render_series(payload, fixture, expected_window, "graphite-rs-stack suite")
        except Exception as error:  # noqa: BLE001
            failures.append(f"{fixture['name']}: {error}")
    if failures:
        print(f"FAIL: {len(fixtures := functions) - len(failures)}/{len(fixtures)} targets passed")
        for failure in failures:
            print(f"  - {failure}")
        return 1
    print(f"PASS: stack suite compare_render_series ({len(functions)}/{len(functions)} golden targets)")
    print("Stack golden-suite validation passed.")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())

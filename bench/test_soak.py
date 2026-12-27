#!/usr/bin/env python3
"""Unit tests for soak retention-probe predicates."""

from __future__ import annotations

import pathlib
import sys
import unittest

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
import soak  # noqa: E402


class AllNullTests(unittest.TestCase):
    def test_accepts_empty_payload(self) -> None:
        self.assertTrue(soak._all_null([]))

    def test_accepts_all_null_series(self) -> None:
        payload = [
            {
                "target": "bench.soak.future",
                "datapoints": [[None, 1797855300], [None, 1797855360]],
                "tags": {"name": "bench.soak.future"},
            }
        ]
        self.assertTrue(soak._all_null(payload))

    def test_rejects_missing_payload(self) -> None:
        self.assertFalse(soak._all_null(None))

    def test_rejects_series_with_empty_datapoints(self) -> None:
        self.assertFalse(soak._all_null([{"target": "bench.soak.future", "datapoints": []}]))

    def test_rejects_series_with_non_null_value(self) -> None:
        payload = [
            {
                "target": "bench.soak.future",
                "datapoints": [[None, 1797855300], [777.0, 1797855360]],
            }
        ]
        self.assertFalse(soak._all_null(payload))


class FuturePointClippedTests(unittest.TestCase):
    def test_accepts_empty_payload(self) -> None:
        self.assertTrue(soak.future_point_clipped_ok(200, []))

    def test_accepts_all_null_series(self) -> None:
        payload = [
            {
                "target": "bench.soak.future",
                "datapoints": [[None, 1797855300], [None, 1797855360]],
                "tags": {"name": "bench.soak.future"},
            }
        ]
        self.assertTrue(soak.future_point_clipped_ok(200, payload))

    def test_rejects_series_containing_future_value(self) -> None:
        payload = [
            {
                "target": "bench.soak.future",
                "datapoints": [[None, 1797855300], [777.0, 1797855360]],
                "tags": {"name": "bench.soak.future"},
            }
        ]
        self.assertFalse(soak.future_point_clipped_ok(200, payload))

    def test_rejects_series_containing_only_future_value(self) -> None:
        payload = [
            {
                "target": "bench.soak.future",
                "datapoints": [[777.0, 1797855360]],
                "tags": {"name": "bench.soak.future"},
            }
        ]
        self.assertFalse(soak.future_point_clipped_ok(200, payload))

    def test_rejects_non_200_status(self) -> None:
        self.assertFalse(soak.future_point_clipped_ok(500, []))
        self.assertFalse(soak.future_point_clipped_ok(200, None))


if __name__ == "__main__":
    unittest.main()

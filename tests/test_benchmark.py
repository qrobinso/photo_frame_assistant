"""Benchmark guardrails, using only the standard library."""
import unittest

from scripts.benchmark import summarize, validate_pair


class BenchmarkTests(unittest.TestCase):
    def test_median_and_nearest_rank_tail_are_in_milliseconds(self):
        summary = summarize([n * 1_000_000 for n in range(20, 0, -1)])
        self.assertEqual(summary["p50_ms"], 10.5)
        self.assertEqual(summary["p95_ms"], 19)
        self.assertEqual(summary["p99_ms"], 20)

    def test_native_charts_must_match_exactly(self):
        body = bytes(153600)
        with self.assertRaises(ValueError):
            validate_pair("rgb565", body, body[:-1] + b"1", exact=True)

    def test_jpeg_inputs_may_differ_but_still_require_valid_inks_and_lengths(self):
        black = bytes(960000)
        white = b"\x11" * 960000
        self.assertFalse(validate_pair("compressed", black, white, exact=False))
        for bad in (white[:-1], white[:-1] + b"\x14", white[:-1] + b"\xf1"):
            with self.assertRaises(ValueError):
                validate_pair("compressed", black, bad, exact=False)
        with self.assertRaises(ValueError):
            validate_pair("epaper", white, black, exact=False)

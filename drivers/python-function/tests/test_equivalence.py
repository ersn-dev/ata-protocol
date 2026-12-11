"""P0 equivalence: the driver's observations of the originals equal rust-anything's recordings.

Corpus A: tests/fixtures/textkit (generated from the frozen 1,053 rows by import_rust_anything.py).
Corpus B: tests/fixtures/effects/cases.jsonl, imported into a temporary corpus at test time.
"""

import math
import os
import sys
import tempfile
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
import import_rust_anything as ira  # noqa: E402
import run_equivalence  # noqa: E402

FIXTURES = os.path.join(HERE, "fixtures")
CORPUS_A = os.path.join(FIXTURES, "textkit")
EFFECTS = os.path.join(FIXTURES, "effects")
# The frozen archive is not part of the repository; checks needing it skip when it is absent.
REPO = os.path.dirname(os.path.dirname(os.path.dirname(HERE)))
NOTES = os.path.join(REPO, "notes")
CASES_1053 = os.path.join(NOTES, "r0", "b-ref", "cases-1053.jsonl")
# Pins that tie the committed corpora to the frozen recordings, checked in a clean checkout too.
A_SOURCE = "sha256:92fbc0d17d54714f60ab06db739b651a8a418872d253b48263f02469c93da4e1"
A_FILES = {
    "scenarios.jsonl": "sha256:92c9fbe44637725dd5a9bbe7014112e1f3a969c4827d341f8fdb7dc17a3fa7d5",
    "expected.jsonl": "sha256:f55092e73b8633e299f9fc020db5af9c5d326558e85846c9a3ad1020c3ce8cf9",
}
B_SOURCE = "sha256:32e9f9380e91a16a0b91d5bb1624e890673fb1fb492df08930d675e82dc4c59f"


def file_digest(path):
    with open(path, "rb") as f:
        return ira.sha256_tag(f.read())


class Equivalence(unittest.TestCase):
    def assert_equivalent(self, corpus_dir, rows, source):
        report = run_equivalence.run(corpus_dir)
        self.assertFalse(run_equivalence.differs(report), run_equivalence.format_report(report))
        self.assertEqual(report["execute_calls"], 1)
        self.assertEqual(report["source"]["file"], source)
        self.assertEqual(report["rows"], rows)
        self.assertEqual(report["matched"], rows)

    def test_corpus_a_textkit(self):
        for name, digest in A_FILES.items():
            self.assertEqual(file_digest(os.path.join(CORPUS_A, name)), digest, name)
        self.assert_equivalent(CORPUS_A, 1053, A_SOURCE)

    def test_corpus_b_effects(self):
        cases = os.path.join(EFFECTS, "cases.jsonl")
        self.assertEqual(file_digest(cases), B_SOURCE)
        with tempfile.TemporaryDirectory() as tmp:
            ira.write_corpus(
                cases,
                tmp,
                module="effects",
                import_root=os.path.relpath(os.path.join(EFFECTS, "src"), tmp),
                source="tests/fixtures/effects/cases.jsonl",
            )
            self.assert_equivalent(tmp, 1286, B_SOURCE)


class Import(unittest.TestCase):
    @unittest.skipUnless(os.path.exists(CASES_1053), "frozen archive not present")
    def test_corpus_a_fixture_is_current(self):
        with tempfile.TemporaryDirectory() as tmp:
            ira.write_corpus(CASES_1053, tmp, "textkit.words", "src", os.path.relpath(CASES_1053, REPO))
            for name in ("scenarios.jsonl", "expected.jsonl", "corpus.json"):
                with open(os.path.join(tmp, name), "rb") as a, open(os.path.join(CORPUS_A, name), "rb") as b:
                    self.assertEqual(a.read(), b.read(), name)

    @unittest.skipUnless(os.path.exists(CASES_1053), "frozen archive not present")
    def test_frozen_example_ids(self):
        problems = ira.check_examples(
            os.path.join(NOTES, "formats", "examples"),
            CASES_1053,
            os.path.join(NOTES, "r0", "heldout", "draw-functions.jsonl"),
        )
        self.assertEqual(problems, [])

    def test_rfc8785_numbers(self):
        # RFC 8785 appendix B sample values.
        cases = {
            0.0: "0",
            -0.0: "0",
            5e-324: "5e-324",
            1.7976931348623157e308: "1.7976931348623157e+308",
            9007199254740992.0: "9007199254740992",
            295147905179352830000.0: "295147905179352830000",
            1e21: "1e+21",
            1e-7: "1e-7",
            0.000001: "0.000001",
            333333333.3333332: "333333333.3333332",
            -1.5e300: "-1.5e+300",
        }
        for value, text in cases.items():
            self.assertEqual(ira.es_number(value), text, repr(value))
        with self.assertRaises(ValueError):
            ira.es_number(math.nan)

    def test_rfc8785_member_order(self):
        value = {"\u20ac": 0, "\r": 0, "1": 0, "\U0001f600": 0, "\ufb33": 0, "\u0080": 0, "\u00f6": 0}
        self.assertEqual(
            ira.canonical(value),
            '{"\\r":0,"1":0,"\u0080":0,"\u00f6":0,"\u20ac":0,"\U0001f600":0,"\ufb33":0}',
        )

    def test_rule_3_reconstructs_unchanged_effects(self):
        _, obs = ira.import_row({"fn": "f", "args": [[1], {"$undefined": True}], "ok": None, "post": True})
        self.assertEqual(obs["args_after"], [[1], {"$x-rust-anything-undefined": True}])
        self.assertEqual(obs["stdout"], {"$bytes": ""})
        self.assertEqual(obs["x-kwargs-after"], {"$map": []})

    def test_error_kind_ignores_message(self):
        _, a = ira.import_row({"fn": "f", "args": [], "error": "ValueError: one: two", "post": True})
        _, b = ira.import_row({"fn": "f", "args": [], "error": "two", "error_type": "ValueError", "post": True})
        self.assertEqual(a["result"]["error"]["message"], "one: two")
        self.assertEqual(a["result"]["error"]["kind"], "error")
        self.assertEqual(a["result"]["error"]["kind"], b["result"]["error"]["kind"])
        self.assertEqual(a["result"]["error"]["native"], b["result"]["error"]["native"])


if __name__ == "__main__":
    unittest.main()

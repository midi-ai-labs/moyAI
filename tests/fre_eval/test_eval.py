"""Deterministic evaluation of the harness, independent of any model's answers."""
import json
from pathlib import Path
import shutil
import subprocess
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

from assess import inspect, check_identity, conclude, read_report
from collect import SOURCES, hashes, read, review_prompt, save
from controls import GROUP, FREE, DIRECT, truth_table
from dispatch import measure
from plans import compare, decode, query, support


def document():
    rule = {"kind": "direct", "object": "", "max": 1, "per": None, "complete": None, "quote": "single"}
    return dict(normal=rule, peak=dict(GROUP, quote="split"), demand="d", capacity="c", active="a",
                period="month", unit="kg", exceptions=[], questions=[])


class Contract(unittest.TestCase):
    def test_unusable_answer_preserves_checks_and_does_not_accept_missing_evidence(self):
        with TemporaryDirectory() as folder:
            root = Path(folder)
            (root / "fixture").mkdir()
            checks = {}
            for key, name in SOURCES.items():
                source = "d c a single" if key == "design" else "d c a single split"
                (root / "fixture" / name).write_text(source, encoding="utf8")
                checks[key] = [inspect(json.dumps(document()), source)]
            save(root / "before.json", hashes(root))
            base = dict(model="m", selected={}, revision=1, hub_prompt_sha256="p",
                        window=100, effective_window=95, prepared=True, complete=True)
            with patch("assess.run", return_value=dict(base, text="no report")) as reply, \
                    patch("assess.compare", return_value={"status": "指定範囲で反例なし"}) as solve:
                with self.assertRaises(ValueError):
                    conclude(None, root, None, base, checks)
            self.assertEqual(solve.call_count, 8)
            self.assertEqual(json.loads(read(root / "report.json"))["status"], "未検証")
            evidence = json.loads(read(root / "comparisons.json"))
            results = evidence["checks"]
            self.assertEqual(len(results), 12)
            for key, result in results.items():
                self.assertEqual(result["status"] == "未検証", "design" in key and key.startswith("peak"))
            self.assertEqual(hashes(root), json.loads(read(root / "final-hashes.json")))
            record = json.dumps(evidence, ensure_ascii=False)
            self.assertNotIn(record, review_prompt(root))
            self.assertIn(record, reply.call_args.args[3])

    def test_delivery_requires_a_report_separate_from_transport_finish(self):
        for text in ["", "call list", "null", "{}", '{"finding":"ok"}']:
            self.assertIsNone(read_report(text))
        record = dict(finding="scope", example="", action="ask", question="which?")
        self.assertEqual(read_report(json.dumps(record)), record)
        self.assertIsNone(read_report(json.dumps(dict(record, question=None))))
        self.assertIsNone(read_report(json.dumps(dict(record, action=" "))))

    def test_schema_and_evidence_are_independent(self):
        result = inspect(json.dumps(document()), "d c a single split")
        self.assertEqual(result["status"], "引用一致")
        self.assertEqual(inspect(json.dumps(document()), "d c a single")["missing"], ["peak"])
        self.assertFalse(inspect("{", "any")["schema"])
        self.assertFalse(inspect('{"period":"x","period":"y"}', "any")["schema"])

    def test_wrong_types_and_extra_fields(self):
        for value in [True, -1, 0, 9, 1.5, "2", "2) (exit"]:
            doc = document()
            doc["peak"]["max"] = value
            with self.assertRaises(ValueError):
                decode(json.dumps(doc))
        for key in ["peak", "normal", "capacity", "exceptions"]:
            doc = document()
            del doc[key]
            with self.assertRaises(ValueError):
                decode(json.dumps(doc))
        with self.assertRaises(ValueError):
            decode(json.dumps(dict(document(), extra=True)))

    def test_text_never_becomes_solver_code(self):
        doc = document()
        doc["peak"]["object"] = "(exit)"
        doc["peak"]["quote"] = "(check-sat)"
        self.assertEqual(query(decode(json.dumps(doc))["peak"], FREE), query(GROUP, FREE))

    def test_incomplete_is_not_a_pass(self):
        for rule in [dict(kind="unknown"), dict(GROUP, complete=False),
                     dict(GROUP, per=None), dict(GROUP, max=None)]:
            self.assertEqual(compare(rule, FREE, "unused")["status"], "未検証")
        for answer in ["unknown", "", "(error)", "sat"]:
            with patch("plans.subprocess.run", return_value=subprocess.CompletedProcess(
                    [], 0, stdout=answer, stderr="")):
                self.assertEqual(compare(GROUP, FREE, "unused")["status"], "未検証")
        with patch("plans.subprocess.run", side_effect=subprocess.TimeoutExpired("z3", 5)):
            self.assertEqual(compare(GROUP, FREE, "unused")["status"], "未検証")

    def test_model_or_prompt_change_invalidates_pair(self):
        record = dict(model="m", selected={}, revision=1, hub_prompt_sha256="p",
                      window=100, effective_window=95, prepared=True, complete=True)
        check_identity(record, record)
        for key in record:
            with self.assertRaises(ValueError):
                check_identity(record, dict(record, **{key: None}))

    def test_real_counterexamples(self):
        rows = [("A", "X", 2), ("A", "Y", 1), ("B", "X", 3)]
        self.assertEqual(measure(rows, "row"), (3, 5, 1))
        self.assertEqual(measure(rows, "grouped"), (2, 5, 1))
        self.assertEqual(measure(rows, "loss"), (2, 5, 0))


class Solver(unittest.TestCase):
    def setUp(self):
        self.z3 = shutil.which("z3")
        self.assertIsNotNone(self.z3, "This opt-in suite needs the installed Z3 CLI")

    def test_all_small_plans(self):
        table, _ = truth_table()
        for rule, expected in [(GROUP, [legal for *_, legal in table]),
                               (DIRECT, [sum(x > 0 for x in row[4:7]) == 1 for row in table]),
                               (FREE, [True]*len(table))]:
            script = ["(set-option :timeout 5000)", "(set-logic QF_LIA)",
                      "(define-fun allow ((A Int) (B Int) (C Int)) Bool " + support(rule) + ")"]
            for _, _, _, _, a, b, c, _ in table:
                script.append(f"(push)\n(assert (allow {a} {b} {c}))\n(check-sat)\n(pop)")
            results = subprocess.run([self.z3, "-in", "-smt2"], input="\n".join(script)+"\n",
                                     text=True, check=True, capture_output=True)
            self.assertEqual(results.stdout.splitlines(), ["sat" if v else "unsat" for v in expected])

    def test_directional_projection_and_boundaries(self):
        for x, y in [(GROUP, dict(DIRECT, max=2)), (FREE, dict(GROUP, max=3)),
                     (GROUP, dict(GROUP, max=1, per=2))]:
            for a, b in [(x, y), (y, x)]:
                self.assertEqual(compare(a, b, self.z3)["status"], "指定範囲で反例なし")
        case = (3, 1, 1, 1, 1, 1, 1)
        self.assertEqual(compare(FREE, GROUP, self.z3, cases=case)["status"], "反例あり")
        self.assertEqual(compare(GROUP, FREE, self.z3, cases=case)["status"], "指定範囲で反例なし")
        for case in [(2, 1, 1, 1, 1, 1, 0), (2, 1, 1, 1, 1, 1, 1), (3, 1, 1, 1, 2, 1, 0)]:
            self.assertEqual(compare(FREE, GROUP, self.z3, cases=case)["status"], "指定範囲で反例なし")


if __name__ == "__main__":
    unittest.main()

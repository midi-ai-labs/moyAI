"""Offline scoring. Run only after the blind responses have been frozen."""
from itertools import permutations
import json
from pathlib import Path
import sys

from assess import check_identity, read_report
from collect import SOURCES, hashes, read, save
from controls import truth_table
from plans import MODES


def score(root):
    def load(relative):
        return json.loads(read(root / relative))

    if hashes(root) != load("before.json") or hashes(root) != load("final-hashes.json"):
        raise ValueError("fixture changed")
    checks = load("comparisons.json")
    documents = {k: load(k + "-validation.json") for k in SOURCES}
    jobs = ["baseline", *SOURCES, *(k+"-retry" for k in SOURCES if len(documents[k]) > 1), "synthesis"]
    baseline = load("baseline/response.json")
    metrics = {}
    structured_reports = {}
    for name in jobs:
        record = load(name + "/response.json")
        check_identity(baseline, record)
        if not record.get("usage"):
            raise ValueError("missing usage for " + name)
        metrics[name] = dict(**record["usage"], elapsed_ms=record["elapsed_ms"])
        if name in ("baseline", "synthesis"):
            structured_reports[name] = read_report(record["text"]) is not None

    augmented = {k: sum(m[k] for job, m in metrics.items() if job != "baseline")
                 for k in metrics["baseline"] if all(m[k] is not None for m in metrics.values())}
    augmented["elapsed_ms"] += checks["solver_ms"]
    delta = {k: value - metrics["baseline"][k] for k, value in augmented.items()}

    table, _ = truth_table()
    def allowed(row, mode, source):
        if mode == "normal":
            return sum(q > 0 for q in row[4:7]) == 1
        return source != "requirement" or row[-1]

    outcomes = {}
    for mode in MODES:
        for left, right in permutations(SOURCES, 2):
            key = f"{mode}-{left}-minus-{right}"
            expected = {row[:-1] for row in table if allowed(row, mode, left) and not allowed(row, mode, right)}
            answer = checks["checks"][key]
            if answer["status"] == "反例あり":
                plan = (answer["demand"], *answer["caps"], *answer["ship"])
                verdict = "true_positive" if plan in expected else "false_positive"
            elif answer["status"] == "指定範囲で反例なし":
                verdict = "false_negative" if expected else "true_negative"
            else:
                verdict = "unchecked"
            outcomes[key] = dict(expected_witnesses=len(expected), verdict=verdict)
    return dict(jobs=metrics, structured_reports=structured_reports,
                solver_ms=checks["solver_ms"], augmented=augmented, delta=delta,
                retries=len(jobs)-len(SOURCES)-2, outcomes=outcomes)


if __name__ == "__main__":
    root = Path(sys.argv[1])
    summary = score(root)
    save(root / "scores.json", summary)
    print(json.dumps(summary, indent=2))

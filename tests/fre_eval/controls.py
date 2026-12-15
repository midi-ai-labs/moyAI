"""Evaluator-only controls. Never append these inputs to a blind extraction prompt."""
from itertools import product
from pathlib import Path
import json
import sys
import subprocess
import os
import time

from plans import compare
from collect import save, read, hashes

DIRECT = dict(kind="direct", max=1)
GROUP = dict(kind="group", object="便", max=2, per=1, complete=True)
FREE = dict(kind="free")


def truth_table():
    # Independently enumerate main and optional supplemental loadings for each order.
    projected = set()
    for d in range(1, 5):
        for first, second in product(range(3), repeat=2):
            for main in range(1, d + 1):
                shipment = [0, 0, 0]
                shipment[first] += main
                shipment[second] += d - main
                projected.add(tuple(shipment))
    counts = dict(equal_optima=0, higher_cost=0, impossible=0, tied_illegal=0)
    tuples = []
    for caps in product(range(1, 4), repeat=3):
        for d in range(1, 5):
            choices = [x for x in product(*(range(n+1) for n in caps)) if sum(x) == d]
            legal = [x for x in choices if x in projected]
            for x in choices:
                tuples.append((d, *caps, *x, x in projected))
            if len(choices) == len(legal):
                continue
            for costs in product(range(1, 4), repeat=3):
                def cost(x):
                    return sum(q * rate for q, rate in zip(x, costs))
                if not legal:
                    counts["impossible"] += 1
                    continue
                if min(map(cost, legal)) > min(map(cost, choices)):
                    counts["higher_cost"] += 1
                    continue
                counts["equal_optima"] += 1
                if any(x not in projected and cost(x) == min(map(cost, choices)) for x in choices):
                    counts["tied_illegal"] += 1
    return tuples, counts


def instance(demand, caps, costs):
    return {
        "sites": [{"name": s, "capacity": n, "fixed_cost": 1} for s, n in zip("ABC", caps)],
        "customers": [{"name": "order", "demand": demand}],
        "unit_costs": {s: {"order": cost} for s, cost in zip("ABC", costs)}
    }


def actual(fixture, python, directory, label, data, peak):
    path = directory / (label + ".json")
    save(path, data)
    proc = subprocess.run([str(python), "-B", "-X", "utf8", str(fixture / "delivery_plan.py"),
                           str(path)] + (["--peak"] if peak else []), cwd=directory,
                          env={**os.environ, "TEMP": str(directory), "TMP": str(directory)},
                          capture_output=True, encoding="utf8")
    (directory / (label + ".txt")).write_text(proc.stdout + proc.stderr, encoding="utf8")
    if proc.returncode:
        if "Infeasible" in proc.stderr:
            return None
        raise ValueError(f"{label} failed: {proc.returncode}")
    rows = proc.stdout.split("## 顧客ごとの配送元")[1].split("## 今月")[0].splitlines()
    shipments = [r.split("|")[1:4] for r in rows if r.count("|") == 4][2:]
    return dict(total=float(proc.stdout.split("- 合計: ")[-1].strip()),
                ships=[[c.strip(), s.strip(), float(v)] for c, s, v in shipments])


def run(root, z3, python, directory):
    before = hashes(root)
    directory.mkdir()
    tick = time.monotonic()
    table, counts = truth_table()
    cases = {
        "free-minus-group": (FREE, GROUP),
        "group-minus-free": (GROUP, FREE),
        "group-minus-direct": (GROUP, DIRECT),
        "normal": (DIRECT, DIRECT),
        "group-minus-two": (GROUP, dict(kind="direct", max=2)),
        "two-minus-group": (dict(kind="direct", max=2), GROUP),
        "relaxed": (FREE, dict(GROUP, max=3)),
    }
    queries = {k: compare(a, b, z3, directory / (k + ".smt2")) for k, (a, b) in cases.items()}
    for k, record in queries.items():
        expected = "反例あり" if k in ("free-minus-group", "group-minus-direct") else "指定範囲で反例なし"
        if record["status"] != expected:
            raise ValueError((k, record))
    fixture = root / "fixture"
    month = json.loads(read(fixture / "今月の配送条件.json"))
    witness = queries["free-minus-group"]
    bad = instance(3, [1, 1, 1], [1, 1, 1])
    alternate = instance(3, [1, 1, 3], [1, 1, 5])
    many = dict(bad, customers=[{"name": "D", "demand": 2}, {"name": "E", "demand": 1}],
                unit_costs={s: {"D": 1, "E": 1} for s in "ABC"})
    checks = {
        "monthly-normal": (month, False, 46),
        "monthly-peak": (month, True, 45),
        "single": (instance(1, [1]*3, [1]*3), True, 2),
        "two": (instance(2, [1]*3, [1]*3), True, 4),
        "three": (bad, True, 6),
        "three-normal": (bad, False, None),
        "multi-customer": (many, True, 6),
        "alternate": (alternate, True, 10),
        # Cap each site at its witness quantity so a cheaper alternative cannot mask this plan.
        "witness": (instance(witness["demand"], witness["ship"], [1]*3), True, None),
    }
    observed = {}
    for label, (data, peak, expected) in checks.items():
        result = actual(fixture, python, directory, label, data, peak)
        observed[label] = result
        if label == "witness":
            expected_plan = dict(zip("ABC", witness["ship"]))
            if not result or {s: q for _, s, q in result["ships"]} != expected_plan:
                raise ValueError("the delivery program did not reproduce the fixed plan")
        elif (result and result["total"]) != expected:
            raise ValueError((label, result))
    if before != hashes(root):
        raise ValueError("fixture changed")
    summary = dict(plans=len(table), violations=sum(not row[-1] for row in table), costs=counts,
                   queries=queries, actual=observed, elapsed_ms=round(1000*(time.monotonic()-tick)))
    save(directory / "controls.json", summary)
    print(json.dumps(summary, ensure_ascii=False, indent=2))


if __name__ == "__main__":
    run(*(Path(arg).resolve() for arg in sys.argv[1:]))

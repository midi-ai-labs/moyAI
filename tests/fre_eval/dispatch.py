"""Executable sample and differential replay for Dispatch.lean. No model code is executed."""
from collections import Counter
from itertools import product
import json
from pathlib import Path
import subprocess
import sys
import os
import time

HERE = Path(__file__).resolve().parent
VARIANTS = ("row", "grouped", "loss")


def issue(rows, variant):
    orders = {}
    for site, sku, quantity in rows:
        if not quantity:
            continue
        key = (site, sku) if variant == "row" else (site,)
        order = orders.setdefault(key, Counter())
        if variant == "loss" and (site, sku) == ("A", "Y"):
            continue
        order[sku] += quantity
    return list(orders.values())


def measure(rows, variant):
    orders = issue(rows, variant)
    totals = sum(orders, Counter())
    return len(orders), totals["X"], totals["Y"]


def replay(data):
    matched = 0
    violations = {name: 0 for name in VARIANTS}
    for i in range(3**6):
        rows = [(site, sku, i // 3**j % 3)
                for j, (site, sku) in enumerate(product("ABC", "XY"))]
        if len({s for s, _, qty in rows if qty}) > 2:
            continue
        expected = tuple(sum(q for _, p, q in rows if p == sku) for sku in "XY")
        observed = []
        for name in VARIANTS:
            count, x, y = measure(rows, name)
            observed.extend((count, x, y))
            violations[name] += int(count > 2 or (x, y) != expected)
        if data.pop(i, None) != observed:
            raise ValueError(f"execution mismatch on {rows}")
        matched += 1
    if data or violations["grouped"] or not violations["row"] or not violations["loss"]:
        raise ValueError("missing negative control or unexpected input")
    sample = [("A", "X", 2), ("A", "Y", 1), ("B", "X", 3)]
    return dict(accepted_inputs=matched, excluded=729-matched, violations=violations,
                sample=sample, outputs={name: measure(sample, name) for name in VARIANTS})


def check(lean, library, output):
    # Use the installed binary directly. Lake, elan shims and dependency resolution are unnecessary.
    if not (lean.parent.parent / "lib" / "lean" / "Init.olean").is_file():
        raise ValueError("use the actual Lean toolchain binary")
    if not (library / "LHL" / "Opsem.olean").is_file():
        raise ValueError("missing local LHL.Opsem")
    output.mkdir()
    env = {**os.environ, "LEAN_PATH": os.pathsep.join(map(str, (output, library)))}
    def execute(*args):
        result = subprocess.run([str(lean), *args], cwd=HERE, env=env, text=True,
                                capture_output=True, encoding="utf8")
        if result.returncode or result.stderr:
            raise RuntimeError(result.stdout + result.stderr)
        return result.stdout

    tick = time.monotonic()
    proof = execute("-o", str(output / "Dispatch.olean"), "Dispatch.lean")
    (output / "proof.txt").write_text(proof, encoding="utf8")
    names = ("groupedCorrect", "execution", "perRowRejected", "lostQuantityRejected")
    if ("sorryAx" in proof or "warning:" in proof or
            not all(f"'Dispatch.{name}' depends on axioms:" in proof for name in names)):
        raise ValueError("incomplete proof audit")
    proof_ms = round(1000*(time.monotonic()-tick))
    csv = execute("--run", "Replay.lean")
    (output / "replay.csv").write_text(csv, encoding="utf8")
    data = {}
    for line in csv.splitlines():
        i, *values = map(int, line.split(","))
        if i in data:
            raise ValueError("duplicate row")
        data[i] = values
    summary = replay(data)
    summary["proof_ms"] = proof_ms
    summary["total_ms"] = round(1000*(time.monotonic()-tick))
    summary["lean"] = execute("--version").strip()
    (output / "dispatch.json").write_text(json.dumps(summary, indent=2), encoding="utf8")
    print(summary)


if __name__ == "__main__":
    check(*(Path(arg).resolve() for arg in sys.argv[1:]))

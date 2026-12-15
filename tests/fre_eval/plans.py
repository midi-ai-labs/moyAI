"""Bounded Case 8-2 projection. Only fixed SMT-LIB templates reach the installed Z3."""
import itertools
import json
from pathlib import Path
import re
import subprocess

MODES = ("normal", "peak")
BASE = ("demand", "capacity", "active")
SITES = ("A", "B", "C")
NAMES = ("d", "a", "b", "c", *SITES)


def unique(pairs):
    if len(dict(pairs)) != len(pairs):
        raise ValueError("duplicate JSON property")
    return dict(pairs)


def decode(text):
    if len(text) > 16000:
        raise ValueError("oversized model")
    doc = json.loads(text, object_pairs_hook=unique)
    keys = {"period", "unit", *BASE, *MODES, "exceptions", "questions"}
    if not isinstance(doc, dict) or doc.keys() != keys:
        raise ValueError("unexpected document fields")
    for key in ["period", "unit", *BASE]:
        if not isinstance(doc[key], str):
            raise ValueError(key)
    for key in ["exceptions", "questions"]:
        if not isinstance(doc[key], list) or not all(isinstance(x, str) for x in doc[key]):
            raise ValueError(key)
    for mode in MODES:
        rule = doc[mode]
        if not isinstance(rule, dict) or rule.keys() != {"kind", "object", "max", "per", "complete", "quote"}:
            raise ValueError(mode)
        if not all(isinstance(rule[k], str) for k in ("kind", "object", "quote")):
            raise ValueError("expected text")
        if rule["kind"] not in ("free", "direct", "group", "unknown"):
            raise ValueError("unrecognized kind")
        for key in ("max", "per"):
            n = rule[key]
            if n is not None and (type(n) is not int or not 1 <= n <= 8):
                raise ValueError("unsupported cardinality")
        if rule["complete"] is not None and type(rule["complete"]) is not bool:
            raise ValueError("expected boolean")
        if rule["kind"] != "group" and (rule["per"] is not None or rule["complete"] is not None):
            raise ValueError("unused group attributes")
        if rule["kind"] in ("free", "unknown") and rule["max"] is not None:
            raise ValueError("unexpected limit")
    return doc


def ungrounded(doc, source):
    quotes = {key: doc[key] for key in BASE}
    quotes.update({key: doc[key]["quote"] for key in MODES})
    quotes.update({f"exceptions[{i}]": q for i, q in enumerate(doc["exceptions"])})
    return [key for key, quote in quotes.items() if not quote.strip() or quote not in source]


def support(rule):
    """Project away each group's choice of loading sites before comparing plans.

    Positive demand, no per-group volume limit and no minimum number of groups.
    Each positive shipment can be carried by one group covering that site.
    """
    kind = rule["kind"]
    if kind == "free":
        return "true"
    if kind == "direct" and rule["max"] is not None:
        count = " ".join(f"(ite (> {s} 0) 1 0)" for s in SITES)
        return f"(<= (+ {count}) {rule['max']})"
    if (kind != "group" or rule["complete"] is not True or not rule["object"].strip()
            or rule["per"] is None or rule["max"] is None):
        raise ValueError("incomplete or unsupported allocation")
    choices = [frozenset(subset) for size in range(min(rule["per"], len(SITES)) + 1)
               for subset in itertools.combinations(SITES, size)]
    covers = {frozenset()}
    for _ in range(rule["max"]):
        covers = {old | new for old in covers for new in choices}
    options = []
    for allowed in sorted(covers, key=lambda group: sorted(group)):
        if any(allowed < other for other in covers):
            continue
        excluded = " ".join(f"(= {s} 0)" for s in SITES if s not in allowed)
        options.append(f"(and {excluded})" if excluded else "true")
    return "(or " + " ".join(options) + ")"


def query(left, right, cases=None):
    lines = ["(set-option :timeout 5000)", "(set-logic QF_LIA)"]
    lines.extend(f"(declare-const {n} Int)" for n in NAMES)
    lines.append("(assert (and (<= 1 d) (<= d 4) (= (+ A B C) d)))")
    for q in SITES:
        c = q.lower()
        # Any shipping site can be opened. Fixed costs do not affect feasibility.
        lines.append(f"(assert (and (<= 1 {c}) (<= {c} 3) (<= 0 {q}) (<= {q} {c})))")
    if cases is not None:
        if len(cases) != len(NAMES) or not all(type(x) is int for x in cases):
            raise ValueError("bad fixed case")
        lines.extend(f"(assert (= {n} {v}))" for n, v in zip(NAMES, cases))
    lines += [f"(assert {support(left)})", f"(assert (not {support(right)}))", "(check-sat)"]
    return "\n".join(lines) + "\n"


def solve(program, z3, trace=None):
    def call(body):
        if trace is not None:
            Path(trace).write_text(body, encoding="ascii")
        result = subprocess.run([str(z3), "-in", "-smt2"], text=True, input=body,
                                capture_output=True, check=True)
        if result.stderr.strip():
            raise ValueError("Z3 diagnostic")
        return result.stdout.strip()

    answer = call(program)
    if answer == "unsat":
        return {"status": "指定範囲で反例なし"}
    if answer != "sat":
        raise ValueError("Z3 did not decide")
    model = call(program + "(get-value (" + " ".join(NAMES) + "))\n")
    if not model.startswith("sat\n"):
        raise ValueError("missing satisfiable model")
    entries = re.findall(r"\(([a-zA-Z])\s+([0-9]+)\)", model)
    if [k for k, _ in entries] != list(NAMES):
        raise ValueError("bad Z3 model")
    d, a, b, c, *ship = [int(v) for _, v in entries]
    return {"status": "反例あり", "demand": d, "caps": [a, b, c], "ship": ship}


def compare(left, right, z3, trace=None, cases=None):
    try:
        return solve(query(left, right, cases), z3, trace)
    except (OSError, ValueError, subprocess.SubprocessError) as exc:
        return {"status": "未検証", "reason": str(exc)}

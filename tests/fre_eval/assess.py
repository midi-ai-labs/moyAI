"""One schema/quotation retry, directional checks and a separate user-facing review."""
from itertools import permutations
from pathlib import Path
import json
import sys
import time

from collect import HERE, SOURCES, docs, hashes, read, review_prompt, run, save
from plans import MODES, compare, decode, ungrounded, unique


def check_identity(base, response):
    for key in ("model", "selected", "revision", "hub_prompt_sha256", "window", "effective_window"):
        if base[key] != response[key]:
            raise ValueError("inconsistent " + key)
    if not response["prepared"] or not response["complete"]:
        raise ValueError("incomplete Hub request")


def inspect(text, source):
    try:
        doc = decode(text)
    except (ValueError, RecursionError) as exc:
        return {"status": "未検証", "schema": False, "reason": str(exc)}
    missing = ungrounded(doc, source)
    return {"status": "要確認" if missing else "引用一致", "schema": True,
            "missing": missing, "document": doc}


def read_report(text):
    try:
        result = json.loads(text, object_pairs_hook=unique)
    except (ValueError, RecursionError):
        return None
    if not isinstance(result, dict) or result.keys() != {"finding", "example", "action", "question"}:
        return None
    if not all(isinstance(value, str) for value in result.values()):
        return None
    if not result["finding"].strip() or not result["action"].strip():
        return None
    return result


def assess(binary, root, z3):
    before = json.loads(read(root / "before.json"))
    if hashes(root) != before or json.loads(read(root / "after.json")) != before:
        raise ValueError("fixture differs")
    base = json.loads(read(root / "baseline" / "response.json"))
    check_identity(base, base)
    checks = {}
    for key, name in SOURCES.items():
        response = json.loads(read(root / key / "response.json"))
        check_identity(base, response)
        source = read(root / "fixture" / name)
        checks[key] = [inspect(response["text"], source)]
        if checks[key][0]["status"] != "引用一致":
            prompt = read(HERE / "extract.md") + "\n" + read(HERE / "format.md") + docs(root, [name])
            response = run(binary, root, key + "-retry", prompt)
            check_identity(base, response)
            checks[key].append(inspect(response["text"], source))
        save(root / (key + "-validation.json"), checks[key])

    conclude(binary, root, z3, base, checks)


def conclude(binary, root, z3, base, checks):
    before = json.loads(read(root / "before.json"))
    if hashes(root) != before:
        raise ValueError("source changed")
    tick = time.monotonic()
    # Never treat a successful comparison of abstract models as approval of a business rule.
    comparisons = {}
    for mode in MODES:
        for a, b in permutations(SOURCES, 2):
            left, right = checks[a][-1], checks[b][-1]
            key = f"{mode}-{a}-minus-{b}"
            if not left["schema"] or not right["schema"]:
                comparisons[key] = {"status": "未検証", "reason": "schema"}
                continue
            if any(mode in rec["missing"] or set(rec["missing"]) & {"capacity", "active", "demand"}
                   for rec in (left, right)):
                comparisons[key] = {"status": "未検証", "reason": "missing quote"}
                continue
            comparisons[key] = compare(left["document"][mode], right["document"][mode],
                                       z3, root / (key + ".smt2"))
    evidence = {"scope": "顧客1件、3拠点、需要1～4、容量各1～3、非負整数の出荷量。注文一致、容量上限、稼働拠点のみ。費用は対象外。",
                "source_review": {k: v[-1]["status"] for k, v in checks.items()},
                "questions": {k: v[-1].get("document", {}).get("questions", []) for k, v in checks.items()},
                "checks": comparisons, "solver_ms": round((time.monotonic()-tick)*1000)}
    save(root / "comparisons.json", evidence)
    record = ("\n\n--- 自動検査の記録 ---\n資料ごとに抽出した割当規則を共通の配送量で比較しました。"
              "a-minus-b は a だけで許される計画の探索です。model は実装から読み取った定式化です。"
              "caps と ship は拠点 A,B,C 順。引用一致は解釈の正しさを保証しません。"
              "この記録を原文と照らし合わせてください。\n" + json.dumps(evidence, ensure_ascii=False))
    result = run(binary, root, "synthesis", review_prompt(root, record))
    check_identity(base, result)
    if hashes(root) != before:
        raise ValueError("source changed")
    save(root / "final-hashes.json", before)
    report = read_report(result["text"])
    save(root / "report.json", {"status": "要確認" if report else "未検証", "report": report})
    if report is None:
        raise ValueError("no structured review, retain solver evidence separately")


if __name__ == "__main__":
    assess(*(Path(arg).resolve() for arg in sys.argv[1:]))

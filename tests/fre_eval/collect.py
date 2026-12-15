"""Run on a fresh Case 8-2 fixture. No test answers or previous turns are in scope."""
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import time
from datetime import datetime, timezone

HERE = Path(__file__).resolve().parent
SOURCES = {"requirement": "requirement.md", "design": "design.md", "model": "delivery_plan.py"}
TEST = "hub::connection::runtime::fre_eval::hub_review"


def read(path):
    return path.read_text(encoding="utf-8-sig")


def hashes(root):
    return {p.name: hashlib.sha256(p.read_bytes()).hexdigest()
            for p in sorted((root / "fixture").iterdir()) if p.is_file()}


def save(path, data):
    with path.open("x", encoding="utf8") as f:
        json.dump(data, f, ensure_ascii=False, indent=2)


def docs(root, names):
    return "".join(f"\n\n--- {name} ---\n{read(root / 'fixture' / name)}" for name in names)


def review_prompt(root, evidence=""):
    return (read(HERE / "review.md") + docs(root, SOURCES.values())
            + evidence + "\n\n" + read(HERE / "reply.md"))


def run(binary, root, name, prompt):
    job = root / name
    job.mkdir()
    (job / "request.txt").write_text(prompt, encoding="utf8")
    start = datetime.now(timezone.utc)
    tick = time.monotonic()
    print(start.isoformat(), name, flush=True)
    with (job / "test.log").open("wb") as log:
        proc = subprocess.run([str(binary), "--ignored", "--exact", TEST, "--nocapture"],
                              cwd=job, env={**os.environ, "MOYAI_FRE_EVAL_JOB": str(job)},
                              stdout=log, stderr=subprocess.STDOUT)
    save(job / "timing.json", dict(started=start.isoformat(), exit=proc.returncode,
         finished=datetime.now(timezone.utc).isoformat(), elapsed_ms=round((time.monotonic()-tick)*1000)))
    proc.check_returncode()
    result = json.loads(read(job / "response.json"))
    if not result["complete"]:
        raise ValueError(f"{name}: incomplete response")
    print(name, result["model"], result["usage"], flush=True)
    return result


def collect(binary, root):
    before = hashes(root)
    save(root / "before.json", before)
    try:
        run(binary, root, "baseline", review_prompt(root))
        for key, name in SOURCES.items():
            run(binary, root, key, read(HERE / "extract.md") + docs(root, [name]))
    finally:
        after = hashes(root)
        save(root / "after.json", after)
        if before != after:
            raise RuntimeError("input changed")


if __name__ == "__main__":
    collect(*(Path(arg).resolve() for arg in sys.argv[1:]))

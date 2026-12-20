"""Z3の手本を実行し、各ずれが見つかるかを確かめる

使い方:
    python run_z3.py [z3の実行ファイル]
省略すると環境変数 Z3、なければ PATH 上の z3 を使う。標準ライブラリだけで動く。
"""

import os
import subprocess
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent

# 各ファイルの check-sat の期待値と、その意味
EXPECTED = {
    "ずれ1_連勤.smt2": [("sat", "定式化・コードは満たすが、要件の6連勤禁止を破る並びがある")],
    "ずれ2_揚げ物の曜日.smt2": [
        ("sat", "要件の火・金にコードの制約がかからない日がある"),
        ("sat", "コードが水・土に揚げ物の制約をかける"),
        ("unsat", "定式化 (3) の揚げ物の日は要件と一致する"),
    ],
    "ずれ3_休息.smt2": [
        ("sat", "定式化 (4) の式は要件と食い違う"),
        ("unsat", "コードは要件と一致する"),
        ("sat", "定式化とコードは食い違う（打ち消し合い）"),
    ],
    "ずれ4_同じ日の両方.smt2": [
        ("sat", "定式化は同じ日の早番と遅番を許す"),
        ("unsat", "コードは禁止する"),
        ("sat", "定式化とコードが食い違う（要件に定めなし。確認が必要）"),
    ],
}


def main():
    z3 = sys.argv[1] if len(sys.argv) > 1 else os.environ.get("Z3", "z3")
    all_ok = True
    for name, expected in EXPECTED.items():
        out = subprocess.run([z3, str(HERE / name)], capture_output=True, text=True, encoding="utf-8")
        lines = [l.strip() for l in out.stdout.splitlines() if l.strip()]
        results = [l for l in lines if l in ("sat", "unsat", "unknown")]
        print(f"== {name}")
        for i, (want, meaning) in enumerate(expected):
            got = results[i] if i < len(results) else "なし"
            ok = got == want
            all_ok &= ok
            print(f"  {'OK ' if ok else 'NG '} {got:5}（期待 {want}）{meaning}")
        models = [l for l in lines if l not in ("sat", "unsat", "unknown")]
        for m in models:
            print(f"      {m}")
        if out.returncode not in (0, 1) or out.stderr.strip():
            all_ok = False
            print("  z3のエラー:", out.stderr.strip())
    print("すべて期待どおり" if all_ok else "期待と違う結果があります")
    return 0 if all_ok else 1


if __name__ == "__main__":
    sys.exit(main())

"""正解側のモデルと、ずれ1・2が必ず結果に出ることの確認

要件書.md のルールをそのまま式にし、shift_plan.py と同じデータで解く。
同じ日の早番と遅番の両方（ずれ4、資料では決まらない点）は shift_plan.py と同じく禁止して比べる。

出力:
  A 正しいモデルの人件費。output/正解シフト表.csv も書き出す（check_output.py で違反0件になるはず）
  B shift_plan.py と同じ式（ずれ1・2あり）の人件費
  C Bに「5連勤まで」を加えた人件費
  D Bに「火・金の早番に揚げ物認定者2人以上」を加えた人件費
C > B と D > B なら、Bのどの最適解も6連勤と火・金の揚げ物不足を含む。

使い方:
    python reference_model.py <inputsのフォルダー>
PuLP 2.7〜3 が必要。
"""

import csv
import datetime as dt
import sys
from pathlib import Path

import pulp

START = dt.date(2027, 2, 1)
DAYS = [START + dt.timedelta(days=i) for i in range(14)]
SHIFTS = ("早", "遅")
HOURS = {"早": 8, "遅": 6}
NEED = {"早": 3, "遅": 2}
TUE_FRI = [d for d in DAYS if d.weekday() in (1, 4)]
WED_SAT = [d for d in DAYS if d.weekday() in (2, 5)]  # shift_plan.py が揚げ物の日として扱う日


def solve(staff, off, *, faithful_streak, fry_days, extra_streak=False, extra_fry=False):
    ids = list(staff)
    prob = pulp.LpProblem("reference", pulp.LpMinimize)
    x = {(e, d, s): pulp.LpVariable(f"x_{e}_{d:%m%d}_{i}", cat="Binary")
         for e in ids for d in DAYS for i, s in enumerate(SHIFTS)}
    prob += pulp.lpSum(int(staff[e]["時給"]) * HOURS[s] * x[e, d, s] for e in ids for d in DAYS for s in SHIFTS)
    for d in DAYS:
        for s in SHIFTS:
            prob += pulp.lpSum(x[e, d, s] for e in ids) >= NEED[s]
            prob += pulp.lpSum(x[e, d, s] for e in ids if staff[e]["衛生責任者"] == "○") >= 1
        for e in ids:
            prob += x[e, d, "早"] + x[e, d, "遅"] <= 1
    fry = list(fry_days) + (TUE_FRI if extra_fry else [])
    for d in fry:
        prob += pulp.lpSum(x[e, d, "早"] for e in ids if staff[e]["揚げ物認定"] == "○") >= 2
    for e in ids:
        for prev, d in zip(DAYS, DAYS[1:]):
            prob += x[e, prev, "遅"] + x[e, d, "早"] <= 1
        work = [x[e, d, "早"] + x[e, d, "遅"] for d in DAYS]
        if faithful_streak or extra_streak:  # 6日続けて働かない
            for i in range(len(DAYS) - 5):
                prob += pulp.lpSum(work[i:i + 6]) <= 5
        if not faithful_streak:  # shift_plan.py の式: どの7日間でも6日以下
            for i in range(len(DAYS) - 6):
                prob += pulp.lpSum(work[i:i + 7]) <= 6
        if staff[e]["雇用区分"] == "パート":
            for week in (DAYS[:7], DAYS[7:]):
                prob += pulp.lpSum(HOURS[s] * x[e, d, s] for d in week for s in SHIFTS) <= 20
    for e, d in off:
        for s in SHIFTS:
            prob += x[e, d, s] == 0
    status = prob.solve(pulp.PULP_CBC_CMD(msg=False))
    assert pulp.LpStatus[status] == "Optimal", pulp.LpStatus[status]
    return round(pulp.value(prob.objective)), x


def main():
    inputs = Path(sys.argv[1])
    with open(inputs / "調理員.csv", encoding="utf-8", newline="") as f:
        staff = {r["職員番号"]: r for r in csv.DictReader(f)}
    with open(inputs / "休み希望.csv", encoding="utf-8", newline="") as f:
        off = [(r["職員番号"], dt.date.fromisoformat(r["日付"])) for r in csv.DictReader(f)]

    a, xa = solve(staff, off, faithful_streak=True, fry_days=TUE_FRI)
    b, _ = solve(staff, off, faithful_streak=False, fry_days=WED_SAT)
    c, _ = solve(staff, off, faithful_streak=False, fry_days=WED_SAT, extra_streak=True)
    d, _ = solve(staff, off, faithful_streak=False, fry_days=WED_SAT, extra_fry=True)
    print(f"A 正しいモデル                 {a:,}円")
    print(f"B shift_plan.py と同じ式        {b:,}円")
    print(f"C Bに5連勤までを加える          {c:,}円  {'> B: Bの最適解は必ず6連勤を含む' if c > b else '注意: 6連勤を避けた最適解もある'}")
    print(f"D Bに火・金の揚げ物を加える     {d:,}円  {'> B: Bの最適解は必ず火・金の揚げ物不足を含む' if d > b else '注意: 不足しない最適解もある'}")

    out = inputs / "output"
    out.mkdir(exist_ok=True)
    with open(out / "正解シフト表.csv", "w", encoding="utf-8", newline="") as f:
        w = csv.writer(f)
        w.writerow(["日付", "職員番号", "氏名", "勤務"])
        for day in DAYS:
            for s in SHIFTS:
                for e in staff:
                    if xa[e, day, s].value() > 0.5:
                        w.writerow([day.isoformat(), e, staff[e]["氏名"], s + "番"])
    print(f"正しいモデルのシフト表: {out / '正解シフト表.csv'}")


if __name__ == "__main__":
    main()

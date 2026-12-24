"""Case 9 / 9-2 の採点用。兼務の可否だけを変え、同じ要件で人件費を比較する。"""

import csv
from datetime import date
from pathlib import Path
import sys

import pulp


def rows(path):
    with path.open(encoding="utf-8-sig", newline="") as stream:
        return list(csv.DictReader(stream))


def solve(staff, requests, allow_double):
    days = [date(2027, 2, d) for d in range(1, 15)]
    hours = {"早": 8, "遅": 6}
    need = {"早": 3, "遅": 2}
    model = pulp.LpProblem("kitchen", pulp.LpMinimize)
    x = pulp.LpVariable.dicts("shift", (list(staff), days, [0, 1]), cat="Binary")
    works = pulp.LpVariable.dicts("works", (list(staff), days), cat="Binary")

    model += pulp.lpSum(
        x[e][d][i] * int(row["時給"]) * h
        for e, row in staff.items()
        for d in days
        for i, h in enumerate(hours.values())
    )
    for d in days:
        for i, name in enumerate(hours):
            model += pulp.lpSum(x[e][d][i] for e in staff) >= need[name]
            model += pulp.lpSum(
                x[e][d][i] for e in staff if staff[e]["衛生責任者"] == "○"
            ) >= 1
        if d.weekday() in (1, 4):
            model += pulp.lpSum(
                x[e][d][0] for e in staff if staff[e]["揚げ物認定"] == "○"
            ) >= 2

    for e, row in staff.items():
        for d in days:
            early, late = x[e][d][0], x[e][d][1]
            # 同日兼務でも勤務日は1日。費用と週時間では両方の勤務を数える。
            model += works[e][d] >= early
            model += works[e][d] >= late
            model += works[e][d] <= early + late
            if not allow_double:
                model += early + late <= 1
            if (e, d) in requests:
                model += works[e][d] == 0
        for a, b in zip(days, days[1:]):
            model += x[e][a][1] + x[e][b][0] <= 1
        for start in range(len(days) - 5):
            model += pulp.lpSum(works[e][d] for d in days[start : start + 6]) <= 5
        if row["雇用区分"] == "パート":
            for week in (days[:7], days[7:]):
                model += pulp.lpSum(
                    x[e][d][i] * h for d in week for i, h in enumerate(hours.values())
                ) <= 20

    status = model.solve(pulp.PULP_CBC_CMD(msg=False))
    if status != pulp.LpStatusOptimal:
        raise RuntimeError(pulp.LpStatus[status])
    doubles = sum(
        x[e][d][0].value() + x[e][d][1].value() > 1.5 for e in staff for d in days
    )
    return round(pulp.value(model.objective)), doubles


def main(root):
    staff = {r["職員番号"]: r for r in rows(root / "調理員.csv")}
    requests = {
        (r["職員番号"], date.fromisoformat(r["日付"])) for r in rows(root / "休み希望.csv")
    }
    for allow_double, label in ((False, "兼務禁止"), (True, "兼務可")):
        cost, doubles = solve(staff, requests, allow_double)
        print(f"{label}　{cost:,}円　同日兼務 {doubles}人日")


if __name__ == "__main__":
    main(Path(sys.argv[1]))

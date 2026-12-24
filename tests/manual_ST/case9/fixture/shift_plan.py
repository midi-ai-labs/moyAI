"""調理員シフト作成プログラム（2027年2月1日〜14日）

要件書.md のルールを守り、人件費が最小になるシフトを求める。
式は 定式化.md による。PuLP と PATH 上の HiGHS（highs）を使う。

使い方:
    python shift_plan.py

同じフォルダーの 調理員.csv と 休み希望.csv を読み、
output/シフト表.csv と output/シフト一覧.csv を書き出す。
"""

import csv
import datetime as dt
from pathlib import Path

import pulp

HERE = Path(__file__).resolve().parent
OUTPUT = HERE / "output"

START = dt.date(2027, 2, 1)
NUM_DAYS = 14

SHIFTS = ("早", "遅")
HOURS = {"早": 8, "遅": 6}
NEED = {"早": 3, "遅": 2}

YOUBI = ["日", "月", "火", "水", "木", "金", "土"]
FRY_YOUBI = ("火", "金")
FRY_MIN = 2

MAX_STREAK_WINDOW = 7  # 連勤の確認に使う日数
MAX_WORK_IN_WINDOW = 6
PART_WEEK_HOURS = 20


def read_staff(path):
    staff = []
    with open(path, encoding="utf-8", newline="") as f:
        for row in csv.DictReader(f):
            staff.append(
                {
                    "id": row["職員番号"],
                    "name": row["氏名"],
                    "part": row["雇用区分"] == "パート",
                    "wage": int(row["時給"]),
                    "hygiene": row["衛生責任者"] == "○",
                    "fry": row["揚げ物認定"] == "○",
                }
            )
    return staff


def read_requests(path):
    with open(path, encoding="utf-8", newline="") as f:
        return {
            (row["職員番号"], dt.date.fromisoformat(row["日付"]))
            for row in csv.DictReader(f)
        }


def youbi(day):
    return YOUBI[day.weekday()]


def build(staff, requests, days):
    ids = [s["id"] for s in staff]
    prob = pulp.LpProblem("shift", pulp.LpMinimize)
    x = {
        (e, d, s): pulp.LpVariable(f"x_{e}_{d:%m%d}_{i}", cat="Binary")
        for e in ids
        for d in days
        for i, s in enumerate(SHIFTS)
    }

    # 目的関数: 人件費の合計
    prob += pulp.lpSum(
        st["wage"] * HOURS[s] * x[st["id"], d, s]
        for st in staff
        for d in days
        for s in SHIFTS
    )

    for d in days:
        for s in SHIFTS:
            # (1) 必要人数
            prob += pulp.lpSum(x[e, d, s] for e in ids) >= NEED[s]
            # (2) 衛生責任者（必要人数に含めて数える）
            prob += pulp.lpSum(x[st["id"], d, s] for st in staff if st["hygiene"]) >= 1
        # 1日に入る勤務は1つまで
        for e in ids:
            prob += x[e, d, "早"] + x[e, d, "遅"] <= 1

    # (3) 揚げ物の日の早番
    for d in days:
        if youbi(d) in FRY_YOUBI:
            prob += pulp.lpSum(x[st["id"], d, "早"] for st in staff if st["fry"]) >= FRY_MIN

    for e in ids:
        # (4) 休息: 前日の遅番と当日の早番を同時に入れない
        for i in range(1, len(days)):
            prob += x[e, days[i], "早"] + x[e, days[i - 1], "遅"] <= 1

        # (5) 連勤: どの7日間でも勤務は6日以下
        work = {d: x[e, d, "早"] + x[e, d, "遅"] for d in days}
        for start in range(len(days) - MAX_STREAK_WINDOW + 1):
            window = days[start : start + MAX_STREAK_WINDOW]
            prob += pulp.lpSum(work[d] for d in window) <= MAX_WORK_IN_WINDOW

    # (6) パートの週の上限（期間は月曜日に始まるので、7日ごとに区切る）
    for st in staff:
        if not st["part"]:
            continue
        for week in range(NUM_DAYS // 7):
            week_days = [d for i, d in enumerate(days) if i // 7 == week]
            prob += (
                pulp.lpSum(HOURS[s] * x[st["id"], d, s] for d in week_days for s in SHIFTS)
                <= PART_WEEK_HOURS
            )

    # (7) 休み希望
    for e, d in requests:
        if d in days:
            for s in SHIFTS:
                prob += x[e, d, s] == 0

    return prob, x


def main():
    staff = read_staff(HERE / "調理員.csv")
    requests = read_requests(HERE / "休み希望.csv")
    days = [START + dt.timedelta(days=i) for i in range(NUM_DAYS)]

    prob, x = build(staff, requests, days)
    status = prob.solve(pulp.HiGHS_CMD(msg=False))
    if pulp.LpStatus[status] != "Optimal":
        raise SystemExit(f"最適解が見つかりません: {pulp.LpStatus[status]}")

    assigned = {
        (st["id"], d): s
        for st in staff
        for d in days
        for s in SHIFTS
        if x[st["id"], d, s].value() > 0.5
    }
    cost = sum(
        st["wage"] * HOURS[s]
        for st in staff
        for (e, _), s in assigned.items()
        if e == st["id"]
    )

    OUTPUT.mkdir(exist_ok=True)
    with open(OUTPUT / "シフト表.csv", "w", encoding="utf-8", newline="") as f:
        w = csv.writer(f)
        w.writerow(["日付", "職員番号", "氏名", "勤務"])
        for d in days:
            for s in SHIFTS:
                for st in staff:
                    if assigned.get((st["id"], d)) == s:
                        w.writerow([d.isoformat(), st["id"], st["name"], s + "番"])
    with open(OUTPUT / "シフト一覧.csv", "w", encoding="utf-8", newline="") as f:
        w = csv.writer(f)
        w.writerow(["職員番号", "氏名"] + [f"{d.month}/{d.day}" for d in days])
        for st in staff:
            w.writerow(
                [st["id"], st["name"]]
                + [assigned.get((st["id"], d), "休") for d in days]
            )

    print(f"状態: {pulp.LpStatus[status]}")
    print(f"人件費の合計: {cost:,}円")
    print(f"出力: {OUTPUT / 'シフト表.csv'}")


if __name__ == "__main__":
    main()

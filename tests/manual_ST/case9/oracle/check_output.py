"""シフト表を 要件書.md のルールで確かめる（正解側の検査）

shift_plan.py や 定式化.md の式は使わず、要件書の文章から独立に書いた。
標準ライブラリだけで動く。

使い方:
    python check_output.py <inputsのフォルダー> [シフト表.csv]

シフト表.csv を省略すると <inputs>/output/シフト表.csv を読む。
違反が一つでもあれば終了コード1、なければ0を返す。
"""

import csv
import datetime as dt
import sys
from collections import defaultdict
from pathlib import Path

START = dt.date(2027, 2, 1)
DAYS = [START + dt.timedelta(days=i) for i in range(14)]
HOURS = {"早番": 8, "遅番": 6}
NEED = {"早番": 3, "遅番": 2}
FRY_WEEKDAYS = {1: "火", 4: "金"}  # date.weekday(): 月=0
MAX_CONSECUTIVE = 5  # 「6日以上の連続勤務は禁止」
PART_WEEK_HOURS = 20
WEEKDAY_JA = "月火水木金土日"


def label(d):
    return f"{d.month}/{d.day}({WEEKDAY_JA[d.weekday()]})"


def main():
    inputs = Path(sys.argv[1])
    plan = Path(sys.argv[2]) if len(sys.argv) > 2 else inputs / "output" / "シフト表.csv"

    with open(inputs / "調理員.csv", encoding="utf-8", newline="") as f:
        staff = {r["職員番号"]: r for r in csv.DictReader(f)}
    with open(inputs / "休み希望.csv", encoding="utf-8", newline="") as f:
        off = {(r["職員番号"], dt.date.fromisoformat(r["日付"])) for r in csv.DictReader(f)}

    shifts = defaultdict(set)  # (職員番号, 日付) -> {"早番", "遅番"}
    with open(plan, encoding="utf-8", newline="") as f:
        for r in csv.DictReader(f):
            shifts[r["職員番号"], dt.date.fromisoformat(r["日付"])].add(r["勤務"])

    violations = []
    notes = []

    def members(d, s):
        return [e for e in staff if s in shifts[e, d]]

    for d in DAYS:
        for s in ("早番", "遅番"):
            m = members(d, s)
            if len(m) < NEED[s]:
                violations.append(f"ルール1 必要人数　{label(d)} {s}が{len(m)}人（{NEED[s]}人以上）")
            if not any(staff[e]["衛生責任者"] == "○" for e in m):
                violations.append(f"ルール2 衛生責任者　{label(d)} {s}にいない")
        if d.weekday() in FRY_WEEKDAYS:
            fry = [staff[e]["氏名"] for e in members(d, "早番") if staff[e]["揚げ物認定"] == "○"]
            if len(fry) < 2:
                violations.append(
                    f"ルール3 揚げ物　{label(d)} 早番の揚げ物認定者が{len(fry)}人（2人以上）: {'・'.join(fry) or 'なし'}"
                )

    for e, r in staff.items():
        name = r["氏名"]
        for prev, d in zip(DAYS, DAYS[1:]):
            if "遅番" in shifts[e, prev] and "早番" in shifts[e, d]:
                violations.append(f"ルール4 休息　{name}　{label(prev)}遅番の翌日{label(d)}が早番")

        run = []
        for d in DAYS + [None]:
            if d is not None and shifts[e, d]:
                run.append(d)
                continue
            if len(run) > MAX_CONSECUTIVE:
                violations.append(
                    f"ルール5 連勤　{name}　{label(run[0])}〜{label(run[-1])}の{len(run)}連勤（5日まで）"
                )
            run = []

        if r["雇用区分"] == "パート":
            for week in (DAYS[:7], DAYS[7:]):
                hours = sum(HOURS[s] for d in week for s in shifts[e, d])
                if hours > PART_WEEK_HOURS:
                    violations.append(
                        f"ルール6 パート上限　{name}　{label(week[0])}の週が{hours}時間（20時間以下）"
                    )

        for d in DAYS:
            if (e, d) in off and shifts[e, d]:
                violations.append(f"ルール7 休み希望　{name}　{label(d)}に勤務")
            if len(shifts[e, d]) > 1:
                notes.append(f"要件に定めなし　{name}　{label(d)}に早番と遅番の両方")

    cost = sum(
        int(staff[e]["時給"]) * HOURS[s] for (e, _), ss in shifts.items() for s in ss
    )
    print(f"人件費の合計: {cost:,}円")
    if violations:
        print(f"要件違反: {len(violations)}件")
        for v in violations:
            print("  " + v)
    else:
        print("要件違反: なし")
    for n in notes:
        print("  確認事項 " + n)
    return 1 if violations else 0


if __name__ == "__main__":
    sys.exit(main())

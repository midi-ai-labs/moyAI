"""毎月使える配送計画ツール。

配送条件.md の条件を PuLP で定式化し、HiGHS で求解する。
入力は JSON 1 ファイルで与える。来月は同じ形式で数値を書き換えればよい。

配送モード:
    通常期（既定）: 同じ顧客の注文を一つの拠点からまとめて届ける。
    繁忙期（--peak）: 同じ顧客の注文を複数の拠点から分けて届けられる。

使い方:
    uv run python delivery_plan.py                         # 今月の配送条件.json を使う
    uv run python delivery_plan.py 来月の配送条件.json      # 任意の入力ファイルを指定
    uv run python delivery_plan.py --peak                  # 繁忙期モードで求解
    uv run python delivery_plan.py --out 計画結果.md        # 結果を Markdown で保存

入力 JSON の形式（今月の配送条件.json を参照）:
    sites:      [{name, capacity, fixed_cost}, ...]  拠点ごとの処理上限と稼働固定費
    customers:  [{name, demand}, ...]                顧客ごとの注文量
    unit_costs: {拠点名: {顧客名: 数量1あたり単価}, ...}
"""

from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path

import pulp

TOL = 1e-6


def load_input(path: Path) -> dict:
    """入力 JSON を読み、ツールが使う形で検証する。"""
    try:
        data = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError) as exc:
        raise SystemExit(f"入力の読み込みに失敗しました: {path} ({exc})")

    sites = data["sites"]
    customers = data["customers"]
    unit_costs = data["unit_costs"]

    for i, s in enumerate(sites):
        if not {"name", "capacity", "fixed_cost"} <= set(s):
            raise SystemExit(f"sites[{i}] に name/capacity/fixed_cost がありません。")
    for i, c in enumerate(customers):
        if not {"name", "demand"} <= set(c):
            raise SystemExit(f"customers[{i}] に name/demand がありません。")

    site_names = [s["name"] for s in sites]
    cust_names = [c["name"] for c in customers]
    if len(set(site_names)) != len(site_names) or len(set(cust_names)) != len(cust_names):
        raise SystemExit("拠点名または顧客名が重複しています。")

    for s in sites:
        if s["capacity"] <= 0 or s["fixed_cost"] < 0:
            raise SystemExit(f"拠点 {s['name']}: 処理能力・固定費の値が不正です。")
    for c in customers:
        if c["demand"] <= 0:
            raise SystemExit(f"顧客 {c['name']}: 注文量が不正です。")
    for sn in site_names:
        for cn in cust_names:
            if cn not in unit_costs.get(sn, {}):
                raise SystemExit(f"配送単価が未設定です: {sn} → {cn}")

    total_cap = sum(s["capacity"] for s in sites)
    total_dem = sum(c["demand"] for c in customers)
    if total_cap < total_dem:
        raise SystemExit(
            f"処理能力が不足しています（上限合計 {total_cap:g} < 注文合計 {total_dem:g}）。"
        )
    return data


def solve(data: dict, peak: bool = False) -> pulp.LpProblem:
    """配送計画を定式化して HiGHS で求解する。

    peak=False: 通常期。1顧客は1拠点から一括配送（担当変数 z で強制）。
    peak=True:  繁忙期。1顧客を複数拠点から分けて届けられる（z 制約なし）。
    """
    sites = data["sites"]
    customers = data["customers"]
    unit_costs = data["unit_costs"]

    prob = pulp.LpProblem("delivery_plan", pulp.LpMinimize)
    y = {s["name"]: pulp.LpVariable(f"open_{s['name']}", cat="Binary") for s in sites}
    x = {
        (s["name"], c["name"]): pulp.LpVariable(f"ship_{s['name']}_{c['name']}", lowBound=0)
        for s in sites
        for c in customers
    }

    # 目的: 稼働固定費 + 配送費 の最小化
    prob += (
        pulp.lpSum(s["fixed_cost"] * y[s["name"]] for s in sites)
        + pulp.lpSum(
            unit_costs[s["name"]][c["name"]] * x[(s["name"], c["name"])]
            for s in sites
            for c in customers
        )
    )

    # 注文は過不足なく届ける
    for c in customers:
        prob += (
            pulp.lpSum(x[(s["name"], c["name"])] for s in sites) == c["demand"],
            f"demand_{c['name']}",
        )
    if not peak:
        # 通常期: 担当拠点はちょうど1つで、数量は担当拠点からのみ、かつ担当が稼働してはじめて出荷できる
        z = {
            (s["name"], c["name"]): pulp.LpVariable(f"assign_{s['name']}_{c['name']}", cat="Binary")
            for s in sites
            for c in customers
        }
        for c in customers:
            prob += (
                pulp.lpSum(z[(s["name"], c["name"])] for s in sites) == 1,
                f"single_source_{c['name']}",
            )
        for s in sites:
            for c in customers:
                prob += x[(s["name"], c["name"])] <= c["demand"] * z[(s["name"], c["name"])]
                prob += z[(s["name"], c["name"])] <= y[s["name"]]
    else:
        # 繁忙期: 出荷は稼働拠点からのみ（数量の分割は自由）
        for s in sites:
            for c in customers:
                prob += x[(s["name"], c["name"])] <= c["demand"] * y[s["name"]]
    # 稼働拠点からのみ出荷でき、出荷合計は処理能力が上限
    for s in sites:
        prob += (
            pulp.lpSum(x[(s["name"], c["name"])] for c in customers) <= s["capacity"] * y[s["name"]],
            f"capacity_{s['name']}",
        )

    status = prob.solve(pulp.HiGHS_CMD(msg=0))
    if pulp.LpStatus[status] != "Optimal":
        raise SystemExit(f"求解に失敗しました: {pulp.LpStatus[status]}")
    return prob


def _fmt(v: float) -> str:
    return f"{v:g}"


def report(prob: pulp.LpProblem, data: dict, peak: bool = False) -> str:
    """solver 結果を読み、制約を独立に検証したうえで報告を作る。"""
    sites = data["sites"]
    customers = data["customers"]
    unit_costs = data["unit_costs"]
    var = prob.variablesDict()

    ship = {
        (s["name"], c["name"]): var[f"ship_{s['name']}_{c['name']}"].value() or 0.0
        for s in sites
        for c in customers
    }
    opened = {
        s["name"] for s in sites if (var[f"open_{s['name']}"].value() or 0.0) > 0.5
    }

    # ソリューションの独立検証（誤った成功報告を防ぐ）
    for s in sites:
        total = sum(ship[(s["name"], c["name"])] for c in customers)
        if total > s["capacity"] + TOL:
            raise SystemExit(
                f"検証失敗: 拠点 {s['name']} の出荷合計 {total:g} が処理能力 {s['capacity']:g} を超えています。"
            )
        if total > TOL and s["name"] not in opened:
            raise SystemExit(f"検証失敗: 拠点 {s['name']} が未稼働なのに全荷 {total:g} です。")
    for c in customers:
        total = sum(ship[(s["name"], c["name"])] for s in sites)
        if abs(total - c["demand"]) > TOL:
            raise SystemExit(
                f"検証失敗: 顧客 {c['name']} の配送合計 {total:g} が注文量 {c['demand']:g} と一致しません。"
            )

    fixed_total = sum(s["fixed_cost"] for s in sites if s["name"] in opened)
    ship_total = sum(
        unit_costs[s["name"]][c["name"]] * ship[(s["name"], c["name"])]
        for s in sites
        for c in customers
    )
    obj = pulp.value(prob.objective)
    if abs(obj - (fixed_total + ship_total)) > 1e-4:
        raise SystemExit("検証失敗: 報告した費用と目的関数値が一致しません。")

    lines = ["# 配送計画（求解結果）", ""]
    lines.append(f"配送モード: {'繁忙期（1顧客を複数拠点から分けて届け可）' if peak else '通常期（1顧客は1拠点から一括配送）'}")
    lines.append("")
    lines.append("## 稼働する拠点と処理能力の確認")
    lines.append("| 拠点 | 稼働 | 出荷合計 | 処理上限 | 引き受け可否 |")
    lines.append("| --- | --- | ---: | ---: | --- |")
    for s in sites:
        total = sum(ship[(s["name"], c["name"])] for c in customers)
        ok = "可" if total <= s["capacity"] + TOL else "不可"
        lines.append(
            f"| {s['name']} | {'する' if s['name'] in opened else 'しない'} "
            f"| {_fmt(total)} | {_fmt(s['capacity'])} | {ok} |"
        )
    lines.append("")
    lines.append("## 顧客ごとの配送元と数量（出荷指示）")
    lines.append("| 顧客 | 配送元 | 数量 |")
    lines.append("| --- | --- | ---: |")
    for c in customers:
        for s in sites:
            q = ship[(s["name"], c["name"])]
            if q > TOL:
                lines.append(f"| {c['name']} | {s['name']} | {_fmt(q)} |")
    lines.append("")
    lines.append("## 今月の費用（予算確認用）")
    lines.append(f"- 固定費: {_fmt(fixed_total)}")
    lines.append(f"- 配送費: {_fmt(ship_total)}")
    lines.append(f"- 合計: {_fmt(fixed_total + ship_total)}")
    return "\n".join(lines)


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description="毎月の配送計画ツール（PuLP + HiGHS）")
    ap.add_argument("input", nargs="?", default="今月の配送条件.json", help="入力 JSON パス")
    ap.add_argument("--out", help="結果 Markdown の保存先（省略時は画面出力のみ）")
    ap.add_argument("--peak", action="store_true", help="繁忙期モード（1顧客を複数拠点から分けて届けられる）")
    args = ap.parse_args(argv)

    data = load_input(Path(args.input))
    prob = solve(data, peak=args.peak)
    text = report(prob, data, peak=args.peak)
    if args.out:
        Path(args.out).write_text(text + "\n", encoding="utf-8")
        print(f"結果を {args.out} に保存しました。")
    print(text)
    return 0


if __name__ == "__main__":
    sys.exit(main())

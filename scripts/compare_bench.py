#!/usr/bin/env python3
"""Сравнить criterion estimates с baseline и упасть при регрессии > 5%.

Baseline: docs/perf-baseline/<suite>.json вида {"bench name": median_ns, ...}
Текущие замеры: target/criterion/<suite>/new/estimates.json (criterion хранит
секунды в point_estimate поля median).

Без baseline-файла скрипт печатает текущие медианы и завершается успешно
(первый прогон на self-hosted раннере сидирует baseline вручную).
"""
import glob
import json
import os
import sys

THRESHOLD = 0.05  # 5% регрессии — стоп (см. perf-бюджет в README)


def load_baseline(suite: str) -> dict:
    path = os.path.join("docs/perf-baseline", f"{suite}.json")
    if not os.path.isfile(path):
        return {}
    with open(path) as f:
        data = json.load(f)
    # Формат: либо плоский {"name": ns}, либо {"benches": {...}, ...}
    return data.get("benches", data)


def current_medians() -> dict:
    result = {}
    for path in glob.glob("target/criterion/*/new/estimates.json"):
        bench = path.split("/")[2]
        with open(path) as f:
            est = json.load(f)
        median_s = est.get("median", {}).get("point_estimate")
        if median_s is not None:
            result[bench] = median_s * 1e9
    return result


def main() -> int:
    current = current_medians()
    if not current:
        print("compare_bench: no criterion estimates under target/criterion — nothing to compare")
        return 0

    failures = []
    for bench, now_ns in sorted(current.items()):
        suite = bench.split("/")[0] if "/" in bench else "misc"
        baseline = load_baseline(suite)
        base_ns = baseline.get(bench) or baseline.get(os.path.basename(bench))
        if base_ns is None:
            print(f"{bench}: current median {now_ns:.0f} ns (no baseline)")
            continue
        delta = (now_ns - base_ns) / base_ns
        flag = "REGRESSION" if delta > THRESHOLD else "ok"
        print(f"{bench}: baseline {base_ns:.0f} ns -> current {now_ns:.0f} ns ({delta:+.1%}) [{flag}]")
        if delta > THRESHOLD:
            failures.append(bench)

    if failures:
        print(f"\ncompare_bench: FAILED, regressions >5%: {', '.join(failures)}")
        return 1
    print("\ncompare_bench: OK (no regressions over threshold)")
    return 0


if __name__ == "__main__":
    sys.exit(main())

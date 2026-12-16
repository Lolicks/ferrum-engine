#!/usr/bin/env python3
"""Проверка трёх уровня зависимостей (ADR-0006).

Тир crate'а определяется каталогом:
  tier 1 (Core):       crates/*, backends/*
  tier 2 (Extensions): extensions/*
  tier 3 (Games):      examples/* (примеры — потребители уровня игр);
                       пользовательские игры живут вне этого репозитория

Правила (только внутренние зависимости, внешние игнорируются):
  - Core не зависит от Extensions/Games.
  - Extensions зависят только от публичных точек входа Core:
    `ferrum-core` и `ferrum-extension-api`.
  - Games/примеры могут зависеть от Core и Extensions, но не наоборот.

Запуск: python3 scripts/check_tiers.py  (код выхода 1 при нарушениях)
"""
import os
import re
import sys

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))

TIER_PUBLIC_ENTRY_POINTS = {"ferrum-core", "ferrum-extension-api"}


def tier_of(rel_path: str) -> int:
    parts = rel_path.split(os.sep)
    if parts[0] in ("crates", "backends"):
        return 1
    if parts[0] == "extensions":
        return 2
    if parts[0] == "examples":
        return 3
    return 0


def parse_manifest(path: str):
    """Вернуть (имя пакета, множество внутренних имён не знаем — все deps).

    Минимальный парсер: секции *dependencies, ключи до '='.
    """
    name = None
    deps = []
    section = ""
    with open(path, encoding="utf-8") as f:
        for raw in f:
            line = raw.strip()
            if not line or line.startswith("#"):
                continue
            if line.startswith("[") and line.endswith("]"):
                section = line.strip("[]")
                continue
            m = re.match(r'^([A-Za-z0-9_-]+|"[^"]+")\s*=', line)
            if not m:
                continue
            key = m.group(1).strip('"')
            if section == "package" and key == "name":
                val = line.split("=", 1)[1].strip().strip('"')
                name = val
            elif section.endswith("dependencies"):
                deps.append(key)
    return name, deps


def main() -> int:
    manifests = []
    for dirpath, dirnames, filenames in os.walk(ROOT):
        dirnames[:] = [d for d in dirnames if d != "target" and not d.startswith(".git")]
        if "Cargo.toml" in filenames:
            manifests.append(os.path.join(dirpath, "Cargo.toml"))

    packages = {}  # name -> (tier, relpath, deps)
    for path in manifests:
        rel = os.path.relpath(path, ROOT)
        tier = tier_of(rel)
        if tier == 0:
            continue
        name, deps = parse_manifest(path)
        if name:
            packages[name] = (tier, rel, deps)

    violations = []
    for name, (tier, rel, deps) in sorted(packages.items()):
        for dep in deps:
            if dep not in packages:
                continue  # внешняя зависимость
            dep_tier = packages[dep][0]
            if tier == 1 and dep_tier != 1:
                violations.append(
                    f"Core crate {name} ({rel}) зависит от tier-{dep_tier} crate {dep}"
                )
            elif tier == 2 and dep not in TIER_PUBLIC_ENTRY_POINTS:
                violations.append(
                    f"Extension {name} ({rel}) зависит от {dep} — разрешены только "
                    f"публичные точки Core {sorted(TIER_PUBLIC_ENTRY_POINTS)}"
                )
            # tier 3 может зависеть от tier 1 и 2 свободно

    for tier in (1, 2, 3):
        names = sorted(n for n, (t, _, _) in packages.items() if t == tier)
        print(f"tier {tier}: {', '.join(names) if names else '(empty)'}")

    if violations:
        print("\nTIER VIOLATIONS:")
        for v in violations:
            print(f"  - {v}")
        return 1
    print("\ncheck_tiers: OK — dependency rules hold")
    return 0


if __name__ == "__main__":
    sys.exit(main())

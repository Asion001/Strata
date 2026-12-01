#!/usr/bin/env python3
"""Line-coverage gate on an lcov file (cargo llvm-cov), independent of
Codecov: the storage-core files and the Rust total must not fall below
their floors in coverage-floors.json. The floors only go up: when coverage
rises, raise them (--update writes the measured values, never lower ones),
until they reach the targets (100% for the storage core, 90% overall).

  coverage-gate.py lcov.info                 check, print a Markdown table
  coverage-gate.py lcov.info --update        raise the floors to what was measured
"""
import json
import sys
from pathlib import Path

FLOORS = Path(__file__).resolve().parent.parent / "coverage-floors.json"
# The code that can lose data (hashed store, GC, mount resolution, moves and
# the save and write paths), as in codecov.yml.
CORE = [
    "crates/storage/src/hashed.rs",
    "crates/server/src/background.rs",
    "crates/server/src/mounts.rs",
    "crates/server/src/vfs.rs",
]
TARGET = {"core": 100.0, "total": 90.0}


def measure(lcov):
    per, cur = {}, None
    for line in open(lcov, encoding="utf-8"):
        line = line.strip()
        if line.startswith("SF:"):
            p = line[3:]
            i = p.find("crates/")
            cur = p[i:] if i >= 0 else None
            if cur and ("/tests/" in cur or "/benches/" in cur or not cur.endswith(".rs")):
                cur = None
            if cur:
                per.setdefault(cur, [0, 0])
        elif line.startswith("DA:") and cur:
            hits = int(line.split(",")[1])
            per[cur][1] += 1
            per[cur][0] += hits > 0
    pct = lambda h, t: 100.0 * h / t if t else 100.0
    out = {f: pct(*per.get(f, (0, 0))) for f in CORE}
    hit = sum(h for h, _ in per.values())
    total = sum(t for _, t in per.values())
    out["rust total"] = pct(hit, total)
    return out


def main():
    lcov = sys.argv[1]
    got = measure(lcov)
    floors = json.loads(FLOORS.read_text()) if FLOORS.exists() else {}
    if "--update" in sys.argv:
        new = {k: max(floors.get(k, 0.0), round(v - 0.05, 1)) for k, v in got.items()}
        FLOORS.write_text(json.dumps(new, indent=2) + "\n")
        print(f"floors written to {FLOORS.name}")
        return 0
    failed = []
    print("### Line coverage (Rust): floors and targets\n")
    print("| Code | Lines | Floor | Target | |\n|---|---|---|---|---|")
    for k, v in got.items():
        target = TARGET["total"] if k == "rust total" else TARGET["core"]
        floor = floors.get(k)
        if floor is None:
            mark = "no floor"
        elif v + 1e-9 < floor:
            mark = "❌ below the floor"
            failed.append(k)
        elif v >= target:
            mark = "✅ at target"
        else:
            mark = f"✅ ({target - v:.1f} to go)"
        shown = "–" if floor is None else f"{floor:.1f}%"
        print(f"| `{k}` | {v:.1f}% | {shown} | {target:.0f}% | {mark} |")
    raise_ = [k for k, v in got.items() if floors.get(k) is not None and v - floors[k] >= 0.5]
    if raise_:
        print(f"\nAbove the floor by 0.5 or more: {', '.join(raise_)}. Raise the floors "
              "(`scripts/coverage-gate.py lcov.info --update`) so they hold the gain.")
    if failed:
        print(f"\n**Coverage dropped below the floor:** {', '.join(failed)}")
    missing = [k for k in got if k not in floors]
    if missing:
        print(f"\n**No floor for:** {', '.join(missing)}")
        return 1
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())

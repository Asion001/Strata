#!/usr/bin/env python3
"""Report a cargo-mutants run (Markdown on stdout) and compare it with
mutants-baseline.json, the number of surviving mutants per file.

Fails when more mutants survive in all than the baseline says. The count
only goes down: after better tests, run with --update and commit the file.

  mutants-gate.py mutants.out            report and check
  mutants-gate.py mutants.out --update   write the baseline
"""

import collections
import json
import sys
from pathlib import Path

BASELINE = Path(__file__).resolve().parent.parent / "mutants-baseline.json"


def lines(out: Path, name: str) -> list[str]:
    # (cargo-mutants writes all four lists, empty or not.)
    return [l for l in (out / f"{name}.txt").read_text().splitlines() if l]


def main() -> int:
    out = Path(sys.argv[1])
    missed = lines(out, "missed")
    now = collections.Counter(l.split(":", 1)[0] for l in missed)
    if "--update" in sys.argv[2:]:
        BASELINE.write_text(json.dumps(dict(sorted(now.items())), indent=2) + "\n")
        return 0
    base = json.loads(BASELINE.read_text())
    allowed = sum(base.values())
    counts = [len(lines(out, n)) for n in ("caught", "missed", "timeout", "unviable")]
    print("### Mutants of strata-storage\n")
    print("| Caught | Survived | Timed out | Unviable |\n|---|---|---|---|")
    print("| " + " | ".join(map(str, counts)) + " |\n")
    print("| File | Survived | Baseline |\n|---|---|---|")
    for f in sorted(now.keys() | base.keys()):
        up = " ⬆" if now[f] > base.get(f, 0) else ""
        print(f"| `{f}` | {now[f]}{up} | {base.get(f, 0)} |")
    print()
    if missed:
        print("#### Survived (the tests didn't notice)\n\n```")
        print("\n".join(missed))
        print("```\n")
    if len(missed) > allowed:
        print(f"**{len(missed)} mutants survived, {allowed} allowed.**")
        print(f"{len(missed)} mutants survived, {allowed} allowed", file=sys.stderr)
        return 1
    if len(missed) < allowed:
        print("Fewer than the baseline: lower it with `scripts/mutants-gate.py mutants.out --update`.")
    return 0


if __name__ == "__main__":
    sys.exit(main())

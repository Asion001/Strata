#!/usr/bin/env python3
"""Turn failed Rust tests in a `cargo test` log into GitHub annotations, so
a red check names the test (and its panic) without opening the log.

  cargo test ... 2>&1 | tee test.log; scripts/annotate-test-failures.py test.log
"""
import re
import sys

log = open(sys.argv[1], encoding="utf-8", errors="replace").read().splitlines()
panics = {}
current = None
for line in log:
    m = re.match(r"^---- (\S+) stdout ----$", line)
    if m:
        current = m.group(1)
        continue
    if current and current not in panics:
        m = re.match(r"^thread '.*' (?:\(\d+\) )?panicked at (\S+?):(\d+):\d+:$", line)
        if m:
            panics[current] = [m.group(1), m.group(2), ""]
        elif current in panics and not panics[current][2] and line.strip():
            panics[current][2] = line.strip()
failed = []
for line in log:
    m = re.match(r"^test (\S+) \.\.\. FAILED$", line)
    if m and m.group(1) not in failed:
        failed.append(m.group(1))
# (A panic's message is the line after "panicked at".)
for i, line in enumerate(log):
    m = re.match(r"^---- (\S+) stdout ----$", line)
    if m and m.group(1) in panics and not panics[m.group(1)][2]:
        for nxt in log[i + 1 : i + 6]:
            if nxt.strip() and "panicked at" not in nxt:
                panics[m.group(1)][2] = nxt.strip()
                break


def data(s):
    return s.replace("%", "%25").replace("\r", "%0D").replace("\n", "%0A")


def prop(s):
    return data(s).replace(":", "%3A").replace(",", "%2C")


for name in failed:
    where = panics.get(name)
    if where:
        print(f"::error file={prop(where[0])},line={where[1]},title={prop('Rust test failed: ' + name)}::{data(where[2] or 'panicked')}")
    else:
        print(f"::error title={prop('Rust test failed: ' + name)}::see the test log")
if not failed:
    print("::error title=cargo test failed::no failed test found in the log (a build error or a crash?)")

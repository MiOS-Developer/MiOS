#!/usr/bin/env python3
"""Run every line of safe.txt through beside.py. Usage: run-safe.py [SECONDS_PER_SERVICE]; the report goes to stdout."""
import os, shlex, subprocess, sys
here = os.path.dirname(os.path.abspath(__file__))
for line in open(os.path.join(here, "safe.txt")):
    kind, *rest = shlex.split(line, comments=True) or [""]
    if kind not in ("S", "R"):
        continue
    if kind == "S":
        rest = ["--seconds", sys.argv[1] if len(sys.argv) > 1 else rest[0]] + rest[1:]
    print("##", shlex.join(rest), flush=True)
    try:
        subprocess.run([sys.executable, os.path.join(here, "beside.py")] + rest, stdin=subprocess.DEVNULL, timeout=300)
    except subprocess.TimeoutExpired:
        print("took over 300 s, stopped")
    sys.stdout.flush()

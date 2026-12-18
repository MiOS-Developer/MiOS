#!/usr/bin/env python3
"""AST lint: no blocking subprocess call inside an `async def` (task 1758).

Usage: check-no-blocking-in-async.py [file ...]   (default: agent-pipe server.py)
Exit 1 and print one line per offence. A nested plain `def` is not async scope.
"""
import ast
import os
import sys

ROOT = os.environ.get("MIOS_DRIFT_ROOT") or os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
DEFAULT = ["usr/lib/mios/agent-pipe/server.py"]
BLOCKING = {("subprocess", n) for n in ("run", "call", "check_call", "check_output")} | {("time", "sleep"), ("os", "system")}


def offences(src, name="<src>"):
    out = []

    def walk(node, in_async):
        for ch in ast.iter_child_nodes(node):
            if isinstance(ch, ast.AsyncFunctionDef):
                walk(ch, True)
            elif isinstance(ch, (ast.FunctionDef, ast.Lambda)):
                walk(ch, False)
            else:
                if in_async and isinstance(ch, ast.Call) and isinstance(ch.func, ast.Attribute) \
                        and isinstance(ch.func.value, ast.Name) \
                        and (ch.func.value.id, ch.func.attr) in BLOCKING:
                    out.append("%s:%d: blocking %s.%s inside async def" % (name, ch.lineno, ch.func.value.id, ch.func.attr))
                walk(ch, in_async)

    walk(ast.parse(src), False)
    return out


def main(argv):
    bad = []
    for f in argv or DEFAULT:
        p = f if os.path.isabs(f) else os.path.join(ROOT, f)
        with open(p, encoding="utf-8") as fh:
            bad += offences(fh.read(), f)
    if bad:
        print("\n".join(bad))
        return 1
    print("no blocking calls inside async def")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))

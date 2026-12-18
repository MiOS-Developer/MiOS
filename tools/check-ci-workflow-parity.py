#!/usr/bin/env python3
# AI-hint: Fails when the GitHub and Forgejo workflows do not carry the same named gate steps ([ci.parity] in the SSOT).
# AI-related: usr/share/mios/mios.toml, automation/98-drift-checks.sh, .forgejo/workflows/build-mios.yml, .github/workflows/mios-ci.yml
"""Usage: check-ci-workflow-parity.py [ROOT]. Prints one violation per line; exit 1 if any."""
import re
import sys
from pathlib import Path

try:
    import tomllib
except ModuleNotFoundError:  # pragma: no cover
    import tomli as tomllib  # type: ignore

STEP = re.compile(r"^(\s*)- name:\s*(.+?)\s*$")


def steps(text):
    """Map step name -> run/body text, scanning `- name:` blocks line by line."""
    out, name, indent, body = {}, None, 0, []
    for line in text.splitlines():
        m = STEP.match(line)
        if m:
            if name is not None:
                out.setdefault(name, "\n".join(body))
            name, indent, body = m.group(2).strip("'\""), len(m.group(1)), []
        elif name is not None:
            if line.strip() and len(line) - len(line.lstrip()) < indent + 2 and not line.lstrip().startswith("#"):
                out.setdefault(name, "\n".join(body))
                name = None
            else:
                body.append(line)
    if name is not None:
        out.setdefault(name, "\n".join(body))
    return out


def check(root):
    root = Path(root)
    with open(root / "usr/share/mios/mios.toml", "rb") as f:
        cfg = tomllib.load(f)["ci"]["parity"]
    gate = cfg["steps"]
    problems = []
    for label in ("github", "forgejo"):
        path = root / cfg[label]
        if not path.is_file():
            problems.append(f"{cfg[label]}: workflow missing")
            continue
        have = steps(path.read_text(encoding="utf-8"))
        for step, marker in gate.items():
            if step not in have:
                problems.append(f"{cfg[label]}: gate step missing: {step}")
            elif marker not in have[step]:
                problems.append(f"{cfg[label]}: gate step '{step}' no longer runs '{marker}'")
    return problems


if __name__ == "__main__":
    bad = check(sys.argv[1] if len(sys.argv) > 1 else ".")
    print("\n".join(bad))
    sys.exit(1 if bad else 0)

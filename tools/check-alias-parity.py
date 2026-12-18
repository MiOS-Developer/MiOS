#!/usr/bin/env python3
# AI-hint: alias-derivation parity -- mios_toml.get_aliases vs the alias column of names.generated.txt.
# AI-related: usr/lib/mios/mios_toml.py, tools/native/mios-gen/src/lib.rs, usr/share/mios/names.generated.txt
"""check_alias_derivation_parity (task_2071).

The registry is projected from the Rust `get_aliases`; `mios_toml.get_aliases`
is its Python twin. For every dotted path in the walked SSOT the two must emit
the identical alias set, and the registry must carry it. Exit 1, naming each
path and both sets, on any disagreement.

usage: check-alias-parity.py [ROOT]    (default: this file's repository)
"""
import sys
import tomllib
from pathlib import Path

root = Path(sys.argv[1]) if len(sys.argv) > 1 else Path(__file__).resolve().parent.parent
sys.path.insert(0, str(root / "usr" / "lib" / "mios"))
import mios_toml  # noqa: E402

data = tomllib.loads((root / "usr/share/mios/mios.toml").read_text(encoding="utf-8"))
registry = {}
for line in (root / "usr/share/mios/names.generated.txt").read_text(encoding="utf-8").splitlines():
    cols = line.split("  ")
    if len(cols) >= 2:
        registry[cols[0]] = set(cols[2].split(",")) if len(cols) > 2 and cols[2] else set()

bad = []
for path, _ in mios_toml.walk(data):
    want = {a for a in mios_toml.get_aliases(path) if a != mios_toml.canonical_name(path)}
    if path not in registry:
        bad.append(f"{path}: absent from names.generated.txt (python aliases: {sorted(want)})")
    elif registry[path] != want:
        bad.append(f"{path}: registry {sorted(registry[path])} != python get_aliases {sorted(want)}")
if bad:
    print(f"alias-derivation parity: {len(bad)} path(s) disagree", file=sys.stderr)
    for b in bad[:40]:
        print("  " + b, file=sys.stderr)
    sys.exit(1)
print(f"alias derivation parity verified over {len(registry)} registry paths")

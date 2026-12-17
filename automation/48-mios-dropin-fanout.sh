#!/usr/bin/env bash
# MIOS_APPLY_CLASS=universal
# AI-hint: systemd capability drop-in fan-out script (WS-BLADE).
# AI-related: usr/share/mios/dropins/, usr/share/mios/mios.toml, /usr/lib/systemd/system/, /usr/lib/systemd/user/
set -euo pipefail
# shellcheck source=/dev/null
for _mlog in "$(dirname "${BASH_SOURCE[0]}")/../usr/lib/mios/log.sh" /usr/lib/mios/log.sh; do [ -r "$_mlog" ] && . "$_mlog" && break; done

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"

python3 - <<'EOF' "$ROOT"
import os
import sys
import shutil

try:
    import tomllib
except ModuleNotFoundError:
    import tomli as tomllib

root = sys.argv[1]
toml_path = os.path.join(root, "usr/share/mios/mios.toml")
dropins_dir = os.path.join(root, "usr/share/mios/dropins")
systemd_dir = os.path.join(root, "usr/lib/systemd/system")
user_dir = os.path.join(root, "usr/lib/systemd/user")

if not os.path.isfile(toml_path):
    print(f"WARN: mios.toml not found at {toml_path}, skipping fanout.")
    sys.exit(0)

with open(toml_path, "rb") as f:
    d = tomllib.load(f)

blade = d.get("blade") or {}
requires = blade.get("requires") or {}
any_of = blade.get("any_of") or {}
# [quadlets.scope].user Quadlets run under each login user's systemd: their
# drop-ins belong in the user unit directory, where a system-directory copy is
# never read (mios-sunshine ran ungated on every host that way).
user_scope = set(((d.get("quadlets") or {}).get("scope") or {}).get("user") or [])

def is_service_enabled(d, service_name):
    svc = service_name
    if svc.endswith(".service"):
        svc = svc[:-8]
    containers = d.get("containers") or {}
    if svc in containers:
        cfg = containers[svc]
        if isinstance(cfg, dict) and cfg.get("enable") is False:
            return False
    services = d.get("services") or {}
    if svc in services:
        cfg = services[svc]
        if isinstance(cfg, dict) and cfg.get("enable") is False:
            return False
    short_svc = svc[5:] if svc.startswith("mios-") else svc
    if short_svc in containers:
        cfg = containers[short_svc]
        if isinstance(cfg, dict) and cfg.get("enable") is False:
            return False
    if short_svc in services:
        cfg = services[short_svc]
        if isinstance(cfg, dict) and cfg.get("enable") is False:
            return False
    return True

for service, caps in requires.items():
    if not is_service_enabled(d, service):
        print(f"[dropin-fanout] Skipping disabled service {service}")
        continue
    if isinstance(caps, str):
        caps = [caps]

    svc_name = service if service.endswith((".service", ".socket", ".timer", ".path", ".target")) else f"{service}.service"
    unit_dir = user_dir if service in user_scope else systemd_dir

    for cap in caps:
        cap = str(cap).strip()
        if not cap:
            continue

        src = os.path.join(dropins_dir, f"blade-{cap}.conf")
        if not os.path.isfile(src):
            print(f"ERROR: capability drop-in not found at {src} for service {svc_name}")
            sys.exit(1)

        dst_dir = os.path.join(unit_dir, f"{svc_name}.d")
        os.makedirs(dst_dir, exist_ok=True)
        dst = os.path.join(dst_dir, f"50-blade-{cap}.conf")
        shutil.copy2(src, dst)
        print(f"[dropin-fanout] Mapped {src} -> {dst}")

# [blade.any_of]: ONE generated per-unit drop-in (OR of `|` conditions).
for service, caps in any_of.items():
    if not is_service_enabled(d, service):
        print(f"[dropin-fanout] Skipping disabled service {service}")
        continue
    svc_name = service if service.endswith((".service", ".socket", ".timer", ".path", ".target")) else f"{service}.service"
    unit_dir = user_dir if service in user_scope else systemd_dir
    src = os.path.join(dropins_dir, f"blade-any-{service}.conf")
    if not os.path.isfile(src):
        print(f"ERROR: any-of drop-in not found at {src} for service {svc_name}")
        sys.exit(1)
    dst_dir = os.path.join(unit_dir, f"{svc_name}.d")
    os.makedirs(dst_dir, exist_ok=True)
    dst = os.path.join(dst_dir, "50-blade-any.conf")
    shutil.copy2(src, dst)
    print(f"[dropin-fanout] Mapped {src} -> {dst}")
EOF

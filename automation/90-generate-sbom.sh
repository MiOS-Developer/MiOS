#!/bin/bash
# MIOS_APPLY_CLASS=bake-only
# AI-hint: Runs Syft to generate CycloneDX + SPDX SBOM manifests into ${MIOS_USR_DIR}/artifacts/sbom.
# AI-doc: usr/share/doc/mios/manual/automation.md
set -uo pipefail   # deliberately NOT -e

# shellcheck source=/dev/null
for _mlog in "$(dirname "${BASH_SOURCE[0]}")/../usr/lib/mios/log.sh" /usr/lib/mios/log.sh; do [ -r "$_mlog" ] && . "$_mlog" && break; done

source "$(dirname "$0")/lib/packages.sh" 2>/dev/null || true
source "$(dirname "$0")/lib/common.sh"   2>/dev/null || true

mios_log "SBOM generation"

# MIOS_USR_DIR may be unset in some build contexts -> default it (was an unbound
ARTIFACT_DIR="${MIOS_USR_DIR:-/usr/share/mios}/artifacts/sbom"
if ! mkdir -p "$ARTIFACT_DIR"; then
    mios_warn "Cannot create $ARTIFACT_DIR"
    exit 0
fi

# Python third-party surface (task_1712): freeze the resolved agent venv into a
# pinned constraints.lock + CycloneDX component list. Resolved at build, never
# hand-pinned in the SSOT. Runs before syft so a missing syft cannot skip it.
# MIOS_SBOM_PY_FREEZE_FILE substitutes a prepared `pip freeze` for the venv.
_sbom_python_lock() {
    local toml="${MIOS_TOML:-}" v="${MIOS_VERSION_OVERRIDE:-}"
    [ -n "$toml" ] || toml="$(_resolve_mios_toml 2>/dev/null || true)"
    [ -n "$v" ] || v="$(cat /ctx/VERSION 2>/dev/null || echo unknown)"
    python3 -I - "$toml" "$ARTIFACT_DIR" "$v" <<'PY'
import hashlib, json, pathlib, subprocess, sys, os, re
try:
    import tomllib
except ImportError:
    sys.exit("tomllib unavailable")
toml, out, ver = sys.argv[1], pathlib.Path(sys.argv[2]), sys.argv[3]
cfg = {}
if toml and os.path.isfile(toml):
    cfg = tomllib.loads(pathlib.Path(toml).read_text()).get("sbom", {}).get("python", {})
venv = cfg.get("venv", "/usr/lib/mios/agents/.venv")
lock_name = cfg.get("lock_name", "constraints.lock")
comp_name = cfg.get("components_name", "python-components.cyclonedx.json")
fz = os.environ.get("MIOS_SBOM_PY_FREEZE_FILE")
if fz:
    raw = pathlib.Path(fz).read_text()
else:
    py = pathlib.Path(venv) / "bin" / "python3"
    if not py.is_file():
        print(f"no agent venv at {venv}; python lock skipped"); sys.exit(0)
    raw = subprocess.run([str(py), "-m", "pip", "freeze", "--all", "--exclude-editable"],
                         capture_output=True, text=True, check=True).stdout
pins = sorted({l.strip() for l in raw.splitlines() if re.fullmatch(r"[A-Za-z0-9_.\-]+==[^\s=;]+", l.strip())},
              key=str.lower)
if not pins:
    sys.exit("python lock: venv resolved zero pinned packages")
body = "# Generated at build by automation/90-generate-sbom.sh; do not edit.\n" + "\n".join(pins) + "\n"
digest = hashlib.sha256(body.encode()).hexdigest()
(out / lock_name).write_text(body)
comps = []
for p in pins:
    n, v = p.split("==", 1)
    comps.append({"type": "library", "name": n, "version": v,
                  "purl": f"pkg:pypi/{n.lower().replace('_', '-')}@{v}"})
(out / comp_name).write_text(json.dumps({
    "bomFormat": "CycloneDX", "specVersion": "1.5", "version": 1,
    "metadata": {"component": {"type": "application", "name": "mios", "version": ver},
                 "properties": [{"name": "mios:constraints.lock.sha256", "value": digest}]},
    "components": comps}, indent=2) + "\n")
print(f"python lock: {len(pins)} pins, sha256 {digest}")
PY
}
_sbom_python_lock || mios_warn "Python constraints.lock generation failed"
[ "${MIOS_SBOM_PY_ONLY:-0}" = 1 ] && exit 0

if ! command -v syft &>/dev/null; then
    # Fedora ships no syft RPM, so the upstream installer is the only route. Given
    # no version it installs the latest release: nothing here is pinned.
    mios_log "Syft not found; official install (latest release)"
    curl -sSfL --retry 5 --retry-delay 3 --retry-all-errors --connect-timeout 20 https://raw.githubusercontent.com/anchore/syft/main/install.sh 2>/dev/null \
        | sh -s -- -b /usr/local/bin >/dev/null 2>&1 || true
fi
if ! command -v syft &>/dev/null; then
    mios_warn "Syft unavailable"
    exit 0
fi

VERSION="$(cat /ctx/VERSION 2>/dev/null || true)"
if [ -z "$VERSION" ]; then
    VERSION="$(grep -m1 -E '^[[:space:]]*mios_version' "${MIOS_TOML:-/ctx/usr/share/mios/mios.toml}" 2>/dev/null \
        | sed -E 's/[^"]*"([^"]*)".*/\1/' 2>/dev/null || true)"
fi
VERSION="${VERSION:-unknown}"

mios_log "Scanning root filesystem with syft"

# One scan, every format: a scan of / takes ~12 min of bake. 92-export-sbom.sh
# exports the SPDX JSON cache below rather than rescanning, and
# 91-strip-build-toolchain.sh deletes that cache when it changes the tree.
SBOM_SCAN_CACHE=/tmp/mios-sbom-scan.spdx.json
rm -f "$SBOM_SCAN_CACHE"
syft scan dir:/ --source-name mios --source-version "${VERSION}" \
    --output "cyclonedx-json=${ARTIFACT_DIR}/mios-sbom-${VERSION}.cyclonedx.json" \
    --output "spdx-tag-value=${ARTIFACT_DIR}/mios-sbom-${VERSION}.spdx.txt" \
    --output "spdx-json=${SBOM_SCAN_CACHE}" \
    --exclude "./ctx/**" --exclude "./var/cache/**" \
    || { rm -f "$SBOM_SCAN_CACHE"; mios_warn "SBOM generation failed"; }

mios_log "SBOM artifacts in ${ARTIFACT_DIR}:"
ls -lh "$ARTIFACT_DIR" 2>/dev/null || true

mios_ok "Done"
exit 0

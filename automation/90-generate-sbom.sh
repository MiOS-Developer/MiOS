#!/bin/bash
# MIOS_APPLY_CLASS=bake-only
# AI-hint: Runs Syft to generate CycloneDX + SPDX SBOM manifests into ${MIOS_USR_DIR}/artifacts/sbom.
# AI-doc: usr/share/doc/mios/manual/automation.md
# Also used to attest a completed Full layer without replaying the Core phase.
mios_scan_image_sbom() {
    local ARTIFACT_DIR="$1" VERSION="$2" SBOM_SCAN_CACHE="$3"
    syft scan dir:/ --source-name mios --source-version "${VERSION}" \
        --output "cyclonedx-json=${ARTIFACT_DIR}/mios-sbom-${VERSION}.cyclonedx.json" \
        --output "spdx-tag-value=${ARTIFACT_DIR}/mios-sbom-${VERSION}.spdx.txt" \
        --output "spdx-json=${SBOM_SCAN_CACHE}" \
        --exclude "./ctx/**" --exclude "./var/cache/**"
}

[[ "${BASH_SOURCE[0]}" == "$0" ]] || return 0
set -uo pipefail   # deliberately NOT -e

# shellcheck source=/dev/null
for _mlog in "$(dirname "${BASH_SOURCE[0]}")/../usr/lib/mios/log.sh" /usr/lib/mios/log.sh; do [ -r "$_mlog" ] && . "$_mlog" && break; done

source "$(dirname "$0")/lib/packages.sh" 2>/dev/null || true
source "$(dirname "$0")/lib/common.sh"   2>/dev/null || true

mios_log "SBOM generation"

# MIOS_USR_DIR may be unset in some build contexts -> default it (was an unbound
ARTIFACT_DIR="${MIOS_SHARE_DIR:-/usr/share/mios}/artifacts/sbom"
if ! mkdir -p "$ARTIFACT_DIR"; then
    mios_warn "Cannot create $ARTIFACT_DIR"
    [ "${MIOS_SBOM_ASSERT:-0}" = 1 ] && exit 1
    exit 0
fi

# Publish gate (task_2155): MIOS_SBOM_ASSERT=1 is a verify-only mode, run by the
# PUBLISH-guarded postcheck/CI step against the finished image. It fails closed
# (exit 1) when a required SBOM or TSV is missing or empty; the bake path below
# stays degrade-open. Required names come from [sbom.publish_gate] in mios.toml.
_sbom_publish_gate() {
    local toml="${MIOS_TOML:-}"
    [ -n "$toml" ] || toml="$(_resolve_mios_toml 2>/dev/null || true)"
    python3 -I - "$toml" "$ARTIFACT_DIR" <<'PY'
import glob, json, os, pathlib, sys
try:
    import tomllib
except ImportError:
    sys.exit("publish gate: tomllib unavailable")
toml, art = sys.argv[1], sys.argv[2]
cfg = {}
if toml and os.path.isfile(toml):
    cfg = tomllib.loads(pathlib.Path(toml).read_text()).get("sbom", {}).get("publish_gate", {})
cdx = cfg.get("cyclonedx_glob", "mios-sbom-*.cyclonedx.json")
spdx = cfg.get("spdx_glob", "mios-sbom-*.spdx.txt")
tsvs = cfg.get("tsvs", ["binaries.tsv", "bound-images.tsv", "models.tsv"])
bad = []
def pick(g):
    m = sorted(glob.glob(os.path.join(art, g)))
    return m[-1] if m else None
f = pick(cdx)
if not f:
    bad.append(f"missing CycloneDX SBOM ({cdx})")
else:
    try:
        d = json.load(open(f))
        if d.get("bomFormat") != "CycloneDX" or not d.get("components"):
            bad.append(f"CycloneDX SBOM has no components: {os.path.basename(f)}")
    except Exception as e:
        bad.append(f"CycloneDX SBOM unreadable: {os.path.basename(f)}: {e}")
f = pick(spdx)
if not f:
    bad.append(f"missing SPDX SBOM ({spdx})")
elif "SPDXVersion" not in open(f, errors="replace").read():
    bad.append(f"SPDX SBOM empty or malformed: {os.path.basename(f)}")
for t in tsvs:
    p = os.path.join(art, t)
    if not os.path.isfile(p) or not any(l.strip() for l in open(p, errors="replace")):
        bad.append(f"missing or empty {t}")
for b in bad:
    print(f"SBOM PUBLISH GATE FAIL: {b}", file=sys.stderr)
if bad:
    sys.exit(1)
print(f"SBOM publish gate: ok ({art})")
PY
}
if [ "${MIOS_SBOM_ASSERT:-0}" = 1 ]; then
    _sbom_publish_gate
    exit $?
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

# Extend build-time provenance beyond images (task_3194): deterministic RPM
# package version-hash ledger + model checksum digest.
_sbom_rpm_provenance() {
    command -v rpm >/dev/null 2>&1 || return 0
    local out="${ARTIFACT_DIR}/rpm-packages.tsv" tmp
    tmp="$(mktemp "${ARTIFACT_DIR}/.rpm-packages.tsv.XXXXXX")" || return 1
    if ! rpm -qa --qf '%{NAME}\t%{EVR}\t%{ARCH}\t%{SIGMD5}\n' | LC_ALL=C sort > "$tmp"; then
        rm -f -- "$tmp"
        return 1
    fi
    if [[ ! -s "$tmp" ]]; then
        rm -f -- "$tmp"
        return 1
    fi
    mv -f -- "$tmp" "$out"
    sha256sum "$out" | awk '{print $1}' > "${out}.sha256"
    mios_log "RPM provenance: $(wc -l < "$out") packages (sha256 $(cat "${out}.sha256"))"
}

_sbom_model_provenance() {
    local models="${ARTIFACT_DIR}/models.tsv"
    [[ -f "$models" && -s "$models" ]] || return 0
    if awk -F'\t' 'NF >= 5 && $5 !~ /^[0-9a-fA-F]{64}$/ { found=1 } END { exit(found ? 0 : 1) }' "$models"; then
        mios_warn "Model provenance: ${models} contains non-sha256 digest entries"
    fi
    sha256sum "$models" | awk '{print $1}' > "${models}.sha256"
    mios_log "Model provenance: $(wc -l < "$models") entries (sha256 $(cat "${models}.sha256"))"
}

_sbom_rpm_provenance || mios_warn "RPM package provenance ledger generation failed"
_sbom_model_provenance || mios_warn "Model provenance digest generation failed"

if ! command -v syft &>/dev/null; then
    # Fedora ships no syft RPM. Install the newest release from the upstream tarball,
    # proven by that release's own checksums file ([security.toolchain.syft]); no
    # installer script is ever piped to a shell. Failure here is non-fatal (SBOM skipped).
    mios_log "Syft not found; checksum-verified release install"
    _here_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
    _toml_get="${MIOS_TOML_GET:-$_here_root/usr/libexec/mios/mios-toml-get}"
    _tc() { MIOS_TOML_ROOT="$_here_root" "$_toml_get" --vendor security.toolchain.syft "$1" "" 2>/dev/null; }
    (
        # Run under `||` below, so set -e is inert in here: every step is chained with `|| exit`.
        # shellcheck source=automation/lib/upstream-latest.sh
        source "$(dirname "$0")/lib/upstream-latest.sh" || exit 1
        url="$(_tc release_url)"; re="$(_tc tag_re)"; asset="$(_tc asset)"; sums="$(_tc checksums)"
        [[ -n "$url" && -n "$re" && -n "$asset" && -n "$sums" ]] || { mios_err "SSOT [security.toolchain.syft] incomplete"; exit 1; }
        case "$(uname -m)" in x86_64) arch=amd64 ;; aarch64) arch=arm64 ;; *) exit 1 ;; esac
        tag="$(mios_latest_git_tag_matching "${url%/releases/download*}.git" "$re")" || exit 1
        asset="${asset//\{arch\}/$arch}"; asset="${asset//\{tag\}/$tag}"; asset="${asset//\{bare\}/${tag#v}}"
        sums="${sums//\{tag\}/$tag}"; sums="${sums//\{bare\}/${tag#v}}"
        tmp="$(mktemp -d)" || exit 1; trap 'rm -rf -- "$tmp"' EXIT
        scurl -fsSL "${url}/${tag}/${sums}" -o "$tmp/sums" || exit 1
        sha="$(mios_sha256_from_sums "$tmp/sums" "$asset")" || exit 1
        mios_fetch_verified "${url}/${tag}/${asset}" "$tmp/$asset" "$sha" "syft ${tag}" || exit $?
        tar -xzf "$tmp/$asset" -C "$tmp" syft || exit 1
        install -D -m 0755 "$tmp/syft" /usr/local/bin/syft || exit 1
        mios_record_resolved syft "$tag" "https://github.com/anchore/syft/releases/tag/${tag}" "$sha"
    ) || { _rc=$?; [ "$_rc" -eq 3 ] && exit 3; mios_warn "Syft install failed (fetch error)"; }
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
mios_scan_image_sbom "$ARTIFACT_DIR" "$VERSION" "$SBOM_SCAN_CACHE" \
    || { rm -f "$SBOM_SCAN_CACHE"; mios_warn "SBOM generation failed"; }

mios_log "SBOM artifacts in ${ARTIFACT_DIR}:"
ls -lh "$ARTIFACT_DIR" 2>/dev/null || true

mios_ok "Done"
exit 0

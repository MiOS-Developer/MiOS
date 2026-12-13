#!/usr/bin/env bash
# AI-hint: bash Runs the 99-postcheck kargs.d gate against fixture roots: the shipped kargs.d passes; a missing dir, an empty dir, malformed TOML, a non-string kargs array and a btrfs-only rootflags=discard=async on a non-btrfs SSOT root each fail.
# AI-doc: usr/share/doc/mios/manual/tests.md
set -euo pipefail

_self_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "$_self_dir/.." && pwd)"
PC="$ROOT/automation/99-postcheck.sh"
KARGS_SRC="$ROOT/usr/lib/bootc/kargs.d"

log() { printf '[test-postcheck-kargs] %s\n' "$*"; }
die() { printf '[test-postcheck-kargs] ERROR: %s\n' "$*" >&2; exit 1; }

[ -r "$PC" ] || die "missing $PC"
[ -d "$KARGS_SRC" ] || die "missing $KARGS_SRC"
command -v python3 >/dev/null 2>&1 || die "python3 required"
# Sourcing a postcheck without the guard would run the whole image gate
# (sysusers, sshd probes) on this host, so refuse before sourcing.
grep -q '^mios_postcheck_kargs()' "$PC" || die "99-postcheck.sh defines no mios_postcheck_kargs()"
grep -q '^mios_postcheck_expired_password()' "$PC" || die "99-postcheck.sh defines no mios_postcheck_expired_password()"
grep -q '^\[\[ "${BASH_SOURCE\[0\]}" == "$0" \]\] || return 0' "$PC" \
    || die "99-postcheck.sh has no source guard"

fix="$(mktemp -d)"
trap 'rm -rf "$fix"' EXIT

# 0 when the gate passes on root $1, 1 when it dies.
# shellcheck source=/dev/null
gate() { ( source "$PC" && mios_postcheck_kargs "$1" ) >"$fix/out" 2>&1; }

log "Case 1: the shipped usr/lib/bootc/kargs.d passes"
mkdir -p "$fix/good/usr/lib/bootc"
cp -r "$KARGS_SRC" "$fix/good/usr/lib/bootc/kargs.d"
gate "$fix/good" || { cat "$fix/out" >&2; die "case 1: shipped kargs.d was rejected"; }

log "Case 2: a missing kargs.d fails"
mkdir -p "$fix/missing/usr/lib/bootc"
if gate "$fix/missing"; then die "case 2: missing kargs.d passed"; fi

log "Case 3: an empty kargs.d fails"
mkdir -p "$fix/empty/usr/lib/bootc/kargs.d"
if gate "$fix/empty"; then die "case 3: empty kargs.d passed"; fi

log "Case 4: a malformed TOML file fails"
mkdir -p "$fix/bad/usr/lib/bootc"
cp -r "$KARGS_SRC" "$fix/bad/usr/lib/bootc/kargs.d"
printf 'kargs = ["iommu=pt"\n' > "$fix/bad/usr/lib/bootc/kargs.d/99-broken.toml"
if gate "$fix/bad"; then die "case 4: malformed TOML passed"; fi
grep -q '99-broken.toml' "$fix/out" || { cat "$fix/out" >&2; die "case 4: failure does not name the file"; }

log "Case 5: a kargs value that is not an array of strings fails"
mkdir -p "$fix/type/usr/lib/bootc/kargs.d"
printf 'kargs = ["iommu=pt", 3]\n' > "$fix/type/usr/lib/bootc/kargs.d/10-type.toml"
if gate "$fix/type"; then die "case 5: non-string karg passed"; fi
printf 'match-architectures = ["x86_64"]\n' > "$fix/type/usr/lib/bootc/kargs.d/10-type.toml"
if gate "$fix/type"; then die "case 5: file without kargs passed"; fi

log "Case 5b: the shipped kargs.d with the shipped SSOT carries no btrfs-only rootflags"
mkdir -p "$fix/ship/usr/lib/bootc" "$fix/ship/usr/share/mios"
cp -r "$KARGS_SRC" "$fix/ship/usr/lib/bootc/kargs.d"
cp "$ROOT/usr/share/mios/mios.toml" "$fix/ship/usr/share/mios/mios.toml"
gate "$fix/ship" || { cat "$fix/out" >&2; die "case 5b: shipped kargs.d rejected against the shipped SSOT"; }

log "Case 5c: rootflags=discard=async fails unless the SSOT root_fs_type is btrfs"
mkdir -p "$fix/discard/usr/lib/bootc" "$fix/discard/usr/share/mios"
cp -r "$KARGS_SRC" "$fix/discard/usr/lib/bootc/kargs.d"
printf '[bootc_install]\nroot_fs_type = "xfs"\n' > "$fix/discard/usr/share/mios/mios.toml"
printf 'kargs = ["rootflags=discard=async,noatime"]\n' > "$fix/discard/usr/lib/bootc/kargs.d/15-rootflags.toml"
if gate "$fix/discard"; then die "case 5c: rootflags=discard=async passed on an xfs root"; fi
grep -q '15-rootflags.toml: rootflags=discard=async,noatime carries btrfs-only discard=async' "$fix/out" \
    || { cat "$fix/out" >&2; die "case 5c: failure does not name the discard=async karg"; }
rm -f "$fix/discard/usr/share/mios/mios.toml"
if gate "$fix/discard"; then die "case 5c: rootflags=discard=async passed with no SSOT root_fs_type"; fi
printf '[bootc_install]\nroot_fs_type = "btrfs"\n' > "$fix/discard/usr/share/mios/mios.toml"
gate "$fix/discard" || { cat "$fix/out" >&2; die "case 5c: discard=async rejected on a btrfs root"; }

log "Case 6: a locked owner login ('!*', no password baked) passes"
mkdir -p "$fix/good_pw/etc"
printf 'mios:!*:20799:0:99999:7:::\n' > "$fix/good_pw/etc/shadow"
# shellcheck source=/dev/null
( source "$PC" && mios_postcheck_expired_password "$fix/good_pw" ) >"$fix/out_pw" 2>&1 || { cat "$fix/out_pw" >&2; die "case 6: locked owner login was rejected"; }

log "Case 7: a baked password fails, expired (lastchg = 0) or not, and so does a locked one that keeps its hash"
mkdir -p "$fix/bad_pw/etc"
for row in 'mios:$6$fakehash:0:0:99999:7:::' 'mios:$6$fakehash:19800:0:99999:7:::' 'mios:!$6$fakehash:0:0:99999:7:::' 'mios::0:0:99999:7:::'; do
    printf '%s\n' "$row" > "$fix/bad_pw/etc/shadow"
    # shellcheck source=/dev/null
    if ( source "$PC" && mios_postcheck_expired_password "$fix/bad_pw" ) >"$fix/out_pw" 2>&1; then
        die "case 7: baked or empty password passed: $row"
    fi
    grep -q 'baked password' "$fix/out_pw" || { cat "$fix/out_pw" >&2; die "case 7: failure does not name the baked password"; }
done

log "Case 8: shipped kargs.d and usr/lib/kernel/cmdline carry conflict-free lockdown=integrity and iommu=pt"
CMDLINE_SRC="$ROOT/usr/lib/kernel/cmdline"
[ -r "$CMDLINE_SRC" ] || die "missing $CMDLINE_SRC"
python3 - "$KARGS_SRC" "$CMDLINE_SRC" << 'PYEOF'
import pathlib, sys, tomllib

kargs_dir = pathlib.Path(sys.argv[1])
cmdline_path = pathlib.Path(sys.argv[2])

toml_tokens = []
for p in sorted(kargs_dir.glob("*.toml")):
    data = tomllib.loads(p.read_text(encoding="utf-8"))
    toml_tokens.extend(data.get("kargs") or [])

for label, toks in (
    ("kargs.d/*.toml", toml_tokens),
    ("usr/lib/kernel/cmdline", cmdline_path.read_text(encoding="utf-8").split()),
):
    lockdowns = [t for t in toks if t.startswith("lockdown=")]
    if lockdowns != ["lockdown=integrity"]:
        raise SystemExit(f"{label}: expected single ['lockdown=integrity'], got {lockdowns}")
    if "lockdown=confidentiality" in toks:
        raise SystemExit(f"{label}: forbidden lockdown=confidentiality present")
    iommu_modes = [t for t in toks if t.startswith("iommu=")]
    if not iommu_modes or set(iommu_modes) != {"iommu=pt"}:
        raise SystemExit(f"{label}: expected only iommu=pt, got {iommu_modes}")
    for bad in ("iommu=force", "iommu.passthrough=0", "iommu.strict=1"):
        if bad in toks:
            raise SystemExit(f"{label}: forbidden conflicting IOMMU token {bad}")
PYEOF

log "PASS"

#!/usr/bin/env bash
# AI-hint: bash Runs the 99-postcheck kargs.d gate against fixture roots: the shipped kargs.d passes; a missing dir, an empty dir, malformed TOML, a non-string kargs array and a btrfs-only rootflags=discard=async on a non-btrfs SSOT root each fail. Also the owner-login gate: a locked login passes, a baked password fails, the account is the layered SSOT's, and an unreadable SSOT fails closed.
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

# The programs the gates start: this checkout's, or the ones on PATH.
if [ -z "${MIOS_MIOSD_BIN:-}" ]; then
    (cd "$ROOT/src/mios-rs" && cargo build -q -p miosd) || die "cannot build miosd"
    MIOS_MIOSD_BIN="$ROOT/src/mios-rs/target/debug/miosd"
fi
for MIOS_TOML_GET in "${MIOS_NATIVE_BIN_DIR:-}/mios-toml-get" \
    "$ROOT"/tools/native/target/{,x86_64-unknown-linux-musl/,aarch64-unknown-linux-musl/}{release,debug}/mios-toml-get \
    "$(type -P mios-toml-get || true)"; do
    [ ! -x "$MIOS_TOML_GET" ] || break
done
export MIOS_MIOSD_BIN MIOS_TOML_GET
"$MIOS_TOML_GET" --from - --value . <<<'{}' >/dev/null || die "no native mios-toml-get: cargo build -p mios-toml-get in tools/native"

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

# The owner gate on root $1 with no account input of the caller's and no user tier of this host:
# the account comes from the fixture's own layered SSOT. 0 when it passes, 1 when it dies.
# shellcheck source=/dev/null
pwgate() {
    ( unset MIOS_IDENTITY_USERNAME MIOS_USER MIOS_DEFAULT_USER MIOS_TOML MIOS_TOML_ROOT MIOS_VENDOR_TOML MIOS_VENDOR_TOML_D MIOS_HOST_TOML MIOS_HOST_TOML_D MIOS_USER_TOML_D
      export MIOS_USER_TOML="$fix/no-user-tier/mios.toml"
      for _kv in "$@"; do export "${_kv?}"; done
      source "$PC" && mios_postcheck_expired_password "$pw_root" ) >"$fix/out_pw" 2>&1
}
# The account name is the SSOT's; the second one is derived from it for the overlay cases.
OWNER="$(python3 -c 'import sys, tomllib; print(tomllib.load(open(sys.argv[1], "rb"))["identity"]["username"])' "$ROOT/usr/share/mios/mios.toml")"
[ -n "$OWNER" ] || die "the vendor SSOT names no [identity].username"
OTHER="${OWNER}2"
pwroot() { # a fixture root $1 carrying the shipped vendor SSOT
    mkdir -p "$fix/$1/etc" "$fix/$1/usr/share/mios"
    cp "$ROOT/usr/share/mios/mios.toml" "$fix/$1/usr/share/mios/mios.toml"
    pw_root="$fix/$1"
}

log "Case 6: a locked owner login ('!*', no password baked) passes"
pwroot good_pw
printf '%s:!*:20799:0:99999:7:::\n' "$OWNER" > "$pw_root/etc/shadow"
pwgate || { cat "$fix/out_pw" >&2; die "case 6: locked owner login was rejected"; }
grep -q "User '${OWNER}' in .* is locked" "$fix/out_pw" || { cat "$fix/out_pw" >&2; die "case 6: the gate did not check the SSOT account"; }

log "Case 7: a baked password fails, expired (lastchg = 0) or not, and so does a locked one that keeps its hash"
pwroot bad_pw
for rest in '$6$fakehash:0:0:99999:7:::' '$6$fakehash:19800:0:99999:7:::' '!$6$fakehash:0:0:99999:7:::' ':0:0:99999:7:::'; do
    printf '%s:%s\n' "$OWNER" "$rest" > "$pw_root/etc/shadow"
    if pwgate; then die "case 7: baked or empty password passed: $rest"; fi
    grep -q "User '${OWNER}' .* baked password" "$fix/out_pw" || { cat "$fix/out_pw" >&2; die "case 7: failure does not name the account and the baked password"; }
done

log "Case 7b: an overlay [identity].username is the account checked, not the vendor one"
pwroot overlay_pw
mkdir -p "$pw_root/etc/mios"
printf '[identity]\nusername = "%s"\n' "$OTHER" > "$pw_root/etc/mios/mios.toml"
printf '%s:!*:20799:0:99999:7:::\n%s:$6$fakehash:19800:0:99999:7:::\n' "$OWNER" "$OTHER" > "$pw_root/etc/shadow"
if pwgate; then cat "$fix/out_pw" >&2; die "case 7b: the host-tier account's baked password passed (the vendor account was checked)"; fi
grep -q "User '${OTHER}' .* baked password" "$fix/out_pw" || { cat "$fix/out_pw" >&2; die "case 7b: failure does not name the overlay account"; }
printf '%s:$6$fakehash:19800:0:99999:7:::\n%s:!*:20799:0:99999:7:::\n' "$OWNER" "$OTHER" > "$pw_root/etc/shadow"
pwgate || { cat "$fix/out_pw" >&2; die "case 7b: the locked overlay account was rejected"; }
grep -q "User '${OTHER}' in .* is locked" "$fix/out_pw" || { cat "$fix/out_pw" >&2; die "case 7b: the gate did not check the overlay account"; }
# The caller's build input outranks the SSOT, as in automation/11-user.sh.
if pwgate MIOS_IDENTITY_USERNAME="$OWNER"; then die "case 7b: the build-input account's baked password passed"; fi
grep -q "User '${OWNER}' .* baked password" "$fix/out_pw" || { cat "$fix/out_pw" >&2; die "case 7b: failure does not name the build-input account"; }

log "Case 7c: an SSOT that is missing, does not parse or names no account fails, naming the file (no literal fallback)"
pwroot nossot_pw
# Rows that a fallback name would wave through: every account here is locked.
printf '%s:!*:20799:0:99999:7:::\nmios:!*:20799:0:99999:7:::\n' "$OWNER" > "$pw_root/etc/shadow"
rm -f "$pw_root/usr/share/mios/mios.toml"
if pwgate; then cat "$fix/out_pw" >&2; die "case 7c: the gate passed with no SSOT (a literal account name was used)"; fi
grep -q "SSOT $pw_root/usr/share/mios/mios.toml is missing or unreadable" "$fix/out_pw" || { cat "$fix/out_pw" >&2; die "case 7c: failure does not name the missing SSOT"; }
printf 'not toml [[[\n' > "$pw_root/usr/share/mios/mios.toml"
if pwgate; then cat "$fix/out_pw" >&2; die "case 7c: the gate passed on a vendor SSOT that does not parse"; fi
grep -q "$pw_root/usr/share/mios/mios.toml:.*does not parse as TOML" "$fix/out_pw" || { cat "$fix/out_pw" >&2; die "case 7c: failure does not name the unparsable vendor SSOT"; }
cp "$ROOT/usr/share/mios/mios.toml" "$pw_root/usr/share/mios/mios.toml"
mkdir -p "$pw_root/etc/mios"
printf 'not toml [[[\n' > "$pw_root/etc/mios/mios.toml"
if pwgate; then cat "$fix/out_pw" >&2; die "case 7c: the gate passed on a host overlay that does not parse"; fi
grep -q "$pw_root/etc/mios/mios.toml:.*does not parse as TOML" "$fix/out_pw" || { cat "$fix/out_pw" >&2; die "case 7c: failure does not name the unparsable host overlay"; }
rm -f "$pw_root/etc/mios/mios.toml"
printf '[bootc_install]\nroot_fs_type = "btrfs"\n' > "$pw_root/usr/share/mios/mios.toml"
if pwgate; then cat "$fix/out_pw" >&2; die "case 7c: the gate passed on an SSOT with no [identity].username"; fi
grep -q "identity.username' is missing or empty" "$fix/out_pw" || { cat "$fix/out_pw" >&2; die "case 7c: failure does not name the missing username"; }
printf '[identity]\nusername = true\n' > "$pw_root/usr/share/mios/mios.toml"
if pwgate; then cat "$fix/out_pw" >&2; die "case 7c: the gate passed on a username that is not text"; fi
grep -q 'is not a Linux account name' "$fix/out_pw" || { cat "$fix/out_pw" >&2; die "case 7c: failure does not name the wrong username"; }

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

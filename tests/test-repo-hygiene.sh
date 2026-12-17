#!/usr/bin/env bash
# AI-hint: bash Runs the repository hygiene functions against fixture roots: a purged and pinned root passes; a planted packit COPR repo (by name, by section, by URL), a missing pin, a pin holding the MiOS project version and a pin for another release each fail with a diagnostic naming the defect.
# AI-doc: usr/share/doc/mios/manual/tests.md
set -euo pipefail

_self_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "$_self_dir/.." && pwd)"
LIB="$ROOT/automation/lib/repo-hygiene.sh"

log() { printf '[test-repo-hygiene] %s\n' "$*"; }
die() { printf '[test-repo-hygiene] ERROR: %s\n' "$*" >&2; exit 1; }

[ -r "$LIB" ] || die "missing $LIB"
grep -q 'lib/repo-hygiene.sh' "$ROOT/automation/05-repos.sh" || die "05-repos.sh does not source repo-hygiene.sh"
grep -q 'mios_purge_ephemeral_repos ""' "$ROOT/automation/05-repos.sh" || die "05-repos.sh does not purge packit repos"
grep -q 'mios_pin_releasever ""' "$ROOT/automation/05-repos.sh" || die "05-repos.sh does not pin \$releasever"
grep -q 'mios_check_repo_hygiene ""' "$ROOT/automation/99-postcheck.sh" || die "99-postcheck.sh does not gate repository hygiene"
if find "$ROOT/etc" "$ROOT/usr" -iname '*packit*.repo' 2>/dev/null | grep -q .; then
    die "the source tree ships a packit .repo file"
fi

# shellcheck source=/dev/null
source "$LIB"

fix="$(mktemp -d)"
trap 'rm -rf "$fix"' EXIT

# A root as the base image hands it to the build: Fedora 45 repos, three packit
# leftovers, and MiOS's os-release whose VERSION_ID is the project version.
mkroot() {
    local r="$1"
    mkdir -p "$r/etc/yum.repos.d" "$r/usr/lib"
    printf 'NAME="MiOS"\nID=mios\nVERSION_ID="0.3.0"\nPLATFORM_ID="platform:f45"\n' > "$r/usr/lib/os-release"
    printf '[fedora]\nmetalink=https://mirrors.fedoraproject.org/metalink?repo=fedora-$releasever&arch=$basearch\n' \
        > "$r/etc/yum.repos.d/fedora.repo"
    printf '[copr:copr.fedorainfracloud.org:aleasto:waydroid]\nbaseurl=https://download.copr.fedorainfracloud.org/results/aleasto/waydroid/fedora-$releasever-$basearch/\n' \
        > "$r/etc/yum.repos.d/_copr:copr.fedorainfracloud.org:aleasto:waydroid.repo"
}
plant_by_name()    { printf '[x]\nbaseurl=https://example.invalid/\n' > "$1/etc/yum.repos.d/_copr:copr.fedorainfracloud.org:packit:containers-bootc-1234.repo"; }
plant_by_section() { printf '[copr:copr.fedorainfracloud.org:packit:rpm-software-management-dnf5-99]\nbaseurl=https://example.invalid/\n' > "$1/etc/yum.repos.d/pr-build.repo"; }
plant_by_url()     { printf '[pr]\nbaseurl=https://download.copr.fedorainfracloud.org/results/packit/systemd-systemd-7/fedora-$releasever-$basearch/\n' > "$1/etc/yum.repos.d/pr-url.repo"; }

# 0 when the gate passes on root $1 for base release 45; diagnostics in $fix/out.
gate() { ( mios_check_repo_hygiene "$1" 45 ) >"$fix/out" 2>&1; }
must_fail() {
    local label="$1" root="$2" needle="$3"
    if gate "$root"; then die "$label: passed"; fi
    grep -qF -- "$needle" "$fix/out" || { cat "$fix/out" >&2; die "$label: diagnostic does not name [$needle]"; }
}

log "Case 1: purge removes the three packit repos and keeps the others; pin + gate pass"
r="$fix/good"; mkroot "$r"; plant_by_name "$r"; plant_by_section "$r"; plant_by_url "$r"
[ "$(mios_ephemeral_repo_files "$r" | wc -l)" -eq 3 ] || die "case 1: expected 3 packit repos detected"
mios_purge_ephemeral_repos "$r" >/dev/null
[ -z "$(mios_ephemeral_repo_files "$r")" ] || die "case 1: a packit repo survived the purge"
[ -f "$r/etc/yum.repos.d/fedora.repo" ] || die "case 1: fedora.repo was removed"
[ -f "$r/etc/yum.repos.d/_copr:copr.fedorainfracloud.org:aleasto:waydroid.repo" ] || die "case 1: a non-packit COPR repo was removed"
mios_pin_releasever "$r" 45
[ "$(cat "$r/etc/dnf/vars/releasever")" = 45 ] || die "case 1: pin does not hold 45"
gate "$r" || { cat "$fix/out" >&2; die "case 1: clean root was rejected"; }

log "Case 2: the pin refuses the MiOS project version"
if mios_pin_releasever "$fix/good" "0.3.0" 2>/dev/null; then die "case 2: 0.3.0 was accepted as a release"; fi
[ "$(cat "$fix/good/etc/dnf/vars/releasever")" = 45 ] || die "case 2: a refused pin overwrote the file"

log "Case 3: negative controls -- each restored packit repo fails the gate by path"
for how in name section url; do
    r="$fix/neg-$how"; mkroot "$r"; mios_pin_releasever "$r" 45; "plant_by_$how" "$r"
    planted="$(mios_ephemeral_repo_files "$r")"
    [ -n "$planted" ] || die "case 3 ($how): planted repo not detected"
    must_fail "case 3 ($how)" "$r" "ephemeral packit COPR repo is shipped: $planted"
done

log "Case 4: negative control -- no pin fails"
r="$fix/nopin"; mkroot "$r"
must_fail "case 4" "$r" "etc/dnf/vars/releasever is missing"

log "Case 5: negative control -- a pin holding the project version fails"
r="$fix/projver"; mkroot "$r"; mkdir -p "$r/etc/dnf/vars"; echo "0.3.0" > "$r/etc/dnf/vars/releasever"
must_fail "case 5" "$r" "holds [0.3.0], not a distribution release number"

log "Case 6: negative control -- a pin for another release fails"
r="$fix/stale"; mkroot "$r"; mios_pin_releasever "$r" 44
must_fail "case 6" "$r" "pins 44 but the base release is 45"

log "Case 7: the base release never comes from a rebranded os-release"
r="$fix/osr"; mkroot "$r"
osr_only() { ( rpm() { return 1; }; mios_base_release "$1" ); }
[ -z "$(osr_only "$r")" ] || die "case 7: MiOS os-release yielded a release [$(osr_only "$r")]"
printf 'ID=fedora\nVERSION_ID=45\n' > "$r/usr/lib/os-release"
[ "$(osr_only "$r")" = 45 ] || die "case 7: Fedora os-release did not yield 45"

log "PASS"

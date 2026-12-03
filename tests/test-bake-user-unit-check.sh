#!/usr/bin/env bash
# AI-hint: bash Runs stage 65's strict user-unit gate on clean and live-root source fixtures; package units stay outside the live snapshot while tracked undeclared, drifted and missing units and current SSOT edits still fail.
# AI-related: automation/65-bake-hyprland.sh, tools/native/mios-unit-gen/src/main.rs, usr/share/mios/mios.toml
# AI-doc: usr/share/doc/mios/manual/tests.md
set -euo pipefail

_self_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "$_self_dir/.." && pwd)"
PHASE="$ROOT/automation/65-bake-hyprland.sh"

log() { printf '[test-bake-user-unit-check] %s\n' "$*"; }
die() { printf '[test-bake-user-unit-check] ERROR: %s\n' "$*" >&2; exit 1; }

GEN="${UNIT_GEN_BIN:-}"
if [[ -z "$GEN" ]]; then
    for c in "$ROOT"/tools/native/target/*/debug/mios-unit-gen "$ROOT"/tools/native/target/debug/mios-unit-gen; do
        [[ -x "$c" ]] && { GEN="$c"; break; }
    done
fi
if [[ -z "$GEN" ]]; then
    (cd "$ROOT/tools/native" && cargo build -q -p mios-unit-gen) || die "cannot build mios-unit-gen"
    for c in "$ROOT"/tools/native/target/*/debug/mios-unit-gen "$ROOT"/tools/native/target/debug/mios-unit-gen; do
        [[ -x "$c" ]] && { GEN="$c"; break; }
    done
fi
[[ -x "$GEN" ]] || die "mios-unit-gen not found"

check="$(sed -n '/^_check_user_units() (/,/^)/p' "$PHASE")"
[[ -n "$check" ]] || die "stage 65's source gate is missing"
check="${check//\/usr\/libexec\/mios\/mios-unit-gen/\"$GEN\"}"

fix="$(mktemp -d)"
trap 'rm -rf "$fix"' EXIT

# The build's source tree, as the Containerfile stages it (/tmp/build).
src="$fix/src"
mkdir -p "$src/automation" "$src/usr/share/mios" "$src/usr/lib/systemd"
cp "$ROOT/usr/share/mios/mios.toml" "$src/usr/share/mios/mios.toml"
cp -a "$ROOT/usr/lib/systemd/user" "$src/usr/lib/systemd/user"
if [[ -d "$ROOT/usr/lib/mios/mios.d" ]]; then
    mkdir -p "$src/usr/lib/mios" && cp -a "$ROOT/usr/lib/mios/mios.d" "$src/usr/lib/mios/mios.d"
fi

# Run the phase's actual gate without installing anything on the host.
run_phase_line() {
    MIOS_LIVE_APPLY="${1:-0}" bash -eu -c "$check"$'\n''_check_user_units "$1"' gate "${2:-$src}" >"$fix/out" 2>&1
}

log "Case 1: the phase's check passes on the build source tree"
run_phase_line || { cat "$fix/out" >&2; die "case 1: the shipped source tree failed the bake check"; }

log "Case 2: an image-like root with package user units fails the same ratchet"
img="$fix/image"
cp -a "$src" "$img"
for i in $(seq 1 40); do
    printf '[Unit]\nDescription=package unit %s\n[Service]\nExecStart=/usr/bin/true\n' "$i" \
        > "$img/usr/lib/systemd/user/package-$i.service"
done
if "$GEN" --root "$img" --user --check >"$fix/out" 2>&1; then
    die "case 2: package-shipped user units did not trip the ceiling (the ratchet stopped counting)"
fi
grep -q 'CEILING' "$fix/out" || { cat "$fix/out" >&2; die "case 2: failure is not the ceiling"; }

log "Case 3: live-root source excludes untracked package units"
git -C "$img" init -q
git -C "$img" add -- usr/share/mios/mios.toml
while IFS= read -r -d '' path; do
    git -C "$img" add -- "$path"
done < <(cd "$src" && find usr/lib/systemd/user -type f -print0)
run_phase_line 1 "$img" || { cat "$fix/out" >&2; die "case 3: live-root package units poisoned source coverage"; }

log "Case 4: every tracked unit remains counted, including undeclared ones"
extra=usr/lib/systemd/user/undeclared-tracked.service
printf '[Service]\nExecStart=/usr/bin/true\n' > "$img/$extra"
git -C "$img" add -- "$extra"
if run_phase_line 1 "$img"; then die "case 4: tracked undeclared unit escaped the gate"; fi
grep -q "UNDECLARED undeclared-tracked.service" "$fix/out" || { cat "$fix/out" >&2; die "case 4: wrong failure"; }
git -C "$img" rm -q -f -- "$extra"

log "Case 5: current working edits and missing tracked units stay visible"
unit=usr/lib/systemd/user/mios-appmenu.service
cp "$img/$unit" "$fix/unit"
printf '\n[Unit]\nDescription=planted drift\n' >> "$img/$unit"
if run_phase_line 1 "$img"; then die "case 5: snapshot masked working-tree drift"; fi
grep -q 'DRIFT.*mios-appmenu.service' "$fix/out" || { cat "$fix/out" >&2; die "case 5: wrong drift failure"; }
rm "$img/$unit"
if run_phase_line 1 "$img"; then die "case 5: snapshot restored a missing tracked unit"; fi
grep -q 'MISSING.*mios-appmenu.service' "$fix/out" || { cat "$fix/out" >&2; die "case 5: wrong missing failure"; }
cp "$fix/unit" "$img/$unit"

log "Case 6: the snapshot uses the current SSOT, not HEAD or the index"
cat >> "$img/usr/share/mios/mios.toml" <<'EOF'

[user_units."mios-planted-current-ssot.service".Service]
ExecStart = '/usr/bin/true'
EOF
if run_phase_line 1 "$img"; then die "case 6: snapshot ignored the current SSOT"; fi
grep -q 'MISSING.*mios-planted-current-ssot.service' "$fix/out" || { cat "$fix/out" >&2; die "case 6: wrong SSOT failure"; }
cp "$src/usr/share/mios/mios.toml" "$img/usr/share/mios/mios.toml"
run_phase_line 1 "$img" || { cat "$fix/out" >&2; die "case 6: restored fixture failed"; }

log "Case 7: a live source without a Git inventory fails closed"
mv "$img/.git" "$fix/git-inventory"
if run_phase_line 1 "$img"; then die "case 7: live source without Git passed"; fi
mv "$fix/git-inventory" "$img/.git"

log "Case 8: clean-source coverage still counts newly authored units"
cp "$img/usr/lib/systemd/user/package-1.service" "$src/usr/lib/systemd/user/untracked-source.service"
if run_phase_line; then die "case 8: ordinary source coverage stopped counting"; fi
grep -q 'UNDECLARED untracked-source.service' "$fix/out" || { cat "$fix/out" >&2; die "case 8: wrong failure"; }

python3 - "$PHASE" <<'PY'
import pathlib, sys
text = pathlib.Path(sys.argv[1]).read_text()
assert text.index('_check_user_units "$_rpm_source_root"') < text.index('while IFS= read -r _unit; do')
PY

log "Case 9: successful compositor production builds every enabled desktop plugin"
python3 - "$PHASE" "$fix/plugins-block" <<'PY'
import pathlib, sys
text = pathlib.Path(sys.argv[1]).read_text()
start = text.index('if (( _hl_rc == 0 )); then', text.index('# The plugins build against'))
end = text.index('\nfi', start) + len('\nfi')
block = text[start:end].replace('/usr/libexec/mios/mios-gen', 'plugin_gen')
block = block.replace('/usr/libexec/mios/mios-toml-get', 'plugin_setting')
pathlib.Path(sys.argv[2]).write_text(block)
PY
mkdir -p "$fix/plugin-rpms/source"
touch "$fix/plugin-rpms/source/matching.src.rpm"
run_plugin_block() (
    export MIOS_TEST_PLUGIN_LOG="$fix/plugin-calls" MIOS_TEST_FAIL_PLUGIN="${2:-}"
    : > "$MIOS_TEST_PLUGIN_LOG"
    plugin_gen() {
        printf '%s\n' "$*" >> "$MIOS_TEST_PLUGIN_LOG"
        [[ -z "$MIOS_TEST_FAIL_PLUGIN" || "$*" != *"--name $MIOS_TEST_FAIL_PLUGIN "* ]]
    }
    plugin_setting() { printf 'false\n'; }
    export -f plugin_gen plugin_setting
    _hl_rc="$1" _hl_rpms="$fix/plugin-rpms" bash -eu "$fix/plugins-block"
)
run_plugin_block 0
for plugin in hyprbars windowshade mios-wobbly hypr3d mios-pacing mios-appmenu; do
    grep -q -- "build-hyprland-plugin --root / --name $plugin --srpm $fix/plugin-rpms/source/matching.src.rpm" "$fix/plugin-calls" \
        || die "case 9: $plugin did not use the matching compositor SDK"
done

log "Case 10: an unavailable compositor build preserves installed plugins"
run_plugin_block 1
[[ ! -s "$fix/plugin-calls" ]] || die "case 10: failed compositor production still built plugins"

log "Case 11: a failed mandatory plugin build is not reported as successful production"
if run_plugin_block 0 hyprbars; then die "case 11: failed hyprbars production passed"; fi
if grep -q -- '--name windowshade ' "$fix/plugin-calls"; then
    die "case 11: production continued after a failed enabled plugin"
fi

log "Case 12: compositor cohort includes an optional matching SDK and excludes debug RPMs"
python3 - "$PHASE" "$fix/cohort-functions" <<'PYCODE'
import pathlib, sys
text = pathlib.Path(sys.argv[1]).read_text()
pathlib.Path(sys.argv[2]).write_text(text[text.index('_hl_select_rpms() {'):text.index('_hl_produce() {')])
PYCODE
mkdir "$fix/cohort-rpms"
touch "$fix/cohort-rpms/hyprland-0.57.2-4.mios3.fc45.x86_64.rpm" \
    "$fix/cohort-rpms/hyprland-debuginfo-0.57.2-4.mios3.fc45.x86_64.rpm"
(
    mios_err() { printf '%s\n' "$*" >&2; }
    source "$fix/cohort-functions"
    _hl_rpms="$fix/cohort-rpms"
    _hl_select_rpms
    [[ ${#_hl_binary_rpms[@]} -eq 1 ]] || die "case 12: vendored cohort selected debug or missing SDK"
    touch "$_hl_rpms/hyprland-devel-0.57.2-4.mios3.fc45.x86_64.rpm"
    _hl_select_rpms
    [[ ${#_hl_binary_rpms[@]} -eq 2 && ${_hl_binary_rpms[1]} == *hyprland-devel-* ]] \
        || die "case 12: system SDK was not selected with its compositor"
)

log "Case 13: cleanup retains the compositor/SDK dependency closure"
printf 'base\n' > "$fix/cohort-before"
run_cohort_cleanup() (
    export MIOS_TEST_CLEANUP_FAIL="${1:-0}" MIOS_TEST_CLEANUP_LOG="$fix/cohort-cleanup-log"
    : > "$MIOS_TEST_CLEANUP_LOG"
    mios_err() { printf '%s\n' "$*" >&2; }
    rpm() {
        if [[ "$1" == -qp ]]; then printf 'hyprland\nhyprland-devel\n';
        else printf 'base\nhyprland\nhyprland-devel\naquamarine\nlua-devel\nbuild-only-compiler\n'; fi
    }
    dnf() {
        if [[ "$*" == *repoquery* ]]; then
            [[ "$*" == *'--providers-of=requires --recursive'* ]] || return 12
            [[ "$MIOS_TEST_CLEANUP_FAIL" != 1 ]] || return 13
            printf 'base\naquamarine\nlua-devel\n'
        else
            printf '%s\n' "$*" >> "$MIOS_TEST_CLEANUP_LOG"
            [[ "$MIOS_TEST_CLEANUP_FAIL" != 2 ]]
        fi
    }
    source "$fix/cohort-functions"
    _hl_binary_rpms=("$fix/cohort-rpms/hyprland-0.57.2-4.mios3.fc45.x86_64.rpm" \
        "$fix/cohort-rpms/hyprland-devel-0.57.2-4.mios3.fc45.x86_64.rpm")
    _hl_cleanup_builddeps "$fix/cohort-before"
)
run_cohort_cleanup
[[ "$(cat "$fix/cohort-cleanup-log")" == '-y remove --noautoremove build-only-compiler' ]] \
    || die "case 13: cleanup removed a required system runtime or SDK dependency"

log "Case 14: unresolved dependency closure prevents any cleanup transaction"
if run_cohort_cleanup 1; then die "case 14: unresolved closure passed"; fi
[[ ! -s "$fix/cohort-cleanup-log" ]] || die "case 14: cleanup changed packages after query failure"

log "Case 16: a failed cleanup transaction fails the producer"
if run_cohort_cleanup 2; then die "case 16: failed package cleanup passed"; fi
[[ -s "$fix/cohort-cleanup-log" ]] || die "case 16: negative control did not reach package cleanup"

log "Case 15: an SDK without its compositor is not a complete cohort"
(
    mios_err() { printf '%s\n' "$*" >&2; }
    source "$fix/cohort-functions"
    _hl_rpms="$fix/cohort-rpms"
    mv "$_hl_rpms/hyprland-0.57.2-4.mios3.fc45.x86_64.rpm" "$fix/main-rpm-held"
    if _hl_select_rpms; then die "case 15: SDK-only cohort passed"; fi
)

log "PASS"

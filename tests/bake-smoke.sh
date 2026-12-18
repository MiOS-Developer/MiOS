#!/usr/bin/env bash
# AI-hint: Runtime smoke test harness that boots a built MiOS container image to verify load-bearing binaries, units, and Python compilation from SSOT.
set -euo pipefail

IMAGE_REF="${1:-localhost/mios:latest}"
PROFILE_ARG="${2:-}"
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"
TOML_PATH="${ROOT}/usr/share/mios/mios.toml"

echo "[bake-smoke] Running runtime smoke checks against container image: ${IMAGE_REF}"

if ! command -v podman >/dev/null 2>&1; then
    echo "ERROR: podman executable not found in PATH" >&2
    exit 1
fi

PODMAN_CMD="podman"
if [ "$(id -u)" -ne 0 ] && command -v sudo >/dev/null 2>&1; then
    PODMAN_CMD="sudo podman"
fi

# The reproducible-builds date is a build input, never runtime state: an
# empty SOURCE_DATE_EPOCH in the image env makes troff (and man) refuse to run.
if ${PODMAN_CMD} image inspect "${IMAGE_REF}" --format '{{range .Config.Env}}{{println .}}{{end}}' \
        | grep -q '^SOURCE_DATE_EPOCH='; then
    echo "ERROR: ${IMAGE_REF} carries SOURCE_DATE_EPOCH in its runtime env" >&2
    exit 1
fi

_ssot_list() {
    python3 -c "
import sys, tomllib
t = tomllib.load(open('${TOML_PATH}', 'rb'))
v = t.get('testing', {}).get('smoke_components', {}).get('$1', [])
if not v:
    sys.stderr.write('empty\n'); sys.exit(1)
print(' '.join(v))
" || {
        echo "ERROR: mios.toml [testing.smoke_components].$1 is missing or empty --" \
             "refusing to report PASS without assertions" >&2
        exit 1
    }
}

SHIMS=$(_ssot_list shims)
UNITS=$(_ssot_list units)
PY_ENTRIES=$(_ssot_list python_entries)

# Counts are passed into the container so it can prove it ran every assertion,
# rather than trusting that the loops iterated.
N_SHIMS=$(printf '%s\n' ${SHIMS} | grep -c .)
N_UNITS=$(printf '%s\n' ${UNITS} | grep -c .)
N_PY=$(printf '%s\n' ${PY_ENTRIES} | grep -c .)
# Grow-only. The manifest once asserted six things about a 49 GB image; a
# manifest that may shrink is one that can quietly stop checking, and the
# report reads the same either way.
_SMOKE_FLOOR=$(python3 -c "
import tomllib
print((tomllib.load(open('${TOML_PATH}','rb')).get('testing') or {}).get('min_smoke_components', 0))
" 2>/dev/null || echo 0)
_SMOKE_TOTAL=$(( N_PY + N_SHIMS + N_UNITS ))
if [ "${_SMOKE_FLOOR}" -gt 0 ] && [ "${_SMOKE_TOTAL}" -lt "${_SMOKE_FLOOR}" ]; then
    echo "ERROR: smoke manifest lists ${_SMOKE_TOTAL} component(s), below the floor of"          "${_SMOKE_FLOOR} in [testing].min_smoke_components -- it only grows" >&2
    exit 1
fi
echo "[bake-smoke] SSOT components: ${N_PY} python, ${N_SHIMS} shims, ${N_UNITS} units (floor ${_SMOKE_FLOOR})"

# errexit would abort ON this pipeline, so the FAIL branches below could never report.
set +e
${PODMAN_CMD} run --rm "${IMAGE_REF}" bash -lc "
    set -e
    n=0
    for py in ${PY_ENTRIES}; do
        python3 -m py_compile \"/\${py}\" && echo \"py_compile \${py}: OK\"
        n=\$((n+1))
    done
    [ \"\$n\" -eq ${N_PY} ] || { echo \"ASSERTION COUNT MISMATCH: python \$n != ${N_PY}\"; exit 1; }

    n=0
    for s in ${SHIMS}; do
        test -e \"/\${s}\" || { echo \"MISSING shim: /\${s}\"; exit 1; }
        n=\$((n+1))
    done
    [ \"\$n\" -eq ${N_SHIMS} ] || { echo \"ASSERTION COUNT MISMATCH: shims \$n != ${N_SHIMS}\"; exit 1; }
    echo \"shims: OK (\$n)\"

    n=0
    for u in ${UNITS}; do
        test -f \"/\${u}\" || { echo \"MISSING unit: /\${u}\"; exit 1; }
        n=\$((n+1))
    done
    [ \"\$n\" -eq ${N_UNITS} ] || { echo \"ASSERTION COUNT MISMATCH: units \$n != ${N_UNITS}\"; exit 1; }
    echo \"units: OK (\$n)\"

    n=0
    for mp in /usr/share/man/man1/mios.1 /usr/share/man/man7/mios-variants.7 /usr/share/man/man5/mios.toml.5; do
        test -f \"\${mp}\" || { echo \"MISSING man page: \${mp}\"; exit 1; }
        if command -v man >/dev/null 2>&1; then
            man -l \"\${mp}\" >/dev/null 2>&1 || { echo \"MAN RENDERING FAIL: \${mp}\"; exit 1; }
        fi
        n=\$((n+1))
    done
    echo \"manpages: OK (\$n)\"

    echo \"SMOKE_RUN_PASS\"
" 2> >(sed 's/^/[bake-smoke][podman-stderr] /' >&2) | tee /tmp/mios-bake-smoke.$$.log

# The container's own exit status is what matters -- `| tee` would otherwise
# hand us tee's. And the marker must actually appear: a run that dies after the
# last echo but before exiting non-zero would otherwise read as a pass.
run_rc=${PIPESTATUS[0]}
set -e
if [ "${run_rc}" -ne 0 ]; then
    rm -f "/tmp/mios-bake-smoke.$$.log"
    echo "[bake-smoke] FAIL: container assertions exited ${run_rc}" >&2
    exit 1
fi
if ! grep -q '^SMOKE_RUN_PASS$' "/tmp/mios-bake-smoke.$$.log"; then
    rm -f "/tmp/mios-bake-smoke.$$.log"
    echo "[bake-smoke] FAIL: SMOKE_RUN_PASS marker absent -- assertions did not complete" >&2
    exit 1
fi
rm -f "/tmp/mios-bake-smoke.$$.log"

echo "[bake-smoke] PASS: ${N_PY} python + ${N_SHIMS} shim + ${N_UNITS} unit assertions verified in ${IMAGE_REF}"

# Optional profile (name, or an image kind such as cloud): assert what
# [testing.smoke_components.profiles.<p>] declares over the profile's extends
# closure. A profile that is not declared, or a declared component the image
# lacks, fails naming it (task_3547).
if [ -n "${PROFILE_ARG}" ]; then
    PROBES=$(python3 - "${TOML_PATH}" "${PROFILE_ARG}" <<'PY'
import sys, tomllib
t = tomllib.load(open(sys.argv[1], 'rb')); want = sys.argv[2]
P = {k: v for k, v in t.get('profiles', {}).items() if isinstance(v, dict)}
name = want if want in P else next((k for k, v in P.items() if not v.get('all') and want in v.get('targets', [])), None)
if name is None:
    sys.stderr.write(f'profile {want!r} is not declared in [profiles]\n'); sys.exit(2)
seen, order = set(), []
def walk(n):
    if n in seen: return
    seen.add(n)
    for e in P.get(n, {}).get('extends', []): walk(e)
    order.append(n)
walk(name)
if P[name].get('all'):
    order = list(P)
sc = t.get('testing', {}).get('smoke_components', {}).get('profiles', {})
print('PROFILE', name)
for n in order:
    for kind, items in sc.get(n, {}).items():
        for i in items: print(kind, i)
PY
    ) || { echo "[bake-smoke] FAIL: profile ${PROFILE_ARG} is not declared in [profiles]" >&2; exit 2; }
    PNAME=$(printf '%s\n' "${PROBES}" | sed -n '1s/^PROFILE //p')
    MISSING=0
    while read -r kind item; do
        [ -n "${kind}" ] && [ "${kind}" != PROFILE ] || continue
        if [ "${kind}" = commands ]; then probe="command -v ${item}"; else probe="test -e /${item}"; fi
        if ! ${PODMAN_CMD} run --rm "${IMAGE_REF}" bash -lc "${probe}" >/dev/null 2>&1; then
            echo "[bake-smoke] MISSING (profile ${PNAME}) ${kind}: ${item}" >&2
            MISSING=$((MISSING+1))
        fi
    done <<< "${PROBES}"
    if [ "${MISSING}" -ne 0 ]; then
        echo "[bake-smoke] FAIL: ${MISSING} component(s) of profile ${PNAME} missing from ${IMAGE_REF}" >&2
        exit 1
    fi
    echo "[bake-smoke] PASS: profile ${PNAME} components present in ${IMAGE_REF}"
fi
exit 0

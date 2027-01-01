#!/usr/bin/env bash
# AI-hint: Runtime smoke harness: podman glue that runs the static mios-gate image-equivalence check inside a built MiOS image for its recorded or requested profile, plus the two runtime-only probes the gate cannot make (python entries compile, man pages render) (task_3465).
# AI-doc: usr/share/doc/mios/manual/tests.md
# AI-related: automation/88-finalize.sh, automation/99-postcheck.sh, src/mios-rs/mios-gate/src/image_equivalence.rs, src/mios-rs/mios-tests/src/image_build/core_image.rs
set -euo pipefail

IMAGE_REF="${1:-localhost/mios:latest}"
PROFILE_ARG="${2:-}"
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"
TOML_PATH="${BAKE_SMOKE_SSOT:-${ROOT}/usr/share/mios/mios.toml}"

echo "[bake-smoke] Running runtime image-equivalence checks against container image: ${IMAGE_REF}"

if ! command -v podman >/dev/null 2>&1; then
    echo "ERROR: podman executable not found in PATH" >&2
    exit 1
fi
if ! command -v python3 >/dev/null 2>&1; then
    echo "[bake-smoke] ERROR: python3 is required to read the SSOT and the gate's JSON report" >&2
    exit 2
fi

PODMAN_CMD=( podman )
if [ "$(id -u)" -ne 0 ] && command -v sudo >/dev/null 2>&1; then
    PODMAN_CMD=( sudo podman )
fi

# The reproducible-builds date is a build input, never runtime state: an
# empty SOURCE_DATE_EPOCH in the image env makes troff (and man) refuse to run.
if "${PODMAN_CMD[@]}" image inspect "${IMAGE_REF}" --format '{{range .Config.Env}}{{println .}}{{end}}' \
        | grep -q '^SOURCE_DATE_EPOCH='; then
    echo "ERROR: ${IMAGE_REF} carries SOURCE_DATE_EPOCH in its runtime env" >&2
    exit 1
fi

if [ ! -r "${TOML_PATH}" ]; then
    echo "[bake-smoke] ERROR: SSOT file not readable: ${TOML_PATH}" >&2
    exit 2
fi

# Which gate asserts the image. A host build of mios-gate is preferred: it is
# independent of the image under test. Without one (a CI runner that only baked
# the image) the image's own installed gate runs, the same binary 99-postcheck
# ran at bake time. BAKE_SMOKE_GATE_BIN pins one host binary and never falls back.
GATE_BIN=""
GATE_IN_IMAGE=""
if [ -n "${BAKE_SMOKE_GATE_BIN:-}" ]; then
    [ -x "${BAKE_SMOKE_GATE_BIN}" ] && GATE_BIN="${BAKE_SMOKE_GATE_BIN}"
else
    IFS=: read -r -a _gate_search <<< "${BAKE_SMOKE_GATE_SEARCH-${ROOT}/src/mios-rs/target/x86_64-unknown-linux-musl/release/mios-gate:${ROOT}/src/mios-rs/target/release/mios-gate:${ROOT}/src/mios-rs/target/debug/mios-gate}"
    for cand in "${_gate_search[@]}"; do
        if [ -n "${cand}" ] && [ -x "${cand}" ]; then
            GATE_BIN="${cand}"
            break
        fi
    done
    if [ -z "${GATE_BIN}" ]; then
        GATE_IN_IMAGE="$("${PODMAN_CMD[@]}" run --rm "${IMAGE_REF}" bash -c \
            ': mios-gate-probe; for c in /usr/bin/mios-gate /usr/libexec/mios/mios-gate; do [ -x "$c" ] && { printf "%s\n" "$c"; exit 0; }; done; exit 1' \
            2>/dev/null)" || GATE_IN_IMAGE=""
        GATE_IN_IMAGE="$(printf '%s' "${GATE_IN_IMAGE}" | tr -d '\r\n')"
    fi
fi
if [ -z "${GATE_BIN}" ] && [ -z "${GATE_IN_IMAGE}" ]; then
    echo "[bake-smoke] ERROR: mios-gate binary not found on the host or in ${IMAGE_REF}" >&2
    exit 2
fi

PROFILE_NAME="${PROFILE_ARG}"
if [ -z "${PROFILE_NAME}" ]; then
    set +e
    PROFILE_RAW="$("${PODMAN_CMD[@]}" run --rm "${IMAGE_REF}" bash -c '
        for f in /usr/lib/mios/version /usr/lib/os-release; do
            [ -r "$f" ] || continue
            val="$(grep -m1 "^MIOS_PROFILES_DEFAULT=" "$f" 2>/dev/null || true)"
            if [ -n "$val" ]; then
                val="${val#MIOS_PROFILES_DEFAULT=}"
                val="${val%\"}"; val="${val#\"}"
                printf "%s\n" "$val"
                exit 0
            fi
        done
        exit 1
    ' 2>/dev/null)"
    probe_rc=$?
    set -e
    PROFILE_NAME="$(printf '%s' "${PROFILE_RAW}" | tr -d '\r\n' | sed 's/^[[:space:]]*//;s/[[:space:]]*$//')"
    if [ "${probe_rc}" -ne 0 ] || [ -z "${PROFILE_NAME}" ]; then
        echo "[bake-smoke] ERROR: no profile argument passed and MIOS_PROFILES_DEFAULT not recorded in ${IMAGE_REF}" >&2
        exit 2
    fi
else
    # An image kind (cloud, devcontainer, ...) names the first non-`all` profile
    # whose targets list it (task_3547). A name that is neither passes through
    # unchanged, and the gate refuses it as undeclared.
    PROFILE_NAME="$(python3 - "${TOML_PATH}" "${PROFILE_ARG}" <<'PY'
import sys, tomllib
t = tomllib.load(open(sys.argv[1], 'rb')); want = sys.argv[2]
P = {k: v for k, v in t.get('profiles', {}).items() if isinstance(v, dict)}
print(want if want in P else next(
    (k for k, v in P.items() if not v.get('all') and want in v.get('targets', [])), want))
PY
    )"
    [ "${PROFILE_NAME}" = "${PROFILE_ARG}" ] || \
        echo "[bake-smoke] Image kind ${PROFILE_ARG} resolves to profile ${PROFILE_NAME}"
fi

GATE_ARGS=( image-equivalence --root / --profile "${PROFILE_NAME}" --ssot /run/mios.toml --format json )
RUN_ARGS=( run --rm -v "${TOML_PATH}:/run/mios.toml:ro" )
if [ -n "${GATE_BIN}" ]; then
    echo "[bake-smoke] Asserting image-equivalence for profile=${PROFILE_NAME} via host ${GATE_BIN}"
    RUN_ARGS+=( -v "${GATE_BIN}:/run/mios-gate:ro" "${IMAGE_REF}" /run/mios-gate )
else
    echo "[bake-smoke] Asserting image-equivalence for profile=${PROFILE_NAME} via the image's ${GATE_IN_IMAGE}"
    RUN_ARGS+=( "${IMAGE_REF}" "${GATE_IN_IMAGE}" )
fi

set +e
GATE_OUT="$("${PODMAN_CMD[@]}" "${RUN_ARGS[@]}" "${GATE_ARGS[@]}")"
gate_rc=$?
set -e

printf '%s\n' "${GATE_OUT}"

json_status="$(python3 -c '
import json, sys
try:
    obj = json.loads(sys.stdin.read())
    if isinstance(obj, dict) and isinstance(obj.get("status"), str):
        print(obj["status"])
except Exception:
    pass
' <<<"${GATE_OUT}")"

if [ "${gate_rc}" -ne 0 ]; then
    echo "[bake-smoke] FAIL: mios-gate image-equivalence exited ${gate_rc} (status=${json_status:-invalid-json}) for profile ${PROFILE_NAME}" >&2
    exit "${gate_rc}"
fi

if [ "${json_status}" != "clean" ]; then
    echo "[bake-smoke] FAIL: mios-gate exited 0 but JSON status is '${json_status:-invalid-json}' (expected 'clean')" >&2
    exit 2
fi

# Runtime-only probes. The gate proves python entries and man pages are present;
# only running them proves the entries compile and the pages render.
RUNTIME_LISTS="$(python3 - "${TOML_PATH}" <<'PY'
import sys, tomllib
sc = tomllib.load(open(sys.argv[1], 'rb')).get('testing', {}).get('smoke_components', {})
for key in ('python_entries', 'manpages'):
    items = sc.get(key, [])
    if not items:
        sys.stderr.write(f'[testing.smoke_components].{key} is missing or empty\n'); sys.exit(1)
    print(' '.join(items))
PY
)" || { echo "[bake-smoke] FAIL: refusing to report PASS without runtime assertions" >&2; exit 1; }
PY_ENTRIES="$(printf '%s\n' "${RUNTIME_LISTS}" | sed -n 1p)"
MANPAGES="$(printf '%s\n' "${RUNTIME_LISTS}" | sed -n 2p)"

set +e
RUNTIME_OUT="$("${PODMAN_CMD[@]}" run --rm "${IMAGE_REF}" bash -c '
    set -e
    for py in '"${PY_ENTRIES}"'; do
        python3 -m py_compile "/${py}" || { echo "PY_COMPILE FAIL: /${py}"; exit 1; }
    done
    if command -v man >/dev/null 2>&1; then
        for mp in '"${MANPAGES}"'; do
            man -l "/${mp}" >/dev/null 2>&1 || { echo "MAN RENDERING FAIL: /${mp}"; exit 1; }
        done
    fi
    echo SMOKE_RUN_PASS
' 2>&1)"
runtime_rc=$?
set -e
printf '%s\n' "${RUNTIME_OUT}" | sed 's/^/[bake-smoke][runtime] /'
if [ "${runtime_rc}" -ne 0 ] || ! printf '%s\n' "${RUNTIME_OUT}" | grep -q '^SMOKE_RUN_PASS$'; then
    echo "[bake-smoke] FAIL: runtime probes (py_compile, man rendering) did not pass in ${IMAGE_REF}" >&2
    exit 1
fi

echo "[bake-smoke] PASS: image-equivalence clean for profile ${PROFILE_NAME} in ${IMAGE_REF}"
exit 0

#!/usr/bin/env bash
# AI-hint: Focused native runner for mios-wallpaperd HDR policy tests excluded from default workspace CI.
# AI-related: tools/native/mios-wallpaperd/src/main.rs, usr/share/mios/mios.toml
# AI-functions: main, run_filter
#
# Default workspace CI excludes mios-wallpaperd ([drift.rust_quality].exclude_crates).
# This runner is intentionally unregistered in [ci.tiers] so the unit/gate tiers
# never invoke it. Operators run it directly.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "${SCRIPT_DIR}/../../.." && pwd)"
MANIFEST="${ROOT}/tools/native/Cargo.toml"

run_filter() {
    local filter="$1"
    local out rc selected
    set +e
    out="$(
        cargo test --manifest-path "${MANIFEST}" -p mios-wallpaperd --bin mios-wallpaperd --locked -- "${filter}" --exact 2>&1
    )"
    rc=$?
    set -e
    printf '%s\n' "${out}"
    selected="$(printf '%s\n' "${out}" | sed -n 's/^running \([0-9][0-9]*\) tests\?$/\1/p' | tail -n 1)"
    if [[ -z "${selected}" || "${selected}" -eq 0 ]]; then
        echo "focused-hdr-tests: filter '${filter}' selected zero tests" >&2
        return 1
    fi
    if [[ "${rc}" -ne 0 ]]; then
        echo "focused-hdr-tests: filter '${filter}' failed with exit ${rc}" >&2
        return "${rc}"
    fi
    echo "focused-hdr-tests: filter '${filter}' selected ${selected} test(s)"
}

main() {
    cd "${ROOT}"
    run_filter "shared_wallpaper_tests::optional_hdr_runner_never_replaces_web_or_missing_and_off_policy"
    run_filter "shared_wallpaper_tests::hdr_exposure_is_linux_only_and_validated"
}

main "$@"

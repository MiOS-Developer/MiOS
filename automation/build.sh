#!/bin/bash
# AI-hint: This script is the primary build runner for MiOS, managing the build lifecycle by parsing `mios.toml` configurations, enforcing environment constraints, and ren...
# AI-doc: usr/share/doc/mios/manual/automation.md
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# Captured before common.sh re-exports the resolved SSOT environment over it (ADR-0025).
_requested_profile="${MIOS_PROFILES_DEFAULT:-}"
_delta_from="${MIOS_DELTA_FROM:-}"
_parent_image="${BASE_IMAGE:-}"
source "${SCRIPT_DIR}/lib/common.sh"
source "${SCRIPT_DIR}/lib/packages.sh"
register_common_masks

export MIOS_TOML="${MIOS_TOML:-/ctx/usr/share/mios/mios.toml}"
export MIOS_VENDOR_TOML="${MIOS_VENDOR_TOML:-$MIOS_TOML}"
BUILD_LOG="/tmp/mios-build.log"
VERSION_STR="$(cat "${SCRIPT_DIR}/../VERSION" 2>/dev/null || cat /ctx/VERSION 2>/dev/null || grep -m1 -E '^[[:space:]]*mios_version' "${MIOS_TOML:-${SCRIPT_DIR}/../usr/share/mios/mios.toml}" 2>/dev/null | sed -E 's/[^"]*"([^"]*)".*/\1/')"

exec > >(mask_filter | tee -a "$BUILD_LOG") 2>&1

_row() {
    local content="$1"
    printf '%s\n' "$content"
}

_fail_report() {
    local -a fails=("${@}")
    if [[ ${#fails[@]} -eq 0 ]]; then
        _row " FAILURE LOG: (none)"
    else
        _row " FAILURE LOG:"
        for entry in "${fails[@]}"; do
            _row "  [FAIL]  ${entry}"
        done
    fi
}

_warn_report() {
    local -a warns=("${@}")
    if [[ ${#warns[@]} -eq 0 ]]; then
        _row " WARNING LOG: (none)"
    else
        _row " WARNING LOG:"
        for entry in "${warns[@]}"; do
            _row "  [WARN]  ${entry}"
        done
    fi
}

_check_critical_packages() {
    local critical pkg
    local -a critical_packages=()
    VALIDATION_FAIL=0
    PKG_OK=0
    PKG_MISS=0
    if ! critical="$(get_packages_strict critical)"; then
        printf '[FATAL] critical package catalog is empty, missing or invalid\n' >&2
        VALIDATION_FAIL=1
        return 1
    fi
    # Package closures are a space-separated line, not one package per line.
    IFS=$' \t\n' read -r -a critical_packages <<< "$critical"
    # A profile build (core) selects only some sections: a critical package that is
    # absent and that no selected section declares (gdm, cockpit, libvirt in core) is
    # outside the profile, not missing. One a selected section declares still fails.
    local sel="${BUILD_PROFILE_SECTIONS:-}" section profile_pkgs=' ' scoped=0
    if [[ -n "${sel// }" && "${sel// }" != "*" ]]; then
        scoped=1
        for section in $sel; do
            [[ "$section" == critical ]] && continue
            profile_pkgs+="$(get_packages_strict "$section" 2>/dev/null | tr '\n' ' ') "
        done
    fi
    for pkg in "${critical_packages[@]}"; do
        if rpm -q "$pkg" > /dev/null 2>&1; then
            printf '|  %-38s [ OK ] |\n' "$pkg"
            PKG_OK=$(( PKG_OK + 1 ))
        elif (( scoped )) && [[ "$profile_pkgs" != *" $pkg "* ]]; then
            printf '|  %-38s [SKIP] |\n' "$pkg (outside profile)"
        else
            printf '|  %-38s [MISS] |\n' "$pkg"
            PKG_MISS=$(( PKG_MISS + 1 ))
            VALIDATION_FAIL=$(( VALIDATION_FAIL + 1 ))
        fi
    done
    [[ "$VALIDATION_FAIL" -eq 0 ]]
}

export SYSTEMD_OFFLINE=1
export container=podman

# Bake-time network retry ([build.fetch_verify] retry_attempts / retry_delay_s /
# connect_timeout_s). Upstream hosts can refuse or time out on one address while
# others answer, and a phase that asks once then drops an optional bake (or fails
# a fatal one). git's network subcommands go through the net-retry shim first on
# PATH; curl reads a build-only .curlrc (retry on transient errors and refused
# connections, bounded connect time). Neither lands in the image, and neither
# relaxes verification: every fetch still checks TLS and its recorded digest.
export MIOS_BUILD_FETCH_VERIFY_RETRY_ATTEMPTS="${MIOS_BUILD_FETCH_VERIFY_RETRY_ATTEMPTS:-5}"
export MIOS_BUILD_FETCH_VERIFY_RETRY_DELAY_S="${MIOS_BUILD_FETCH_VERIFY_RETRY_DELAY_S:-15}"
export MIOS_BUILD_FETCH_VERIFY_CONNECT_TIMEOUT_S="${MIOS_BUILD_FETCH_VERIFY_CONNECT_TIMEOUT_S:-30}"
if [[ -x "${SCRIPT_DIR}/lib/net-retry/git" ]]; then
    export PATH="${SCRIPT_DIR}/lib/net-retry:${PATH}"
fi
if CURL_HOME="$(mktemp -d /tmp/mios-curl-home.XXXXXX)"; then
    printf 'retry = %s\nretry-delay = %s\nretry-connrefused\nconnect-timeout = %s\n' \
        "$MIOS_BUILD_FETCH_VERIFY_RETRY_ATTEMPTS" "$MIOS_BUILD_FETCH_VERIFY_RETRY_DELAY_S" \
        "$MIOS_BUILD_FETCH_VERIFY_CONNECT_TIMEOUT_S" >"${CURL_HOME}/.curlrc"
    export CURL_HOME
fi

_build_root="$(cd "${SCRIPT_DIR}/.." && pwd)"
if [[ ! -e "${_build_root}/.git" ]] && command -v git >/dev/null 2>&1; then
    (
        cd "${_build_root}"
        git init -q 2>/dev/null || true
        _ssot_name="$(grep -m1 -E '^[[:space:]]*fullname[[:space:]]*=' "${MIOS_TOML:-/usr/share/mios/mios.toml}" 2>/dev/null | sed -E 's/[^"]*"([^"]*)".*/\1/' || echo "User")"
        _ssot_email="$(grep -m1 -E '^[[:space:]]*email[[:space:]]*=' "${MIOS_TOML:-/usr/share/mios/mios.toml}" 2>/dev/null | sed -E 's/[^"]*"([^"]*)".*/\1/' || echo "User@localhost")"
        git config user.name "${_ssot_name:-User}" 2>/dev/null || true
        git config user.email "${_ssot_email:-user@localhost}" 2>/dev/null || true
        git add -A 2>/dev/null || true
    ) 2>/dev/null || true
fi

if [[ ! -f "$MIOS_TOML" ]]; then
    printf '[FATAL] mios.toml SSOT not found: %s\n' "$MIOS_TOML" >&2
    printf '        Set $MIOS_TOML to the path of the package manifest\n' >&2
    printf '        (default: /ctx/usr/share/mios/mios.toml during OCI build)\n' >&2
    exit 1
fi

# Absolute path, never `command -v`: miosd installs to /usr/libexec/mios, which
# nothing puts on PATH at bake time, so this lookup could never succeed and the
# whole Rust dispatch below it was dead on every build ever run (task_962).
_miosd=""
for _c in "${MIOS_MIOSD_BIN:-}" \
          /usr/libexec/mios/miosd \
          "${_build_root}/src/mios-rs/target/release/miosd"; do
    if [[ -n "$_c" && -x "$_c" ]]; then _miosd="$_c"; break; fi
done

# miosd resolves the registry as $MIOS_ROOT/usr/share/mios/mios.toml, so the
# root has to be derived from the manifest this script already validated --
# not left to miosd's "." default, which depends on the caller's cwd.
_mios_root="${MIOS_TOML%/usr/share/mios/mios.toml}"
[[ "$_mios_root" == "$MIOS_TOML" ]] && _mios_root="$_build_root"

# The registry supplies both ordered execution and fatality policy; no second
# phase roster or substring allowlist can disagree with it.
[[ -n "$_miosd" ]] || { printf '[MISSING] Native build registry and progress engine miosd are required\n' >&2; exit 1; }
ALL_SCRIPTS=()
declare -A PHASE_FATAL=()
_profile_args=()
[[ -n "$_requested_profile" ]] && _profile_args=(--profile "$_requested_profile")
# The profile's package sections, SPACE-separated: lib/packages.sh matches
# " $BUILD_PROFILE_SECTIONS " == *" <section> "*, so miosd's one-per-line list
# left verbatim selected no section at all under any profile but "*".
if [[ -n "$_delta_from" ]]; then
    [[ -n "$_requested_profile" && -n "$_parent_image" ]] || die "Delta needs a verified parent and target"
    _profile_args+=(--delta-from "$_delta_from")
fi
if ! BUILD_PROFILE_SECTIONS="$(MIOS_ROOT="$_mios_root" "$_miosd" build --sections "${_profile_args[@]}" 2>&1 | tr '\n' ' ')"; then
    printf '[FATAL] miosd build --sections failed: %s\n' "$BUILD_PROFILE_SECTIONS" >&2
    exit 1
fi
if [[ -n "$_delta_from" && ( -z "${BUILD_PROFILE_SECTIONS// }" || "$BUILD_PROFILE_SECTIONS" == *'*'* ) ]]; then
    die "Empty or unbounded delta would select every package section"
fi
export BUILD_PROFILE_SECTIONS
# The profile this bake IS, for 88-finalize's record in /usr/lib/mios/version
# (mios-gate image-equivalence reads it back as MIOS_PROFILES_DEFAULT). Empty
# when none was requested: the record then carries the resolved [profiles].default.
export BUILD_PROFILE="${_requested_profile}"
_phase_list="$(mktemp)"
if ! MIOS_ROOT="$_mios_root" "$_miosd" build --list "${_profile_args[@]}" >"$_phase_list"; then
    printf '[FAIL] Native build registry could not resolve selected profile\n' >&2
    rm -f "$_phase_list"
    exit 1
fi
while IFS=: read -r _name _fatal _extra; do
    [[ "$_name" =~ ^[a-zA-Z0-9_-]+\.sh$ && ( "$_fatal" == true || "$_fatal" == false ) && -z "$_extra" ]] || { printf '[FAIL] Invalid native build phase: %s\n' "$_name" >&2; exit 1; }
    [[ -z "${PHASE_FATAL[$_name]+present}" ]] || { printf '[FAIL] Duplicate native build phase: %s\n' "$_name" >&2; exit 1; }
    PHASE_FATAL[$_name]=$_fatal
    # 01 and 55 ran in the Containerfile; 99 runs as a post-step. 97 and 98 are
    # source-tree gates, which ruling Q8 runs in the CI gate job only.
    case " $_name " in
        ' 01-system-files-overlay.sh '|' 55-native-build.sh '|' 97-ssot-lint.sh '|' 98-drift-checks.sh '|' 99-postcheck.sh ') continue ;;
    esac
    ALL_SCRIPTS+=("$SCRIPT_DIR/$_name")
done < "$_phase_list"
rm -f "$_phase_list"
[[ ${#ALL_SCRIPTS[@]} -gt 0 ]] || { printf '[MISSING] Native build plan selected no phases\n' >&2; exit 1; }

if [[ -z "$_delta_from" && -d "/usr/share/mios/vendored" ]]; then
    for _bundle in /usr/share/mios/vendored/*.tar; do
        [[ -f "$_bundle" ]] || continue
        tar -xf "$_bundle" -C /usr/share/mios/vendored
    done
fi

if [[ -n "$_delta_from" ]]; then
    # Preserve Core's component provenance and append the exact parent ID.
    cp "$MIOS_VERSION_MANIFEST_FINAL" "$MIOS_VERSION_MANIFEST"
    record_version core-image "$_parent_image" "source:${MIOS_SOURCE_REVISION:?} manifest:${CORE_MANIFEST_DIGEST:-local}"
    export MIOS_DELTA_FROM="$_delta_from"
else
    rm -f "$MIOS_VERSION_MANIFEST"
    record_version mios       "$VERSION_STR"                               "git:$(cat /ctx/VERSION 2>/dev/null || echo unknown)"
    _base_image="${BASE_IMAGE:-}"
    if [[ -z "$_base_image" ]]; then
        _base_image="$(MIOS_ROOT="$_mios_root" /usr/bin/mios-toml-get image base)"
    fi
    [[ -n "$_base_image" ]] || { printf '[MISSING] Resolved SSOT build base image is required\n' >&2; exit 1; }
    record_version base-image "$_base_image" "resolved build base image"
    record_version kernel     "$(find /usr/lib/modules/ -mindepth 1 -maxdepth 1 -printf '%f\n' 2>/dev/null | sort -V | tail -1)" "from base image"

fi

SCRIPT_COUNT=0
FAIL_LOG=()
WARN_LOG=()
WARNED_JSON=()

_post_bloat() {
BLOAT_PACKAGES=$(get_packages "bloat" 2>/dev/null || true)
if [[ -n "${BLOAT_PACKAGES:-}" ]]; then
    echo "  Removing bloat packages"
    $DNF_BIN "${DNF_SETOPT[@]}" remove -y --no-autoremove $BLOAT_PACKAGES 2>/dev/null || true
fi
systemctl mask packagekit.service 2>/dev/null || true
for app in gnome-tour gnome-initial-setup; do
    desktop="/usr/share/applications/${app}.desktop"
    if [[ -f "$desktop" ]]; then
        mkdir -p /usr/local/share/applications
        grep -v '^NoDisplay=' "$desktop" > "/usr/local/share/applications/${app}.desktop"
        echo "NoDisplay=true" >> "/usr/local/share/applications/${app}.desktop"
        _row "  Hidden: ${app} (NoDisplay=true)"
    fi
done
    return 0
}

_post_package_health() {
if ! _check_critical_packages; then
    _finding missing "Critical package health: ${PKG_MISS} missing package(s), ${VALIDATION_FAIL} validation failure(s)"
    return 1
fi
if rpm -qa 'kmod-nvidia*' 2>/dev/null | grep -q . ; then
    printf '|  %-38s [ OK ] |\n' "NVIDIA kmod(s)"
else
    _finding warn "NVIDIA kmod(s) absent -- using base driver policy"
fi
if compgen -G "/etc/pki/akmods/certs/*.der" > /dev/null 2>/dev/null; then
    printf '|  %-38s [ OK ] |\n' "MOK certs"
fi
# Only flatpak links it, and a profile without flatpak (core) has nothing to break.
if ! rpm -q flatpak > /dev/null 2>&1; then
    printf '|  %-38s [SKIP] |\n' "malcontent-libs (no flatpak here)"
elif rpm -q malcontent-libs > /dev/null 2>&1; then
    printf '|  %-38s [ OK ] |\n' "malcontent-libs (flatpak dep)"
else
    printf '|  %-38s [WARN] |\n' "malcontent-libs MISSING -- flatpak may break"
    _finding warn "malcontent-libs missing -- flatpak may break"
fi
    return 0
}

_post_invariants() {
if [[ -f "${SCRIPT_DIR}/99-postcheck.sh" ]]; then
    bash "${SCRIPT_DIR}/99-postcheck.sh"
else
    _finding missing "Required build gate 99-postcheck.sh is missing"
    return 125
fi
    return 0
}

_run_libexec_fixture() (
    # A restrictive checkout umask can leave /tmp/build/usr traversable only
    # by root. Project only these fixtures into a private, read-only test tree.
    set -eu
    local root
    root=$(mktemp -d /tmp/mios-fixture.XXXXXXXX) || exit 1
    trap 'rm -rf -- "$root"' EXIT
    cd "$_libexec_dir/../../.." || exit 1
    cp -a --parents usr/lib/mios usr/libexec/mios/{mios-tailscale-sync,mios_cli.py,"$1"} \
        usr/lib/systemd/system/mios-agent-share.service usr/lib/tmpfiles.d/50-mios.conf \
        usr/share/mios/{mios.toml,reference} tests/settings_page.py "$root/" || exit 1
    chgrp -hR 65534 "$root" && chmod -R g=rX,o= "$root" || exit 1
    cd "$root/usr/libexec/mios" || exit 1
    setpriv --reuid=65534 --regid=65534 --clear-groups env HOME=/tmp PYTHONDONTWRITEBYTECODE=1 python3 "$1"
)

_post_libexec_tests() {
_libexec_dir="$(cd "${SCRIPT_DIR}/.." && pwd)/usr/libexec/mios"
if [[ -d "$_libexec_dir" ]] && command -v python3 >/dev/null 2>&1; then
    _lx_fails=0
    _lx_count=0
    shopt -s nullglob
    for _t in "$_libexec_dir"/test_mios_*.py; do
        _lx_count=$((_lx_count + 1))
        # MIOS_* resolver exports so hermetic libexec tests match the drift-gate.
        # shellcheck disable=SC2046  # compgen emits one name per line; unset needs them split
        # A test that refuses UID 0 (it drives fixtures that must never touch a real host as root) runs as
        # nobody when the build is root, which an image RUN always is: the image bake is not a host.
        _lx_as=(python3)
        if [[ "$(id -u)" -eq 0 ]] && grep -q 'refuse UID 0' "$_t" && command -v setpriv >/dev/null 2>&1; then
            _lx_as=(setpriv --reuid=65534 --regid=65534 --clear-groups env HOME=/tmp PYTHONDONTWRITEBYTECODE=1)
            if [[ ${_t##*/} == test_mios_tailscale_sync.py ]] && ! "${_lx_as[@]}" test -r "$_t"; then
                _lx_as=(_run_libexec_fixture)
            else
                _lx_as+=(python3)
            fi
        fi
        if _lxout="$( cd "$_libexec_dir" && { unset $(compgen -v MIOS_ 2>/dev/null); PYTHONIOENCODING=utf-8 "${_lx_as[@]}" "$(basename "$_t")"; } 2>&1 )"; then
            _row "  [ OK ] $(basename "$_t")"
        else
            _row "  [FAIL] $(basename "$_t")"
            printf '%s\n' "$_lxout" | sed 's/^/      /' >&2
            _lx_fails=$((_lx_fails + 1))
        fi
    done
    shopt -u nullglob
    [[ "$_lx_count" -gt 0 ]] || { _finding missing "No libexec test subjects discovered"; return 125; }
    if [[ "$_lx_fails" -gt 0 ]]; then
        die "Libexec unit tests: ${_lx_fails} test script failed"
    fi
else
    _finding missing "Required libexec test environment missing"
    return 125
fi
    return 0
}

_post_image_digests() {
    local q img resolved digest via registry mirror err_file key value
    local inspected=0 failed=0
    local -A mirrors=()
    if ! command -v skopeo >/dev/null 2>&1; then
        _finding missing "Required image digest inspector skopeo unavailable"
        return 125
    fi
    # [build.float].digest_mirrors: registry -> read-only mirror asked only
    # when the registry rate-limits a digest read.
    while IFS=$'\t' read -r key value; do
        [[ -n "$key" && -n "$value" ]] && mirrors[$key]="$value"
    done < <(MIOS_ROOT="${_mios_root:-/}" /usr/bin/mios-toml-get --section build.float 2>/dev/null \
        | python3 -c 'import json,sys
d=json.load(sys.stdin).get("digest_mirrors") or {}
[print(f"{k}\t{v}") for k,v in d.items() if isinstance(v,str)]' 2>/dev/null || true)
    err_file=$(mktemp)
    shopt -s nullglob
    for q in /usr/share/containers/systemd/*.container /etc/containers/systemd/*.container; do
        img=$(awk -F= '/^Image=/{print $2; exit}' "$q" 2>/dev/null)
        [[ -n "$img" ]] || continue
        case "$img" in
            localhost/*)
                # Local builder outputs have no registry endpoint. Their own bake
                # stage validates them; never report a registry resolution here.
                printf '[SKIP] Registry digest for locally-built image %s\n' "$img"
                continue
                ;;
        esac
        inspected=$((inspected + 1))
        # The SSOT may request :latest from a registry that publishes only
        # release tags. Use the same policy resolver as the bound-image bake.
        if ! resolved=$(/usr/libexec/mios/mios-bake-plan latest-image "$img") || [[ -z "$resolved" ]]; then
            printf '[FAIL] Registry image %s could not resolve its floating release\n' "$img" >&2
            failed=$((failed + 1))
            continue
        fi
        via=""
        if ! digest=$(skopeo inspect --format '{{.Digest}}' "docker://${resolved}" 2>"$err_file"); then
            digest=""
            # A registry that refuses anonymous reads for rate (Docker Hub's
            # toomanyrequests from a shared build egress) has not said the tag
            # is missing. Ask the SSOT mirror of that registry for the same
            # tag; a manifest digest is content-addressed, so a match there is
            # the same image. Any other error still fails below.
            registry="${resolved%%/*}"
            mirror="${mirrors[$registry]:-}"
            if [[ -n "$mirror" ]] && grep -qi 'toomanyrequests' "$err_file"; then
                if digest=$(skopeo inspect --format '{{.Digest}}' "docker://${mirror}/${resolved#*/}" 2>/dev/null); then
                    via=" via ${mirror}"
                else
                    digest=""
                fi
            fi
        fi
        if [[ ! "$digest" =~ ^sha256:[0-9a-f]{64}$ ]]; then
            printf '[FAIL] Registry image %s has no verified SHA-256 digest\n' "$img" >&2
            failed=$((failed + 1))
            continue
        fi
        [[ -z "$via" ]] || printf '[INFO] Registry image %s rate-limited; digest read%s\n' "$img" "$via"
        record_version "quadlet:$(basename "$q" .container)" "$resolved" "${digest}${via}"
    done
    shopt -u nullglob
    rm -f "$err_file"
    [[ "$inspected" -gt 0 ]] || { _finding missing "No registry image digest subjects discovered"; return 125; }
    [[ "$failed" -eq 0 ]]
}

_post_log_chain() {
mkdir -p "$MIOS_LOG_DIR"
cp -v /var/log/dnf5.log* /var/log/hawkey.log "$MIOS_LOG_DIR/" 2>/dev/null || true

if [[ -f "$MIOS_VERSION_MANIFEST" ]]; then
    install -m 0644 "$MIOS_VERSION_MANIFEST" "$MIOS_VERSION_MANIFEST_FINAL"
    _row "  Version manifest: ${MIOS_VERSION_MANIFEST_FINAL} ($(wc -l < "$MIOS_VERSION_MANIFEST") rows)"
fi

{
    echo "# 'MiOS' ${VERSION_STR} Unified Build Log Chain"
    echo ""
    echo "# ====== build-time :latest -> observed-version manifest ======"
    if [[ -f "$MIOS_VERSION_MANIFEST" ]]; then
        cat "$MIOS_VERSION_MANIFEST"
    else
        echo ""
    fi
    for step_log in "$PROGRESS_DIR"/stage-*.log; do
        [[ -f "$step_log" ]] || continue
        echo ""
        echo "# ====== $(basename "$step_log") ======"
        cat "$step_log"
    done
    echo ""
    echo "# ====== mios-build.log ======"
    [[ -f "$BUILD_LOG" ]] && cat "$BUILD_LOG" || true
} > "$MIOS_BUILD_CHAIN_LOG"
cp "$MIOS_BUILD_CHAIN_LOG" "$MIOS_BUILD_LOG" 2>/dev/null || true

gzip -9f "$MIOS_BUILD_CHAIN_LOG" "$MIOS_BUILD_LOG" 2>/dev/null || true
gzip -9f "$MIOS_LOG_DIR"/dnf5.log* "$MIOS_LOG_DIR/hawkey.log" 2>/dev/null || true
_row "  Unified chain log: ${MIOS_BUILD_CHAIN_LOG}.gz"
_row "  Step count in chain: ${SCRIPT_COUNT}"

SBOM_ARTIFACTS_DIR="${MIOS_SHARE_DIR:-/usr/share/mios}/artifacts/sbom"
mkdir -p "$SBOM_ARTIFACTS_DIR" 2>/dev/null || true
MARKER_FILE="${SBOM_ARTIFACTS_DIR}/non-fatal-failures.json"
if [[ -d "$SBOM_ARTIFACTS_DIR" ]]; then
    if [[ ${#WARNED_JSON[@]} -gt 0 ]]; then
        (
            echo "["
            i=0
            len=${#WARNED_JSON[@]}
            for item in "${WARNED_JSON[@]}"; do
                i=$((i + 1))
                if [[ $i -eq $len ]]; then
                    echo "  $item"
                else
                    echo "  $item,"
                fi
            done
            echo "]"
        ) > "$MARKER_FILE"
    else
        echo "[]" > "$MARKER_FILE"
    fi
    _row "  Non-fatal failures marker: ${MARKER_FILE}"
fi
    return 0
}

_render_manpages_to_image() {
    local image_root="$1" image_prefix="$1" staging_root="$2" page_list rel destination
    if [[ "$image_root" == "/" ]]; then image_prefix=""; fi
    mkdir -p \
        "$staging_root/usr/share/mios" \
        "$staging_root/usr/share/doc/mios/manual" || return 1
    cp "$image_prefix/usr/share/mios/mios.toml" \
        "$staging_root/usr/share/mios/mios.toml" || return 1
    cp "$image_prefix/usr/share/mios/VERSION" \
        "$staging_root/usr/share/mios/VERSION" || return 1
    cp "$image_prefix/usr/share/doc/mios/manual/ch01-introduction-and-core-concepts.md" \
        "$staging_root/usr/share/doc/mios/manual/ch01-introduction-and-core-concepts.md" || return 1

    mios-gen render-manpages --root "$staging_root" --validate || return 1
    page_list="$(mios-gen render-manpages --root "$staging_root" --list)" || return 1
    [[ -n "$page_list" ]] || {
        echo "[FATAL] man page renderer returned an empty output list" >&2
        return 1
    }

    while IFS= read -r rel; do
        [[ -n "$rel" ]] || continue
        if [[ ! "$rel" =~ ^usr/share/man/man[0-9]+/mios[^/]*\.[0-9]+$ ]]; then
            echo "[FATAL] unsafe man page projection path: $rel" >&2
            return 1
        fi
        destination="$image_prefix/$rel"
        install -D -m 0644 "$staging_root/$rel" "$destination" || return 1
    done <<< "$page_list"
}

_post_finalize() {
$DNF_BIN "${DNF_SETOPT[@]}" clean all 2>/dev/null || true
rm -rf /var/cache/dnf /var/cache/libdnf5 /tmp/geist-font /tmp/*.tar* /tmp/*.rpm 2>/dev/null || true
# /usr/share/man is NOT wiped wholesale: MiOS renders its own pages there
# and the manual reader is meant to answer on the installed system.
# Upstream pages go; the MiOS ones stay. Only the numbered section
# directories are swept, so man-db's own data files are left alone --
# deleting those would break the reader while leaving the pages in place.
rm -rf /usr/share/info/* 2>/dev/null || true
find /usr/share/man/man[0-9]* -type f ! -name 'mios*' -delete 2>/dev/null || true
find /usr/share/man/man[0-9]* -type d -empty -delete 2>/dev/null || true
if ! command -v mios-gen >/dev/null 2>&1; then
    echo "[FATAL] mios-gen is required to render declared man pages during image bake" >&2
    exit 1
fi
local staging_root
staging_root="$(mktemp -d /tmp/mios-manpages.XXXXXX)" || {
    echo "[FATAL] could not create a private man page staging directory" >&2
    exit 1
}
_row " MANPAGES: Rendering in a private root and promoting declared pages"
if ! _render_manpages_to_image / "$staging_root"; then
    rm -rf -- "$staging_root" 2>/dev/null || true
    echo "[FATAL] man page staging, rendering, validation, or promotion failed during image bake" >&2
    exit 1
fi
rm -rf -- "$staging_root" 2>/dev/null || true
# The mios.7 projection reads its source chapter from /usr/share/doc/mios/manual.
# Remove docs only after rendering; the image does not ship the source manual.
rm -rf /usr/share/doc/* 2>/dev/null || true
rm -rf /usr/share/gnome/help/* /usr/share/help/* 2>/dev/null || true
rm -f /var/log/dnf5.log* /var/log/hawkey.log 2>/dev/null || true
rm -rf /run/ceph /run/cockpit /run/k3s /tmp/mios-step-*.log 2>/dev/null || true
rm -f /var/lib/systemd/random-seed /tmp/mios-build.log /tmp/mios-sbom-scan.spdx.json "$MIOS_VERSION_MANIFEST" 2>/dev/null || true
    return 0
}

_finding() {
    "$_miosd" build-progress --root "$_mios_root" --state "$PROGRESS_STATE" --event note --status "$1" --name "$2"
}

_run_stage() {
    local name=$1
    shift
    "$_miosd" build-progress --root "$_mios_root" --state "$PROGRESS_STATE" --event start --name "$name"
    SCRIPT_COUNT=$((SCRIPT_COUNT + 1))
    local step_log="${PROGRESS_DIR}/stage-${SCRIPT_COUNT}.log" rc tee_rc status
    local -a pipeline_status=()
    set +e
    _stage_child "$@" 2>&1 | tee "$step_log"
    pipeline_status=("${PIPESTATUS[@]}")
    set -e
    rc=${pipeline_status[0]}
    tee_rc=${pipeline_status[1]}
    status=pass
    if [[ "$tee_rc" -ne 0 ]]; then
        status=fail
        FAIL_LOG+=("${name}: log capture failed exit=${tee_rc}")
    elif [[ "$rc" -eq 125 ]]; then
        status=missing
    elif [[ "$rc" -ne 0 ]]; then
        if [[ "${PHASE_FATAL[$name]:-true}" == false ]]; then
            status=warn
            WARN_LOG+=("${name}: exit=${rc}")
            WARNED_JSON+=("{\"script\":\"${name}\",\"exit_code\":${rc}}")
        else
            status=fail
            FAIL_LOG+=("${name}: exit=${rc}")
        fi
    fi
    local -a _diag=()
    [[ "$status" == fail ]] && _diag=(--log "$step_log" --exit-code "$rc")
    "$_miosd" build-progress --root "$_mios_root" --state "$PROGRESS_STATE" --event result --name "$name" --status "$status" ${_diag[@]+"${_diag[@]}"}
    [[ "$status" != fail && "$status" != missing ]]
}

_stage_child() {
    # Functions execute in the pipeline's child shell. Enable errexit there so
    # a failing post-build gate cannot be overwritten by its final return.
    set -e
    "$@"
}

_run_script() {
    "$_miosd" build-phase --root "$_mios_root" --phase "$(basename "$1")"
}

[[ -n "$_miosd" ]] || { printf '[MISSING] Native build progress engine miosd is required\n' >&2; exit 1; }
PROGRESS_DIR="$(mktemp -d /tmp/mios-build-progress.XXXXXX)"
PROGRESS_STATE="${PROGRESS_DIR}/state.json"
POST_NAMES=()
POST_FUNCTIONS=()
declare -A POST_SEEN=()
_post_plan="$(MIOS_ROOT="$_mios_root" "$_miosd" build --post-list)"
while IFS=: read -r _name _action _extra; do
    [[ -n "$_name" && -z "$_extra" && -z "${POST_SEEN[$_name]+present}" ]] || { printf '[FAIL] Invalid or duplicate post-build identity: %s\n' "$_name" >&2; exit 1; }
    case "$_action" in
        bloat|package_health|invariants|libexec_tests|image_digests|log_chain|finalize) ;;
        *) printf '[FAIL] Unknown post-build action: %s\n' "$_action" >&2; exit 1 ;;
    esac
    if [[ -n "$_delta_from" ]]; then
        # Core already performed global removals and manual rendering.
        case "$_action" in bloat|finalize) continue ;; esac
    fi
    POST_NAMES+=("$_name")
    POST_FUNCTIONS+=("_post_${_action}")
    POST_SEEN[$_name]=true
    PHASE_FATAL[$_name]=true
done <<< "$_post_plan"
{
    for script in "${ALL_SCRIPTS[@]}"; do basename "$script"; done
    printf '%s\n' "${POST_NAMES[@]}"
} | "$_miosd" build-progress --root "$_mios_root" --state "$PROGRESS_STATE" --event init
_progress_owner=$BASHPID
_progress_exit() {
    local result=$?
    [[ "$BASHPID" == "$_progress_owner" && "${CURL_HOME:-}" == /tmp/mios-curl-home.* ]] && rm -rf -- "$CURL_HOME"
    if [[ "$BASHPID" == "$_progress_owner" && "$result" -ne 0 ]]; then
        "$_miosd" build-progress --root "$_mios_root" --state "$PROGRESS_STATE" --event finish || true
    fi
}
trap _progress_exit EXIT
printf '[BUILD] MiOS %s | base %s | started %s | log %s | receipt %s\n' "$VERSION_STR" "$_base_image" "$(date -u '+%Y-%m-%dT%H:%M:%SZ')" "$BUILD_LOG" "$PROGRESS_STATE"
for script in "${ALL_SCRIPTS[@]}"; do _run_stage "$(basename "$script")" _run_script "$script"; done
if [[ -n "$_delta_from" ]]; then
    # These are output records, not a second pass over the phase registry.
    (
        source "$SCRIPT_DIR/88-finalize.sh"
        for record in /usr/lib/mios/version /usr/lib/os-release; do
            mios_finalize_record_profile "$record" "$_requested_profile"
        done
        if [[ -x /usr/libexec/mios/mios-dock-app-inventory ]]; then
            /usr/libexec/mios/mios-dock-app-inventory --capture-bundle --source-root "$_build_root"
        fi
        source "$SCRIPT_DIR/90-generate-sbom.sh"
        mios_scan_image_sbom "${MIOS_SHARE_DIR:-/usr/share/mios}/artifacts/sbom" "$VERSION_STR" /tmp/mios-sbom-scan.spdx.json
    )
fi
for i in "${!POST_NAMES[@]}"; do _run_stage "${POST_NAMES[$i]}" "${POST_FUNCTIONS[$i]}"; done

_fail_report "${FAIL_LOG[@]+"${FAIL_LOG[@]}"}"
_warn_report "${WARN_LOG[@]+"${WARN_LOG[@]}"}"
"$_miosd" build-progress --root "$_mios_root" --state "$PROGRESS_STATE" --event finish

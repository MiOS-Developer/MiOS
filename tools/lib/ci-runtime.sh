#!/usr/bin/env bash
# AI-hint: Shared container-runtime, registry and image helpers for the workflows, so both publishers execute one implementation.
# AI-related: .github/workflows/mios-ci.yml, .forgejo/workflows/build-mios.yml, tools/lib/userenv.sh
#
# Every function here replaced a block that had been pasted into two or more
# workflow steps. The registry-name validation existed four times, the storage
# configuration twice, the label verification twice, and the version parse three
# times; the copies had already diverged. Source this instead.
#
# shellcheck shell=bash

mios_ci_prepare_storage() {
    mios_ci_require_host_cpus "${1:-.}" || return
    sudo mkdir -p /etc/containers /mnt/tmp
    printf '%s\n' \
        '[storage]' \
        'driver = "overlay"' \
        'graphroot = "/mnt/containers-storage"' \
        'runroot = "/run/containers/storage"' \
        '[storage.options.overlay]' \
        'mountopt = "nodev"' | sudo tee /etc/containers/storage.conf >/dev/null
    sudo rm -rf /var/lib/containers/storage /run/containers/storage /mnt/containers-storage
    rm -rf "${HOME}/.local/share/containers/storage" 2>/dev/null || true
    sudo podman system reset -f || true
}

# Print the registry host the SSOT publishes to, or fail with the reason.
#
# MIOS_IMAGE_NAME is resolved from mios.toml, so an empty or host-less value is
# a broken SSOT rather than a workflow typo, and saying which of the two it is
# saves the reader a round trip.
mios_ci_registry_host() {
    local root="${1:-.}"
    # shellcheck source=/dev/null
    source "${root}/tools/lib/userenv.sh"
    if [[ -z "${MIOS_IMAGE_NAME:-}" ]]; then
        echo "MIOS_IMAGE_NAME resolved empty from the SSOT" >&2
        return 1
    fi
    if [[ "$MIOS_IMAGE_NAME" != */* ]]; then
        echo "MIOS_IMAGE_NAME must carry a registry host, got '${MIOS_IMAGE_NAME}'" >&2
        return 1
    fi
    printf '%s\n' "${MIOS_IMAGE_NAME%%/*}"
}

# Print the image tag: VERSION, a UTC timestamp and the short commit.
#
# VERSION must reduce to one token. Comment lines and whitespace are stripped
# because a multi-line value writes a bare line to the step output file, which
# the runner rejects as an invalid format rather than as a bad version.
mios_ci_version() {
    local root="${1:-.}" ver
    ver="$(grep -vE '^[[:space:]]*#' "${root}/VERSION" 2>/dev/null | tr -d '[:space:]')"
    printf '%s\n' "${ver:-0.0.0}"
}

mios_ci_image_tag() {
    local root="${1:-.}" ver sha ts
    ver="$(mios_ci_version "$root")"
    sha="$(git -C "$root" rev-parse --short=12 HEAD)"
    ts="$(date -u +%Y%m%d-%H%M%S)"
    printf '%s\n' "${ver#v}-${ts}-${sha}"
}

mios_ci_verify_bootc_labels() {
    local image="${1:-localhost/mios:latest}" label value
    for label in containers.bootc ostree.bootable; do
        value="$(sudo podman image inspect "$image" \
                 --format "{{ index .Config.Labels \"${label}\" }}" 2>/dev/null)"
        if [[ "$value" != "1" ]]; then
            echo "${image} carries ${label}='${value:-<unset>}', expected 1" >&2
            return 1
        fi
    done
    echo "${image}: containers.bootc=1 ostree.bootable=1"
}

# Every CI producer shares the vendor CPU floor and the runner's effective limits.
mios_ci_require_host_cpus() {
    local root="${1:?usage: mios_ci_require_host_cpus ROOT}"
    MIOS_DRIFT_ROOT="$root" MIOS_ROOT="$root" python3 "$root/tools/ci-suites.py" --require-host-cpus
}

mios_ci_require_cpus() {
    local root="${1:?usage: mios_ci_require_cpus ROOT ALLOCATION}" requested="${2-}"
    MIOS_DRIFT_ROOT="$root" MIOS_ROOT="$root" python3 "$root/tools/ci-suites.py" --require-cpus "$requested"
}

# Test configured repositories from the producer namespace, not the host.
# On WSL, host HTTPS can work while the isolated rootful bridge has no egress.
# Keep DNF's normal repository/signature policy; bound this first metadata
# transaction so unavailable transport fails before downloading toolchains.
mios_ci_require_portal_repo_access() {
    timeout --kill-after=5s 60s dnf --setopt=timeout=5 --setopt=retries=1 --refresh makecache || {
        echo "Portal producer: configured repository metadata unavailable in the private network namespace; repair its approved egress before retrying (host connectivity is not sufficient)" >&2
        return 1
    }
}

# Verify downloaded bytes in the producer's development userspace. Ubuntu's
# Pillow/zlib emits different PNG/ICO bytes; source binding must stay byte exact.
# A unique builder container name per run. A fixed name collided with any
# container already holding it (another build, or a stopped one left behind),
# and the run failed with "name already in use" (exit 125). The
# podman-MiOS-DEV- prefix keeps the dev-builder identity other tools match.
mios_ci_container_name() {
    printf 'podman-MiOS-DEV-%s-%s-%s\n' "$1" "$(date -u +%Y%m%dT%H%M%SZ)" "$$"
}

# Prints a static PROGRAM that has TOOL, a tool of its `run` list: the given one, this checkout's, or
# the installed one. Without any, it is built here, in WORKSPACE.
mios_ci_program() {
    local root="$1" workspace="$2" program="$3" tool="$4" given="$5" installed="$6" target bin built
    target="$(uname -m)-unknown-linux-musl"
    built="$root/$workspace/target/$target/release/$program"
    for bin in "$given" "$built" "$installed"; do
        [[ -x "$bin" ]] && tr ' |' '\n\n' < <("$bin" run 2>&1) | grep -xF -- "$tool" >/dev/null || continue
        readlink -f -- "$bin"
        return
    done
    (
        cd "$root"
        rustup target add "$target"
        cargo build --locked --release --manifest-path "$workspace/Cargo.toml" \
            --target "$target" --target-dir "$workspace/target" -p "$program"
    ) >&2 || { echo "The Portal build needs $program, and it did not build" >&2; return 1; }
    readlink -f -- "$built"
}

# The Portal's staging tools are compiled into miosd.
mios_ci_miosd() {
    mios_ci_program "${1:?usage: mios_ci_miosd ROOT}" src/mios-rs miosd mios-portal-tree \
        "${MIOS_MIOSD_BIN:-}" /usr/bin/miosd
}

# The Portal's server is agent-pipe, a tool of mios-agent-relay.
mios_ci_relay() {
    mios_ci_program "${1:?usage: mios_ci_relay ROOT}" tools/native mios-agent-relay mios-agent-pipe \
        "${MIOS_NATIVE_BIN_DIR:-/nonexistent}/mios-agent-relay" /usr/libexec/mios/mios-agent-relay
}

# Runs COMMAND under the heavy lock while agent-pipe, the program RELAY, serves the Portal at URL, and
# ends as COMMAND did. The browser smoke opens that URL, and a CI machine has no gateway service.
mios_ci_with_portal() (
    set -euo pipefail
    [[ "$#" -ge 4 ]] || { echo "usage: mios_ci_with_portal RELAY URL LOCK COMMAND [ARG...]" >&2; exit 2; }
    relay="$1"
    url="$2"
    shift 2
    [[ "$url" =~ ^http://localhost:([1-9][0-9]*)(/.*)?$ ]] || {
        echo "Portal smoke requires its configured localhost HTTP endpoint" >&2; exit 1;
    }
    port="${BASH_REMATCH[1]}"
    limit="$("${BASH_SOURCE[0]%/*}/../../usr/libexec/mios/mios-toml-get" ci suite_timeout_s)"
    [[ "$limit" =~ ^[1-9][0-9]*$ ]] || { echo "[ci].suite_timeout_s is not a number of seconds" >&2; exit 1; }
    source "${BASH_SOURCE[0]%/*}/../../usr/lib/mios/heavy-lock.sh"
    state="$(mktemp -d)"
    server="" work=""
    # shellcheck disable=SC2329 # called by the trap
    stop() {
        local pid
        for pid in $work $server; do kill -- "-$pid" 2>/dev/null || true; done
        for pid in $work $server; do wait "$pid" 2>/dev/null || true; done
        rm -rf "$state"
    }
    trap stop EXIT
    # Each of the two gets its own process group, so that its children end with it.
    set -m
    # No database is there, and a busy build machine must not answer the smoke with "throttled".
    MIOS_PORTS_AGENT_PIPE="$port" MIOS_BIND_HOST=127.0.0.1 MIOS_AGENT_PIPE_SOCKET="$state/socket" \
        MIOS_PGVECTOR_ENABLE=0 MIOS_PSI_ENABLE=false "$relay" run mios-agent-pipe >"$state/log" 2>&1 &
    server=$!
    # The socket opens after the port, so an answer on it says that the port is this server's own.
    for ((end = SECONDS + limit; ; )); do
        ! curl -sS -o /dev/null --max-time 5 --unix-socket "$state/socket" http://localhost/health 2>/dev/null || break
        kill -0 "$server" 2>/dev/null && ((SECONDS < end)) || {
            tail -n 30 "$state/log" >&2
            echo "Portal server did not start on its endpoint $url" >&2
            exit 1
        }
        sleep 0.2
    done
    page="$(curl -sS --noproxy '*' --max-time "$limit" -L -o /dev/null -w '%{http_code} %{content_type}' "$url")"
    [[ "$page" = "200 text/html"* ]] || { echo "Portal endpoint did not serve its HTML page: $page" >&2; exit 1; }
    echo "Portal smoke backend ready at $url"
    mios_heavy_lock_exec "$@" &
    work=$!
    rc=0
    wait -n -p ended "$server" "$work" || rc=$?
    [[ "$ended" = "$work" ]] || {
        tail -n 30 "$state/log" >&2
        echo "Portal server exited during the build or smoke" >&2
        exit 1
    }
    exit "$rc"
)

mios_ci_verify_portal() (
    set -euo pipefail
    local root run image config miosd
    root="$(cd "${1:-.}" && pwd)"
    run="$(cd "${2:?usage: mios_ci_verify_portal ROOT RUN_DIR}" && pwd)"
    image="$(python3 "$root/tools/ci-suites.py" --fedora-image)"
    config="$(python3 - "$root/usr/share/mios/mios.toml" <<'PY'
import shlex, sys, tomllib
with open(sys.argv[1], "rb") as source:
    data = tomllib.load(source)
builder = data["desktop"]["portal"]["builder"]
# These are the verifier's imports, selected from the declared producer set.
packages = ["python3", "python3-pillow"]
if not all(package in builder["packages"] for package in packages):
    raise SystemExit("Portal builder must declare the Python/Pillow verifier dependencies")
for key, value in (
    ("PV_CPUS", data["bootstrap"]["dev_vm"]["minimum_cpus"]),
    ("PV_MEMORY", builder["scope_memory_max"]),
    ("PV_PACKAGES", " ".join(packages)),
):
    print(f"{key}={shlex.quote(str(value))}")
PY
)"
    eval "$config"
    mios_ci_require_cpus "$root" "$PV_CPUS"
    miosd="$(mios_ci_miosd "$root")"
    # Every mount is read-only; the complete original verify-run still checks
    # the package digest, source-derived branding, overlay, and smoke receipts.
    sudo podman run --rm --name "$(mios_ci_container_name portal-verify)" --user 0:0 \
        --cpus "$PV_CPUS" --memory "$PV_MEMORY" --memory-swap "$PV_MEMORY" \
        -v "$root:/ctx:ro" -v "$run:/run/mios-portal:ro" \
        -v "$miosd:/usr/bin/miosd:ro" --workdir /ctx \
        -e MIOS_PORTAL_VERIFY_PACKAGES="$PV_PACKAGES" \
        -e MIOS_THEME_ROOT=/ctx -e MIOS_TOML_ROOT=/ctx \
        -e MIOS_VENDOR_TOML=/ctx/usr/share/mios/mios.toml \
        -e MIOS_HOST_TOML=/nonexistent -e MIOS_USER_TOML=/nonexistent \
        --entrypoint /bin/bash "$image" --noprofile --norc -c '
            set -euo pipefail
            set -f
            # shellcheck disable=SC2086
            dnf install -y --setopt=install_weak_deps=False $MIOS_PORTAL_VERIFY_PACKAGES
            python3 -c "import PIL, zlib; print(\"Portal verifier:\", PIL.__version__, zlib.ZLIB_RUNTIME_VERSION)"
            exec ./tools/lib/miosd.sh mios-portal-tree verify-run --run /run/mios-portal
        '
)

# Build Portal once in the bounded development environment. The image bake consumes
# only stage-run's verified deliverable; no Gecko source/compiler enters that bake.
mios_ci_build_portal() (
    set -euo pipefail
    local root state image overlay ts config bootstrap_packages icon_source workspace miosd relay
    root="$(cd "${1:-.}" && pwd)"
    # The source context uses the same internal path as the OCI build. A host
    # /home path cannot be a mount target before ostree tmpfiles creates /var/home.
    workspace=/ctx
    state="${2:?usage: mios_ci_build_portal ROOT STATE_DIR}"
    [[ ! -e "$state" ]] || { echo "Portal build state already exists: $state" >&2; exit 1; }
    image="$(python3 "$root/tools/ci-suites.py" --fedora-image)"
    # Read only vendor data: runner state must never inherit an operator's secrets.
    config="$(MIOS_TOML_ROOT="$root" MIOS_VENDOR_TOML="$root/usr/share/mios/mios.toml" MIOS_HOST_TOML=/nonexistent \
        MIOS_USER_TOML=/nonexistent "$root/usr/libexec/mios/mios-portal-build" config)"
    eval "$config"
    mios_ci_require_cpus "$root" "${PB_CPUS:-}"
    miosd="$(mios_ci_miosd "$root")"
    relay="$(mios_ci_relay "$root")"
    mkdir -p "$state"
    state="$(cd "$state" && pwd)"
    # Buildah context-overlay upper/work stays on the runner filesystem.
    mkdir -m 1777 "$state/tmp"
    overlay="$state/paths.toml"
    # Nested commands reuse the private development container's working network
    # instead of a second bridge/resolver boundary. Its outer isolation stays put.
    # Buildah's OCI RUN also lacks a systemd bus; both defaults are CI-local.
    printf '%s\n' '[containers]' 'netns = "host"' \
        '[engine]' 'cgroup_manager = "cgroupfs"' >"$state/containers.conf"
    [[ "$PB_ICON_SRC" = /* && "$PB_ICON_SRC" != *"/../"* ]] || {
        echo "Portal icon must be an absolute checkout path" >&2; exit 1;
    }
    icon_source="$root$PB_ICON_SRC"
    [[ -f "$icon_source" ]] || { echo "Portal icon not found: $icon_source" >&2; exit 1; }
    bootstrap_packages="$(python3 - "$root/usr/share/mios/mios.toml" <<'PY'
import sys, tomllib
with open(sys.argv[1], "rb") as source:
    data = tomllib.load(source)
assert "podman" in data["packages"]["devcontainer"]["pkgs"]
print(" ".join(dict.fromkeys([*data["desktop"]["portal"]["builder"]["packages"], "podman"])))
PY
)"
    python3 - "$root" "$overlay" "$workspace" <<'PY'
import json, sys, tomllib
from pathlib import Path
root, output, workspace = Path(sys.argv[1]), Path(sys.argv[2]), Path(sys.argv[3])
data = tomllib.loads((root / "usr/share/mios/mios.toml").read_text())
builder = data["desktop"]["portal"]["builder"]
paths = {
    "containerfile_dir": str(workspace / builder["containerfile_dir"].lstrip("/")),
    "product_tree": str(workspace / builder["product_tree"].lstrip("/")),
}
output.write_text("[desktop.portal.builder]\n" + "".join(f"{k} = {json.dumps(v)}\n" for k, v in paths.items()))
PY
    # Existing containers belong to their owners: a name collision fails instead
    # of stopping an unrelated build.
    # The builder is privileged (nested podman), so /proc/sys, /sys and
    # binfmt_misc are the HOST's. Units that write kernel-global state are
    # masked here: on a WSL host systemd-binfmt resets binfmt_misc and wipes
    # WSLInterop (Windows interop dies), and its stop removes the host's qemu
    # entries; sysctl, udev and modules-load would retune the host the same way.
    host_masks=()
    for u in systemd-binfmt.service proc-sys-fs-binfmt_misc.automount proc-sys-fs-binfmt_misc.mount \
        systemd-sysctl.service systemd-modules-load.service systemd-udevd.service \
        systemd-udevd-control.socket systemd-udevd-kernel.socket systemd-udev-trigger.service \
        systemd-udev-settle.service systemd-hwdb-update.service; do
        host_masks+=(-v "/dev/null:/etc/systemd/system/$u:ro")
    done
    builder_name="$(mios_ci_container_name portal-build)"
    sudo podman run --detach --name "$builder_name" --privileged --user 0:0 \
        "${host_masks[@]}" \
        --cgroupns private --systemd always --memory "$PB_SCOPE_MEM" \
        --memory-swap "$PB_SCOPE_MEM" --cpus "$PB_CPUS" \
        -v "$root:$workspace:rw" -v "$state:/var/lib/mios-build:rw" \
        -v "$state/tmp:/var/tmp:rw" -v "$icon_source:$PB_ICON_SRC:ro" \
        -v "$miosd:/usr/bin/miosd:ro" \
        -v "$relay:/usr/libexec/mios/mios-agent-relay:ro" \
        --workdir "$workspace" --entrypoint /sbin/init "$image"
    trap 'sudo podman rm --force "$builder_name" >/dev/null' EXIT
    ts="$(date -u +%Y%m%dT%H%M%SZ)"
    sudo podman exec \
        -e CONTAINERS_CONF_OVERRIDE=/var/lib/mios-build/containers.conf \
        -e MIOS_PORTAL_BOOTSTRAP_PACKAGES="$bootstrap_packages" \
        -e MIOS_VENDOR_TOML="$workspace/usr/share/mios/mios.toml" \
        -e MIOS_HOST_TOML=/var/lib/mios-build/paths.toml \
        -e MIOS_USER_TOML=/nonexistent \
        -e MIOS_THEME_ROOT="$workspace" -e MIOS_TOML_ROOT="$workspace" \
        -e MIOS_PORTAL_BUILD_SCOPED=1 -e MIOS_PORTAL_BUILD_TS="$ts" \
        -e XDG_RUNTIME_DIR=/run/mios-portal-build \
        "$builder_name" bash --noprofile --norc -c '
            set -euo pipefail
            # No cgroup writes from here: the container --memory cap above is
            # the build cap (MIOS_PORTAL_BUILD_SCOPED=1 skips the inner scope),
            # and moving this shell or writing cgroup.subtree_control froze a
            # host logind (Dec 12) under a privileged builder.
            mkdir -p /run/systemd/system
            for u in systemd-tmpfiles-setup.service systemd-tmpfiles-clean.service systemd-tmpfiles-clean.timer; do
                ln -sf /dev/null "/run/systemd/system/$u"
            done
            systemctl daemon-reload 2>/dev/null || true
            systemctl stop systemd-tmpfiles-setup.service systemd-tmpfiles-clean.timer systemd-tmpfiles-clean.service 2>/dev/null || true
            systemd-tmpfiles --create --prefix=/var/home --prefix=/var/roothome \
                --prefix=/var/opt --prefix=/var/srv --prefix=/var/mnt --prefix=/var/usrlocal
            # The canonical builder table supplies its dependencies. Podman is
            # the development environment runtime from the existing package set.
            set -f
            # No Python is assumed in the machine OS before this install.
            source ./tools/lib/ci-runtime.sh
            mios_ci_require_portal_repo_access
            # shellcheck disable=SC2086
            dnf install -y --setopt=install_weak_deps=False $MIOS_PORTAL_BOOTSTRAP_PACKAGES
            mkdir -p /var/lib/mios-build/portal /var/lib/mios-build/artifacts/mios-portal "$XDG_RUNTIME_DIR"
            config="$(./usr/libexec/mios/mios-portal-build config)"
            eval "$config"
            free_gb=$(( $(df --output=avail -k /var/lib/mios-build/portal | tail -1) / 1024 / 1024 ))
            [[ "$free_gb" -ge "$PB_MIN_FREE_GB" ]] || { echo "Portal requires $PB_MIN_FREE_GB GB free" >&2; exit 1; }
            # Report the cgroup v2 delegation the memory-capped scope inherits,
            # so a scope without memory.max is diagnosable from the CI log.
            for f in /sys/fs/cgroup/cgroup.controllers /sys/fs/cgroup/cgroup.subtree_control \
                /sys/fs/cgroup/system.slice/cgroup.controllers /sys/fs/cgroup/system.slice/cgroup.subtree_control; do
                echo "portal-cgroup $f: $(cat "$f" 2>&1 || true)"
            done
            echo "portal-cgroup systemd: $(systemctl --version 2>&1 | head -n 1 || true); exec shell: $(sed -n s/^0:://p /proc/self/cgroup)"
            systemd-run --scope --quiet --collect -p MemoryMax="$PB_SCOPE_MEM" -p Delegate=yes \
                sh -c "c=/sys/fs/cgroup\$(sed -n s/^0:://p /proc/self/cgroup); echo portal-cgroup probe \$c: \$(ls \$c | tr \"\\n\" \" \")" || true
            mios_ci_with_portal /usr/libexec/mios/mios-agent-relay "$PB_PORTAL_URL" "$PB_LOCK" \
                systemd-run --scope --quiet --collect \
                -p MemoryMax="$PB_SCOPE_MEM" -p MemorySwapMax="$PB_SCOPE_SWAP" -p Delegate=yes \
                ./usr/libexec/mios/mios-portal-build build
            ./tools/lib/miosd.sh mios-portal-tree stage-run \
                --run "/var/lib/mios-build/artifacts/mios-portal/$MIOS_PORTAL_BUILD_TS" \
                --out "$PWD/.staged-portal"
        '
    sudo chown -R "$(id -u):$(id -g)" "$root/.staged-portal"
)


# Verify the actual source-matched MiOS payload before publishing it for Dev
# Containers. Execute the wrapper's exact account RUN inside a private MiOSDEV
# container; no sidecars, services, devices or remote lifecycle actions start.
mios_ci_verify_devcontainer_account() (
    set -euo pipefail
    local root image state expected config cpus limit user container observed
    [[ "$#" = 3 ]] || { echo "usage: mios_ci_verify_devcontainer_account ROOT IMAGE STATE_DIR" >&2; exit 2; }
    root="$(cd "$1" && pwd)"
    image="$2"
    state="$3"
    [[ -n "$image" && ! -e "$state" ]] || { echo "Image is empty or devcontainer smoke state already exists: $state" >&2; exit 1; }
    expected="$(git -C "$root" rev-parse --verify 'HEAD^{commit}')"
    git -C "$root" diff --quiet --no-ext-diff HEAD -- || {
        echo "Tracked checkout changes prevent verified image publication" >&2; exit 1;
    }
    config="$(python3 - "$root" <<'PY'
import json, re, sys, tomllib
from pathlib import Path
root = Path(sys.argv[1])
data = tomllib.loads((root / "usr/share/mios/mios.toml").read_text())
doc = json.loads((root / ".devcontainer/devcontainer.json").read_text())
# Attach selects the image's own USER (the account its build created), never a
# devcontainer.json literal that a container built for another identity lacks.
assert "remoteUser" not in doc, "devcontainer.json must not name a remoteUser"
user = doc["build"]["args"]["MIOS_IDENTITY_USERNAME"]
assert user == data["identity"]["username"]
assert isinstance(user, str) and re.fullmatch(r"[a-z_][a-z0-9_-]*", user) and user != "root"
containerfile = (root / ".devcontainer/Containerfile").read_text()
users = re.findall(r"(?m)^USER (.*)$", containerfile)
assert users and users[-1] == "${MIOS_IDENTITY_USERNAME:-1000}", \
    "Containerfile must end as USER ${MIOS_IDENTITY_USERNAME:-1000}, the account its build created"
cpus, limit = data["bootstrap"]["dev_vm"]["minimum_cpus"], data["ci"]["suite_timeout_s"]
assert type(cpus) is int and cpus >= 4 and type(limit) is int and limit > 0
print(cpus, limit, user)
PY
)"
    read -r cpus limit user <<<"$config"
    mios_ci_require_cpus "$root" "$cpus"
    mkdir -m 0700 "$state"
    state="$(cd "$state" && pwd)"
    python3 - "$root/.devcontainer/Containerfile" "$state/account-wiring.sh" <<'PY'
import re, sys
from pathlib import Path
text = Path(sys.argv[1]).read_text()
runs = re.findall(r"(?ms)^RUN (.*?)(?=^RUN |^ENV |\Z)", text)
account_runs = [run for run in runs if "/usr/libexec/mios/mios-toml-get" in run
                and "/usr/libexec/mios/mios-subuid-alloc" in run]
if len(account_runs) != 1:
    raise SystemExit("devcontainer smoke requires exactly one account provisioning RUN instruction")
Path(sys.argv[2]).write_text(account_runs[0].replace("\\\n", " "))
PY
    # Set the cleanup trap only after successful creation. A name collision
    # belongs to its owner and must never remove that participant's container.
    container="$(sudo podman create --pull=never \
        --name podman-MiOS-DEV-mios-devcontainer-account --user 0:0 \
        --cpus "$cpus" --network none --ulimit core=0:0 \
        -v "$state:/run/mios-devcontainer-smoke:ro" \
        --entrypoint /usr/bin/sleep "$image" "$limit")"
    trap 'sudo podman rm --force "$container" >/dev/null' EXIT
    timeout "$limit" sudo podman start "$container" >/dev/null
    observed="$(sudo podman exec "$container" /usr/bin/cat /usr/share/mios/source-revision)"
    [[ "$observed" = "$expected" ]] || {
        echo "MiOS image source revision does not match the checkout; refusing publication" >&2; exit 1;
    }
    observed="$(sudo podman exec "$container" /usr/bin/cat /usr/share/mios/source-state)"
    [[ "$observed" = clean ]] || {
        echo "MiOS image was built from tracked source changes; refusing publication" >&2; exit 1;
    }
    timeout "$limit" sudo podman exec -e "MIOS_IDENTITY_USERNAME=$user" \
        "$container" /bin/bash /run/mios-devcontainer-smoke/account-wiring.sh
    # These expressions must expand in the target container as the selected user.
    # shellcheck disable=SC2016
    timeout "$limit" sudo podman exec --user "$user" "$container" /bin/bash -c '
        set -euo pipefail
        test "$(id -u)" = 1000
        account_home="$(getent passwd "$(id -u)" | cut -d: -f6)"
        test -d "$account_home"
        test -w /workspaces
        sudo -n /usr/bin/true
    '
    printf 'source_revision=%s\nremote_user=%s\nuid=1000\n' "$expected" "$user" >"$state/verified-account.txt"
    echo "MiOS source revision and devcontainer account smoke verified"
)

#!/usr/bin/env bash
# AI-hint: Stages the verified MiOS-Portal browser as .staged-portal/, the part of the image build context that is not in git, and builds it first on a machine that has none.
# AI-related: Containerfile, Justfile, usr/libexec/mios/mios-build-driver, usr/libexec/mios/mios-portal-tree, tools/lib/ci-runtime.sh
# usage: tools/stage-portal.sh
# MIOS_PORTAL_ARTIFACT_DIR names the builder run to use; without it, the newest run under
# [desktop.portal.builder].artifact_root, as long as it matches this source.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
[[ ! -e .staged-portal && ! -L .staged-portal ]] || { echo "[FAIL] .staged-portal output already exists" >&2; exit 3; }
stage_run() { python3 -I usr/libexec/mios/mios-portal-tree stage-run --run "$1" --out .staged-portal; }

if [[ -n "${MIOS_PORTAL_ARTIFACT_DIR:-}" ]]; then
    stage_run "$MIOS_PORTAL_ARTIFACT_DIR"
    exit
fi
artifacts="$(MIOS_VENDOR_TOML="$PWD/usr/share/mios/mios.toml" usr/libexec/mios/mios-toml-get desktop.portal.builder artifact_root)"
run="$(find "$artifacts" -mindepth 1 -maxdepth 2 -name manifest.json -printf '%h\n' 2>/dev/null | sort | tail -n1 || true)"
if [[ -n "$run" ]] && stage_run "$run"; then exit; fi

echo "[stage-portal] no Portal build matches this source; building it now" >&2
# The builder userspace [ci.fedora].image is a mirror of a public image: a machine without access to
# the mirror takes the original.
image="$(python3 tools/ci-suites.py --fedora-image)"
if ! sudo podman image exists "$image" && ! sudo podman pull --quiet "$image"; then
    original="$(usr/libexec/mios/mios-toml-get --vendor image machine_os_repo):$(usr/libexec/mios/mios-toml-get --vendor image machine_os_tag)"
    sudo podman pull --quiet "$original"
    sudo podman tag "$original" "$image"
fi
source tools/lib/ci-runtime.sh
state="$(mktemp -d /var/tmp/mios-portal-build.XXXXXX)"
trap 'sudo rm -rf -- "$state"' EXIT
mios_ci_build_portal . "$state/build"

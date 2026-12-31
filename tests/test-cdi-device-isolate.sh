#!/usr/bin/env bash
# AI-hint: On a machine with two GPUs: a rootless container given one GPU cannot open the other. Everything else is in src/mios-rs/mios-tests/src/audio_video_gpu/cdi.rs.
# AI-doc: usr/share/doc/mios/manual/ch20-container-device-interface-plumbing.md
set -euo pipefail

skip() { echo "not checked: $1"; exit 0; }

command -v podman >/dev/null || skip "no podman"
timeout 5 podman info >/dev/null 2>&1 || skip "podman cannot start containers here"
grep -q cgroup2 /proc/mounts || skip "no cgroup v2"

shopt -s nullglob
checked=0
for pattern in '/dev/nvidia[0-9]*' '/dev/dri/renderD[0-9]*'; do
    # shellcheck disable=SC2206  # the pattern must expand
    gpus=($pattern)
    [[ ${#gpus[@]} -ge 2 ]] || continue
    checked=1
    code=0
    said=$(podman run --rm --device "${gpus[0]}" alpine cat "${gpus[1]}" 2>&1) || code=$?
    if [[ $code -eq 0 || ! $said =~ (Operation\ not\ permitted|Permission\ denied|No\ such\ (device|file)) ]]; then
        echo "a container given ${gpus[0]} reached ${gpus[1]} (exit $code): $said" >&2
        exit 1
    fi
    echo "a container given ${gpus[0]} cannot open ${gpus[1]}"
done
[[ $checked -eq 1 ]] || skip "fewer than two GPUs of one kind"

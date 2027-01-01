#!/bin/sh
# AI-hint: TuneD [script] hook of the mios-host-powersave profile: caps each NVIDIA GPU at gpu_power_pct of its default power limit while the profile is active, then restores the default.
# AI-related: usr/share/mios/mios.toml [host.tuning.profiles.mios-host-powersave], usr/libexec/mios/mios-thermald, src/mios-rs/mios-tests/src/units_and_boot/performance.rs
case $1 in start) pct=${TUNED_gpu_power_pct:?} ;; stop) pct=100 ;; *) exit 0 ;; esac
command -v nvidia-smi >/dev/null || exit 0
nvidia-smi --query-gpu=index,power.default_limit --format=csv,noheader,nounits | while IFS=', ' read -r gpu watts; do
    case $watts in [0-9]*) nvidia-smi -i "$gpu" -pl "$((${watts%.*} * pct / 100))" ;; esac
done

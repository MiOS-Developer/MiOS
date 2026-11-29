#!/bin/bash
# AI-hint: Existing WSL heavy guard, reading admission and running limits through the native layered SSOT resolver. Sourced, not run: `mios-gpu-passthrough --heavy-guard check|watch` is its entry point.
# AI-related: usr/libexec/mios/mios-gpu-passthrough, usr/share/mios/mios.toml [wsl2.dev_vm.heavy_resource_guard], tests/test-heavy-resource-guard.py
# AI-functions: load_config, check_start, watch_running, main

set -uo pipefail
UNIT=mios-llm-heavy.service
log() { echo "mios-heavy-resource-gate: $*"; logger -t mios-heavy-resource-gate "$*" 2>/dev/null || true; }

load_config() {
    local config values
    config="$(/usr/bin/mios-toml-get --section wsl2.dev_vm.heavy_resource_guard)" || {
        log 'HELD: native resource configuration could not be read'; return 1;
    }
    values="$(/usr/bin/jq -er '
        def positive_integer: type == "number" and (tostring | test("^[1-9][0-9]*$")) and . <= 2147483647;
        ["windows_start_min_mib", "windows_run_min_mib", "wsl_start_min_mib", "wsl_run_min_mib",
         "vram_start_min_mib", "poll_interval_seconds", "start_stable_samples", "run_low_samples",
         "probe_timeout_seconds", "start_sample_interval_seconds"] as $keys |
        if .enabled != true then error("admission disabled") else . end |
        . as $cfg |
        if all($keys[]; . as $key | $cfg[$key] | positive_integer)
           and (.windows_start_min_mib >= .windows_run_min_mib)
           and (.wsl_start_min_mib >= .wsl_run_min_mib)
           and (.windows_probe_python | type == "string" and length > 0 and (test("[\\t\\r\\n]") | not))
           and (.windows_probe_script | type == "string" and length > 0 and (test("[\\t\\r\\n]") | not))
        then ([$keys[] as $key | $cfg[$key]] + [.windows_probe_python, .windows_probe_script]) | map(tostring) | join("\t")
        else error("resource settings must be complete positive integers with start >= run and configured probe paths") end
    ' <<< "$config")" || { log 'HELD: invalid resource guard configuration'; return 1; }
    IFS=$'\t' read -r MIN_WIN_START_MIB MIN_WIN_RUN_MIB MIN_WSL_START_MIB MIN_WSL_RUN_MIB \
        MIN_VRAM_START_MIB INTERVAL_S START_SAMPLES STRIKES PROBE_TIMEOUT_S START_INTERVAL_S WIN_PYTHON WIN_SCRIPT <<< "$values"
}

win_avail() { timeout --signal=KILL "$PROBE_TIMEOUT_S" "$WIN_PYTHON" "$WIN_SCRIPT" 2>/dev/null | tr -d '\r'; }
wsl_avail() { awk '/^MemAvailable:/{print int($2/1024)}' /proc/meminfo; }
vram_free() { timeout --signal=KILL "$PROBE_TIMEOUT_S" /usr/lib/wsl/lib/nvidia-smi --query-gpu=memory.free --format=csv,noheader,nounits 2>/dev/null | head -1 | tr -d '[:space:]'; }
valid_measurement() { [[ "$1" =~ ^(0|[1-9][0-9]{0,9})$ ]] && (( $1 <= 2147483647 )); }

check_start() {
    local win wsl vram sample
    for ((sample=1; sample<=START_SAMPLES; sample++)); do
        win="$(win_avail)" && wsl="$(wsl_avail)" && vram="$(vram_free)" || {
            log 'HELD: a headroom probe failed'; return 1;
        }
        if ! valid_measurement "$win" || ! valid_measurement "$wsl" || ! valid_measurement "$vram"; then
            log 'HELD: a headroom probe returned invalid or missing data'; return 1
        fi
        if (( win < MIN_WIN_START_MIB || wsl < MIN_WSL_START_MIB || vram < MIN_VRAM_START_MIB )); then
            log "HELD: start headroom Windows ${win}/${MIN_WIN_START_MIB}, WSL ${wsl}/${MIN_WSL_START_MIB}, VRAM ${vram}/${MIN_VRAM_START_MIB} MiB"
            return 1
        fi
        if (( sample < START_SAMPLES )); then sleep "$START_INTERVAL_S"; fi
    done
    log "PASS: ${START_SAMPLES} healthy start observations; Windows ${win}, WSL ${wsl}, VRAM ${vram} MiB"
}

watch_running() {
    local strikes=0 win='' wsl=''
    while systemctl is-active --quiet "$UNIT"; do
        win=''; wsl=''
        if win="$(win_avail)" && wsl="$(wsl_avail)" && valid_measurement "$win" && valid_measurement "$wsl" \
            && (( win >= MIN_WIN_RUN_MIB && wsl >= MIN_WSL_RUN_MIB )); then
            strikes=0
        else
            strikes=$((strikes + 1))
            log "low headroom ${strikes}/${STRIKES}: Windows '${win}' MiB (floor ${MIN_WIN_RUN_MIB}), WSL '${wsl}' MiB (floor ${MIN_WSL_RUN_MIB})"
            if (( strikes >= STRIKES )); then
                log "STOPPING ${UNIT} to protect the shared host"
                systemctl stop --no-block "$UNIT"
                return $?
            fi
        fi
        sleep "$INTERVAL_S"
    done
}

main() {
    case "${1:-check}" in check|watch) ;; *) echo 'usage: mios-gpu-passthrough --heavy-guard check|watch' >&2; return 2;; esac
    load_config || return 1
    case "${1:-check}" in check) check_start;; watch) watch_running;; esac
}

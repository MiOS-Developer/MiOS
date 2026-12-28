#!/usr/bin/bash
# AI-hint: greenboot required check that verifies the core MiOS AI plane (agent-pipe, llm-light, pgvector) answered after boot; execs static-Rust `miosd healthcheck --ai-plane` (task_1665) when available.
# AI-doc: usr/share/doc/mios/manual/system.md
set -euo pipefail

TIMEOUT=60          # max seconds to wait per service before declaring it down
POLL=3              # seconds between probe attempts
PROBE_TIMEOUT=3     # per-attempt connection timeout
HOST=127.0.0.1      # core AI services bind loopback (host-net / localhost)
RESOLVER=/usr/libexec/mios/mios-resolver
BLADE_ENV=/run/mios/blade.env

# Prefer the static-Rust implementation in miosd (task_1665) when installed and
# not running under legacy/fixture-override mode.
if [[ "${MIOS_AI_PLANE_LEGACY:-0}" != "1" && \
      "$RESOLVER" == "/usr/libexec/mios/mios-resolver" && \
      "$BLADE_ENV" == "/run/mios/blade.env" ]]; then
    for _miosd in "${MIOS_MIOSD_BIN:-}" /usr/bin/miosd /usr/libexec/mios/miosd; do
        if [[ -n "$_miosd" && -x "$_miosd" ]] && \
           "$_miosd" healthcheck --help 2>/dev/null | grep -q -- '--ai-plane'; then
            exec "$_miosd" healthcheck --ai-plane
        fi
    done
fi

log()  { echo "[mios-greenboot] $*"; }
fail() { echo "[mios-greenboot] $*" >&2; }

# Read the resolved SSOT, not a possibly stale install.env snapshot. role-apply
# can leave ${MIOS_PORTS_*} references in blade.env; sourcing that file first
# under nounset fatally exits before any probe (even with `|| true`). Decode its
# two runtime posture fields as data and expand only already-resolved names.
_load_health_environment() {
    local health key value
    if ! health="$("$RESOLVER" --emit=json | python3 -I -c '
import json, pathlib, re, shlex, sys
try:
    document = json.load(sys.stdin)
    exports = document["exports"]
    critical = document["merged"]["greenboot"]["critical_services"]
    if not isinstance(exports, dict) or not isinstance(critical, list):
        raise ValueError("invalid health catalogue shape")
    if any(not isinstance(x, str) or not re.fullmatch(r"[a-z][a-z0-9_-]*", x) for x in critical):
        raise ValueError("invalid critical service name")
    selected = {}
    for name, value in exports.items():
        if re.fullmatch(r"MIOS_[A-Z0-9_]+", name) and name.startswith(("MIOS_GREENBOOT_", "MIOS_PORTS_", "MIOS_PORT_")):
            if not isinstance(value, (str, int, bool)) or "\0" in str(value):
                raise ValueError("invalid health export")
            selected[name] = str(value)
    selected["MIOS_GREENBOOT_CRITICAL_SERVICES"] = ",".join(critical)
    runtime = pathlib.Path(sys.argv[1])
    if runtime.exists():
        for line in runtime.read_text().splitlines():
            fields = shlex.split(line, comments=True)
            if not fields:
                continue
            name = fields[0].split("=", 1)[0]
            if name not in ("MIOS_BLADE_AUTH_POSTURE", "MIOS_BLADE_AI_ENDPOINT"):
                continue
            if len(fields) != 1 or "=" not in fields[0]:
                raise ValueError("invalid runtime posture field")
            value = fields[0].split("=", 1)[1]
            def expand(match):
                result = exports.get(match.group(1))
                if result is None:
                    raise ValueError("unresolved runtime posture reference")
                return str(result)
            value = re.sub(r"\$\{(MIOS_[A-Z0-9_]+)\}", expand, value)
            if "$" in value or "`" in value or "\0" in value:
                raise ValueError("unresolved runtime posture expression")
            selected[name] = value
    print(json.dumps(selected))
except (KeyError, OSError, TypeError, ValueError) as error:
    print("greenboot health configuration invalid: " + type(error).__name__, file=sys.stderr)
    sys.exit(1)
' "$BLADE_ENV")"; then
        fail "FAIL: cannot resolve the SSOT health catalogue and runtime posture"
        return 1
    fi
    while IFS= read -r -d '' key && IFS= read -r -d '' value; do
        printf -v "$key" '%s' "$value"
        export "$key"
    done < <(printf '%s' "$health" | python3 -I -c '
import json, sys
for name, value in json.load(sys.stdin).items():
    sys.stdout.write(name + "\0" + value + "\0")
')
}

_load_health_environment || exit 1

_tcp_up() {
    local host="$1" port="$2"
    timeout "$PROBE_TIMEOUT" bash -c "exec 3<>/dev/tcp/${host}/${port}" 2>/dev/null
}

_http_up() {
    local host="$1" port="$2" path="$3" code
    if ! command -v curl >/dev/null 2>&1; then
        if _tcp_up "$host" "$port"; then return 0; else return 1; fi
    fi
    code="$(curl -sS -o /dev/null -w '%{http_code}' \
        --max-time "$PROBE_TIMEOUT" "http://${host}:${port}${path}" 2>/dev/null || true)"
    case "$code" in
        [1-4][0-9][0-9]) return 0 ;;   # 100-499: listener served a response -> up
        *)               return 1 ;;   # 000 (refused/timeout) or 5xx -> down
    esac
}

# ADR-0016 D8: recorded every boot, critical only when
# [greenboot].blade_reachability_critical says so.
_endpoint_host_port() {
    local url="$1" rest hostport host port scheme
    scheme="${url%%://*}"; [[ "$scheme" != "$url" ]] || scheme=http
    rest="${url#*://}"
    hostport="${rest%%/*}"
    if [[ "$hostport" == \[*\]* ]]; then          # [::1]:8700 or [::1]
        host="${hostport%%]*}]"
        port="${hostport##*]}"; port="${port#:}"
    else
        host="${hostport%%:*}"
        port="${hostport#*:}"; [[ "$port" != "$hostport" ]] || port=""
    fi
    if [[ -z "$port" ]]; then
        case "$scheme" in https) port=443 ;; *) port=80 ;; esac
    fi
    printf '%s\t%s' "$host" "$port"
}

_blade_reachable() {
    local ep="${MIOS_BLADE_AI_ENDPOINT:-}" hp host port
    if [[ -z "$ep" || "${MIOS_BLADE_AUTH_POSTURE:-}" == "local" ]]; then
        log "blade reachability: front door is local -- nothing off-box to reach"
        return 0
    fi
    hp="$(_endpoint_host_port "$ep")"
    host="${hp%%$'\t'*}"; port="${hp##*$'\t'}"
    if [[ -z "$host" || -z "$port" ]]; then
        log "blade reachability: could not parse ${ep}"
        return 0
    fi
    if _tcp_up "$host" "$port"; then
        log "blade ${host}:${port} reachable"
        return 0
    fi
    fail "blade ${host}:${port} UNREACHABLE -- this seat offloads to it"
    return 1
}

# is-enabled reports INSTALLATION, not whether a unit will start. Ask the same
# question the unit's own ConditionPathExists asks. See ADR-0016 D4.
_blade_activates() {
    local unit="$1" caps cap
    caps="$(printf '%s' "${MIOS_BLADE_CAPS:-}" | tr ',' ' ')"
    # No resolver output at all: degrade OPEN and probe, as before (Law 12).
    [[ -z "$caps" && ! -d /etc/mios/blade.d ]] && return 0
    for f in "/usr/lib/systemd/system/${unit}.d"/50-blade-*.conf; do
        [[ -e "$f" ]] || continue
        cap="${f##*/50-blade-}"; cap="${cap%.conf}"
        [[ -e "/etc/mios/blade.d/${cap}" ]] || return 1
    done
    return 0
}

check_service() {
    local unit="$1" port="$2" kind="$3" path="${4:-}" deadline probe_desc

    if ! _blade_activates "$unit"; then
        log "${unit} not activated by this blade type"
        return 0
    fi
    if ! systemctl is-enabled --quiet "$unit" 2>/dev/null; then
        log "${unit} not enabled on this role"
        return 0
    fi
    if [[ -z "$port" ]]; then
        fail "FAIL: ${unit}: port unresolved from the SSOT"
        return 1
    fi

    probe_desc="${kind} ${HOST}:${port}${path}"
    log "${unit}: probing ${probe_desc}"
    deadline=$(( $(date +%s) + TIMEOUT ))
    while true; do
        if [[ "$kind" == "http" ]]; then
            if _http_up "$HOST" "$port" "$path"; then
                log "${unit}: healthy"
                return 0
            fi
        else
            if _tcp_up "$HOST" "$port"; then
                log "${unit}: healthy"
                return 0
            fi
        fi
        if [[ $(date +%s) -ge $deadline ]]; then
            fail "FAIL: ${unit} did not answer ${probe_desc} within ${TIMEOUT}s."
            return 1
        fi
        sleep "$POLL"
    done
}

# Driven by [greenboot].critical_services; [greenboot.probe] holds the exceptions.
_var() { eval "printf '%s' \"\${$1:-}\""; }

rc=0
_svcs="$(printf '%s' "${MIOS_GREENBOOT_CRITICAL_SERVICES:-}" | tr ',' ' ')"
if [[ -z "$_svcs" ]]; then
    log "[greenboot].critical_services is explicitly empty"
fi
for _svc in $_svcs; do
    _U="$(printf '%s' "$_svc" | tr '[:lower:]-' '[:upper:]_')"
    _unit="$(_var "MIOS_GREENBOOT_PROBE_${_U}_UNIT")"
    _kind="$(_var "MIOS_GREENBOOT_PROBE_${_U}_KIND")"
    _path="$(_var "MIOS_GREENBOOT_PROBE_${_U}_PATH")"
    _port="$(_var "MIOS_GREENBOOT_PROBE_${_U}_PORT")"
    [[ -n "$_unit" ]] || _unit="mios-${_svc}.service"
    [[ -n "$_kind" ]] || _kind="tcp"
    [[ -n "$_port" ]] || _port="$(_var "MIOS_PORTS_${_U}")"
    [[ -n "$_port" ]] || _port="$(_var "MIOS_PORT_${_U}")"
    check_service "$_unit" "$_port" "$_kind" "$_path" || rc=1
done

# Recorded on every boot, critical only when the SSOT says so.
if ! _blade_reachable; then
    case "$(printf '%s' "${MIOS_GREENBOOT_BLADE_REACHABILITY_CRITICAL:-}" | tr '[:upper:]' '[:lower:]')" in
        1|true|yes|on) rc=1 ;;
        *) log "blade unreachable is RECORDED, not critical -- [greenboot].blade_reachability_critical is off" ;;
    esac
fi

# Generated core units (task_1986): the required set comes from the SSOT
# [units.*] tables -- every unit installed WantedBy=multi-user.target plus the
# mios-*.target roots -- never from a hardcoded list. A masked, missing or
# unparsable core unit means the generator published a broken image: fail so the
# boot-counted rollback fires. A merely "disabled" unit is role-gated; logged.
_core_units() {
    python3 -I -c '
import re, sys, tomllib
with open(sys.argv[1], "rb") as f:
    units = tomllib.load(f).get("units", {})
out = set()
for name, body in units.items():
    if not re.fullmatch(r"[A-Za-z0-9:_.@-]+\.(service|timer|socket|path|target)", name):
        continue
    wanted = (body.get("Install") or {}).get("WantedBy", []) if isinstance(body, dict) else []
    if isinstance(wanted, str):
        wanted = wanted.split()
    if "multi-user.target" in wanted or re.fullmatch(r"mios-[a-z0-9-]+\.target", name):
        out.add(name)
print("\n".join(sorted(out)))
' "${MIOS_CORE_UNITS_SSOT:-/usr/share/mios/mios.toml}"
}

check_core_units() {
    local list unit load state bad=0 n=0
    if ! list="$(_core_units)"; then
        fail "FAIL: cannot derive the core unit list from the SSOT"
        return 1
    fi
    while IFS= read -r unit; do
        [[ -n "$unit" ]] || continue
        n=$((n + 1))
        load="$(systemctl show -p LoadState --value "$unit" 2>/dev/null || true)"
        state="$(systemctl is-enabled "$unit" 2>/dev/null || true)"
        case "$load" in
            loaded) ;;
            *) fail "FAIL: core unit ${unit} LoadState=${load:-unknown}"; bad=$((bad + 1)); continue ;;
        esac
        case "$state" in
            masked|masked-runtime|bad|not-found|"") fail "FAIL: core unit ${unit} is-enabled=${state:-unknown}"; bad=$((bad + 1)) ;;
            disabled) log "${unit} disabled (role-gated)" ;;
        esac
    done <<< "$list"
    if [[ "$n" -eq 0 ]]; then
        fail "FAIL: the SSOT yielded no core units"
        return 1
    fi
    [[ "$bad" -eq 0 ]] && log "core units loadable (${n} checked)"
    [[ "$bad" -eq 0 ]]
}
check_core_units || rc=1

if [[ "$rc" -eq 0 ]]; then
    log "AI plane healthy"
fi
exit "$rc"

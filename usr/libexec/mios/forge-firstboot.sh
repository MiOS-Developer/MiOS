#!/usr/bin/env bash
# AI-hint: Bootstrap the configured Forgejo operator/repository through stdin-only credentials, preserve runner registration, and queue local image Git activation.
# AI-related: usr/lib/mios/mios_credentials.py, git-root-init.sh, mios-forgejo-runner-firstboot.sh
# AI-doc: usr/share/doc/mios/manual/mios.md
set -euo pipefail

SENTINEL=/var/lib/mios/forge/.firstboot-done
CRED=/usr/libexec/mios/mios-credential
RUNNER_TOKEN_FILE=/etc/mios/forge/runner-token
_log() { logger -t mios-forge-firstboot "$*" 2>/dev/null || true; printf '[forge-firstboot] %s\n' "$*" >&2; }
_get() { "$CRED" get "$1"; }

if [[ -f "$SENTINEL" && ! -L "$SENTINEL" ]]; then
    _log "firstboot already completed"
    exit 0
fi
admin_user="$(_get services.forge.admin_user)"
[[ -n "$admin_user" ]] || admin_user="$("$CRED" identity username --operator)"
http_port="$(_get ports.forge_http)"
loopback="$(_get network.loopback)"
initial_repo="$(_get services.forge.initial_repo)"
forge_unit="$(_get units.forge)"
runner_unit="$(_get units.forge_runner)"
forge_home="$(_get services.forge.home)"
forge_ini="$(_get services.forge.app_ini)"
forge_ctr="${forge_unit%.service}"
runner_instance_url="$(_get services.forge.runner_instance_url)"
if [[ -z "$admin_user" || -z "$initial_repo" || -z "$forge_home" || -z "$forge_ini" || -z "$runner_unit" ]]; then
    _log "DEGRADED: Forgejo SSOT identity or runner configuration is incomplete"
    exit 1
fi
# Firstboot must never create credentials or advertise an empty replacement DB.
"${MIOS_SHARED_DATA_BIN:-/usr/libexec/mios/mios-shared-data}" admit-forge forge || {
    _log "DEGRADED: Forge image or pre-existing shared database failed admission"
    exit 1
}
# Every credential is consumed by the canonical reconciler. It creates only an
# absent configured account, verifies the actual login and intended repository,
# and never authorizes a CLI token or adopts an unrelated existing account.
if ! "$CRED" apply --wait --bootstrap forge; then
    _log "DEGRADED: configured Forgejo operator/repository could not be verified"
    exit 1
fi

# The canonical forge and runner share the webtools pod and therefore loopback.
# A deliberately different runner topology supplies its own SSOT URL.
runner_instance_url="$(python3 - "$loopback" "$http_port" "$runner_instance_url" <<'PYURL'
import ipaddress, sys, urllib.parse
host, port, explicit = sys.argv[1:]
address = ipaddress.ip_address(host)
if not address.is_loopback or not port.isdigit() or not 0 < int(port) < 65536:
    raise SystemExit("invalid Forgejo loopback endpoint")
base = "http://" + ("[" + host + "]" if address.version == 6 else host) + ":" + port + "/"
url = explicit or base
parsed = urllib.parse.urlsplit(url)
if parsed.scheme not in ("http", "https") or not parsed.hostname or parsed.username or parsed.password or parsed.fragment or any(ord(c) < 32 for c in url):
    raise SystemExit("invalid configured Forgejo runner endpoint")
print(url)
PYURL
)"

_runner_config_valid() {
    python3 - "$RUNNER_TOKEN_FILE" "$runner_instance_url" <<'PYRUNNER'
import os, re, stat, sys
path, expected = sys.argv[1:]
try:
    descriptor = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
    try:
        st = os.fstat(descriptor)
        if not stat.S_ISREG(st.st_mode) or st.st_nlink != 1 or st.st_uid != 0 or st.st_mode & 0o077 or st.st_size > 16384:
            raise ValueError("unsafe runner configuration")
        with os.fdopen(descriptor, "r", encoding="utf-8", closefd=False) as stream: lines = stream.read(16385).splitlines()
    finally:
        os.close(descriptor)
    rows = [line.split("=", 1) for line in lines if line and not line.startswith("#")]
    if any(len(row) != 2 for row in rows) or len({row[0] for row in rows}) != len(rows):
        raise ValueError("ambiguous runner configuration")
    values = dict(rows)
    if not re.fullmatch(r"[A-Za-z0-9_-]{20,4096}", values.get("FORGEJO_RUNNER_REGISTRATION_TOKEN", "")) or values.get("FORGEJO_INSTANCE_URL") != expected:
        raise ValueError("runner configuration differs from expected topology")
except (OSError, ValueError, UnicodeError):
    raise SystemExit(1)
PYRUNNER
}

if [[ -e "$RUNNER_TOKEN_FILE" || -L "$RUNNER_TOKEN_FILE" ]]; then
    _runner_config_valid || { _log "DEGRADED: existing runner configuration is unsafe or conflicts with SSOT; preserved"; exit 1; }
    _log "preserved existing runner registration configuration"
else
    [[ ! -L /etc/mios/forge ]] || { _log "DEGRADED: runner directory is a symlink"; exit 1; }
    install -d -m 0750 -o root -g mios-forge /etc/mios/forge
    runner_token="$(podman exec -e "HOME=${forge_home}" -- "$forge_ctr" forgejo --config "$forge_ini" actions generate-runner-token 2>/dev/null)" || {
        _log "DEGRADED: runner registration token creation failed"; exit 1;
    }
    [[ "$runner_token" =~ ^[A-Za-z0-9_-]{20,4096}$ ]] || { _log "DEGRADED: invalid runner registration response"; exit 1; }
    temporary="$(umask 077; mktemp "${RUNNER_TOKEN_FILE}.XXXXXX")"
    trap '[[ -z "${temporary:-}" ]] || rm -f -- "$temporary"' EXIT
    {
        printf 'FORGEJO_RUNNER_REGISTRATION_TOKEN=%s\n' "$runner_token"
        printf 'FORGEJO_INSTANCE_URL=%s\n' "$runner_instance_url"
    } > "$temporary"
    unset runner_token
    chmod 0600 "$temporary"
    chown root:root "$temporary"
    mv -T -- "$temporary" "$RUNNER_TOKEN_FILE"
    temporary=""
    trap - EXIT
    _runner_config_valid || { _log "DEGRADED: new runner configuration verification failed"; exit 1; }
fi

# A queued unit runs after this oneshot. Do not widen this service's strict
# filesystem sandbox to initialize root Git metadata or wait in an ordering cycle.
systemctl start --no-block "$runner_unit"
systemctl start --no-block mios-git-root-init.service
install -d -m 0755 -o root -g root "$(dirname "$SENTINEL")"
[[ ! -L "$SENTINEL" ]] || { _log "DEGRADED: firstboot sentinel is a symlink"; exit 1; }
date -u +%FT%TZ > "$SENTINEL"
chmod 0644 "$SENTINEL"
_log "configured admin and repository verified; runner and local source activation queued"

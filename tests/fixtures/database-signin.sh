#!/usr/bin/env bash
# AI-hint: Tests who may use PostgreSQL on a real, throwaway server: every program's own login, the three steps of the rollout with their undo, and that everyone else is refused.
# AI-related: usr/libexec/mios/db/mios-db-signin.py, usr/lib/mios/mios_db_login.py, usr/share/mios/mios.toml
# usage: tests/fixtures/database-signin.sh [without]      "without" takes the protection away; then the checks for it must fail.
# One container without network, rights or volumes, made from images that are already here. The programs in it run as
# different Linux accounts, so the kernel's proof is the real one. In there "root" is an ordinary account (5000).
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/../.."
WITHOUT="${1:-}"
PG_IMAGE="${MIOS_TEST_PG_IMAGE:-docker.io/pgvector/pgvector:pg18}"
PY_IMAGE="${MIOS_TEST_PY_IMAGE:-ghcr.io/open-webui/open-webui:main}"
VENV="${MIOS_TEST_VENV:-}"      # this machine's own Python libraries for PY_IMAGE, read only: /usr/lib/mios/agents/.venv
MIOSD="${MIOS_MIOSD_BIN:-/usr/bin/miosd}"      # static, so that it runs in PY_IMAGE: most of the programs are links to it
[ -x "$MIOSD" ] || { echo "SKIP: needs miosd: cd src/mios-rs && cargo build --release -p miosd --target x86_64-unknown-linux-musl, then set MIOS_MIOSD_BIN" >&2; exit 127; }
OPERATOR=$(sed -n '/^\[identity\]/,/^\[/s/^username *= *"\([^"]*\)".*/\1/p' usr/share/mios/mios.toml | head -1)
declare -A UIDS=([root]=5000 [mios-pgvector]=826 [mios-ai]=850 [$OPERATOR]=1000 [mios-editor]=1006 [unknown]=4242)
failed=0

TEMP=$(mktemp -d)
ID=""           # the container this run made; no other one is ever removed
end() {
    [ -z "$ID" ] || podman rm -f -t 0 "$ID" >/dev/null || echo "The container $ID is still there." >&2
    rm -r -- "$TEMP"
}
trap end EXIT
made=$(podman create --name "mios-test-pgauth-$$-$RANDOM" --init --timeout 600 --pull never --network none --read-only --image-volume ignore \
    --user 826:826 --passwd=false --cap-drop all --security-opt no-new-privileges \
    --memory 2g --memory-swap 2g --cpus 2 --pids-limit 1000 --tmpfs /tmp:rw,exec,size=1g,mode=1777 --tmpfs /run:rw,size=16m,mode=1777 \
    ${VENV:+--volume "$VENV:$VENV:ro" --env "PATH=$VENV/bin:/usr/bin:/usr/sbin"} \
    --mount "type=image,source=$PG_IMAGE,destination=/pg" --entrypoint /bin/sleep "$PY_IMAGE" 600)
ID="$made"
# The repository over an existing system, as an installation does it, and this machine's accounts.
git ls-files -z usr/lib/mios usr/libexec/mios usr/share/mios/mios.toml usr/share/mios/postgres ':!usr/lib/mios/portal' |
    tar --null -T - --owner=0 --group=0 -cf - | podman cp - "$ID:/"
podman cp "$MIOSD" "$ID:/usr/bin/miosd"
mkdir "$TEMP/etc" "$TEMP/docker-entrypoint-initdb.d"
for name in "${!UIDS[@]}"; do
    [ "$name" = unknown ] || echo "$name:x:${UIDS[$name]}:${UIDS[$name]}::/tmp:/bin/bash"
done > "$TEMP/etc/passwd"
tar -C "$TEMP" --owner=0 --group=0 -cf - etc/passwd docker-entrypoint-initdb.d | podman cp - "$ID:/"
podman start "$ID" >/dev/null

# as <account> <command...>: runs it in the container as that Linux account
as() {
    local uid="${UIDS[$1]}"; shift
    podman exec -i --user "$uid:$uid" --env HOME=/tmp "$ID" bash -c 'if [ -f /tmp/env ]; then . /tmp/env; fi; "$@"' - "$@"
}
check() { if [ "$2" = "$3" ]; then echo "[PASS] $1"; else echo "[FAIL] $1 -- $3"; failed=$((failed + 1)); fi; }
works() { local name="$1" out; shift; if out=$("$@" 2>&1); then check "$name" 0 0; else check "$name" 0 "${out:-failed}"; fi; }
refused() {     # the last line says why; anything but a refusal is a failure of the test
    local name="$1" out; shift
    if out=$("$@" 2>&1); then check "$name" refused "it worked: ${out:0:80}"; return; fi
    case "$out" in *"authentication failed"* | *"no pg_hba.conf entry"* | *"permission denied"* | *"must be"*) check "$name" 0 0 ;; *) check "$name" refused "$out" ;; esac
}

as mios-pgvector bash -s <<'EOF'
set -eu
mkdir -p /tmp/lib /run/mios-pgvector /run/postgresql
chmod 755 /tmp/lib /run/mios-pgvector
bin=$(echo /pg/usr/lib/postgresql/*/bin)
export LD_LIBRARY_PATH=/tmp/lib
for _ in 1 2 3 4; do
    for lib in $(ldd "$bin"/{postgres,psql,pg_dump} | sed -n 's/^[[:space:]]*\([^ ]*\) => not found/\1/p' | sort -u); do
        ln -s "/pg/usr/lib/x86_64-linux-gnu/$lib" /tmp/lib/
    done
done
cat > /tmp/env <<ENV
export PATH=$bin:\$PATH LD_LIBRARY_PATH=/tmp/lib PYTHONDONTWRITEBYTECODE=1 LC_ALL=C MIOS_TOML=/usr/share/mios/mios.toml MIOS_HOST_TOML=/tmp/host.toml PGCONNECT_TIMEOUT=5
ENV
chmod 644 /tmp/env
EOF

# server <command line>: (re)starts PostgreSQL the way the container does
server() {
    as mios-pgvector bash -c 'pg_ctl -D /tmp/pgdata -m fast -w stop >/dev/null 2>&1 || true'
    podman exec -d --user 826:826 --env HOME=/tmp --env PGDATA=/tmp/pgdata --env POSTGRES_USER=mios --env POSTGRES_DB=mios --env POSTGRES_INITDB_ARGS=--encoding=UTF8 \
        "$ID" bash -c '. /tmp/env
            if [ -f /run/mios-pgvector/first.env ]; then set -a; . /run/mios-pgvector/first.env; set +a; else export POSTGRES_PASSWORD=mios; fi
            # The server knows only the accounts in its own list, as in its own container. The space keeps the entrypoint from
            # taking the wrapper for its own, whose files it deletes.
            wrapper=$(ls /pg/usr/lib/*/libnss_wrapper.so 2>/dev/null | head -1)
            if [ -f /run/mios-pgvector/passwd ] && [ -n "$wrapper" ]; then
                export LD_PRELOAD="$wrapper " NSS_WRAPPER_PASSWD=/run/mios-pgvector/passwd NSS_WRAPPER_GROUP=/etc/group; fi
            exec bash /pg/usr/local/bin/docker-entrypoint.sh "$@" >>/tmp/server.log 2>&1' - "$@"
    for _ in $(seq 1 60); do as mios-pgvector pg_isready -q -h 127.0.0.1 -p 8600 && return 0; sleep 1; done
    as mios-pgvector tail -20 /tmp/server.log; exit 1
}
admin() { as mios-pgvector psql -p 8600 -U mios -d mios -v ON_ERROR_STOP=1 -XqAt "$@"; }
# The settings of this machine, and what mios-pgvector.service does with them at a start or reload.
settings() { as mios-pgvector bash -c 'printf "[pgvector.signin]\n%s\n" "$1" > /tmp/host.toml; chmod 644 /tmp/host.toml' - "$1"; as mios-pgvector /usr/libexec/mios/db/mios-db-signin.py /run/mios-pgvector; }
reload() {
    settings "$1"
    if [ "$WITHOUT" = without ]; then as mios-pgvector bash -c 'printf "local all all trust\nhost all all 127.0.0.1/32 trust\n" > /run/mios-pgvector/pg_hba.conf'; fi
    admin -f /run/mios-pgvector/roles.sql -c 'SELECT pg_reload_conf()' >/dev/null
    sleep 1
}
tcp() { local who="$1"; shift; as "$who" env PGPASSWORD=mios psql -h 127.0.0.1 -p 8600 -U mios -d mios -w -v ON_ERROR_STOP=1 -XqAt "$@"; }
socket() { local who="$1" role="$2"; shift 2; as "$who" psql -h /run/mios-pgvector/socket -p 8600 -U "$role" -d mios -w -v ON_ERROR_STOP=1 -XqAt "$@"; }
query() { local who="$1"; shift; as "$who" /usr/libexec/mios/mios-pg-query "$@"; }

echo "== Today: a database that already exists, with a person in it"
server postgres -c port=8600 -c listen_addresses=127.0.0.1
as mios-pgvector psql -p 8600 -U mios -d mios -XqAt -f /usr/share/mios/postgres/schema-init.sql >/dev/null 2>&1
admin -c "INSERT INTO account (name, kind, is_admin, password_hash) VALUES ('anna', 'user', false, '\$6\$old'); INSERT INTO kanban (id, title, status) VALUES ('k1', 'kept', 'open')"
check "the problem is real: mios-editor reads a password hash today" '$6$old' "$(tcp mios-editor -c "SELECT password_hash FROM account WHERE name = 'anna'")"

echo "== Step 1: the new logins exist beside the old access"
settings 'moved = []'
# shellcheck disable=SC2046
server $(sed -n 's/^Exec=//p' usr/share/containers/systemd/mios-pgvector.container | sed 's/\${MIOS_PORTS_PGVECTOR:-8600}/8600/')
reload 'moved = []'
check "existing data is kept" kept "$(admin -c "SELECT title FROM kanban")"
works "programs still connect as before" query mios-ai "SELECT 1"
check "a program that has not moved still uses the old login" mios "$(query mios-ai 'SELECT current_user')"

echo "== Step 2: one program moves"
reload 'moved = ["mios_agents"]'
check "it uses its own login" mios_agents "$(query mios-ai 'SELECT current_user')"
check "the others do not" mios "$(query root 'SELECT current_user')"
reload 'moved = []'
check "undo: it uses the old login again" mios "$(query mios-ai 'SELECT current_user')"

echo "== Step 3: nobody connects without proof"
reload 'closed = true'
for role in mios $(as root sed -n 's/^mios  [^ ]*  \(mios_[a-z_]*\)$/\1/p' /run/mios-pgvector/pg_ident.conf); do
    refused "mios-editor is refused as $role" socket mios-editor "$role" -c 'SELECT 1'
done
refused "mios-editor is refused with the published password" tcp mios-editor -c "UPDATE account SET is_admin = true WHERE name = 'anna'"
refused "mios-editor is refused with MiOS's own program" query mios-editor 'SELECT 1'
refused "an account nobody knows is refused" socket unknown mios -c 'SELECT 1'
refused "the agents cannot become the administrator" socket mios-ai mios -c 'SELECT 1'
refused "nor can the operator without sudo" socket "$OPERATOR" mios -c 'SELECT 1'
refused "nor can the agents through the old door" tcp mios-ai -c 'SELECT 1'
check "the published password is gone" t "$(admin -c "SELECT rolpassword IS NULL FROM pg_authid WHERE rolname = 'mios'")"
check "the owner gets in with sudo and without a password" mios "$(query root 'SELECT current_user')"
works "also with mios-db" as root /usr/libexec/mios/mios-db --pg 'SELECT count(*) FROM account'

echo "== Every program can do its own work, and nothing else"
may() { local role="$1" who="$2"; shift 2; as mios-pgvector bash -c 'echo "$1 * $2" > /run/mios-pgvector/logins' - "$who" "$role"; as "$who" "$@"; }
cannot() { refused "$1 cannot $2" socket "$3" "$1" -c "$4"; }
works "mios_agents: remembers" may mios_agents mios-ai bash -c 'echo "{\"sql\": \"INSERT INTO agent_memory (mem_key, scope, fact) VALUES (\$1, \$2, \$3)\", \"params\": [\"k\", \"global\", \"f\"]}" | /usr/libexec/mios/mios-pg-query --exec-json'
works "mios_agent_pipe: its own database code" may mios_agent_pipe mios-ai python3 -c '
import asyncio, sys, traceback
sys.path.insert(0, "/usr/lib/mios/agent-pipe")
from mios_pipe.memory import pg
pg._pg_mark_down = traceback.print_exc        # it hides every error
async def main():
    assert await pg.insert("event", {"source": "test", "kind": "test", "summary": "s"})
    assert await pg.insert("knowledge", {"q": "q", "answer": "a", "emb": [0.1] * 768})
    assert await pg.recall([0.1] * 768)
    assert (await pg.execute("SELECT current_user AS me", fetch=True))[0]["me"] == "mios_agent_pipe"
    assert await pg.execute("SELECT password_hash FROM account") is not None
asyncio.run(main())'
works "mios_agent_pipe: reads its settings" may mios_agent_pipe mios-ai python3 -c '
import sys
sys.path.insert(0, "/usr/lib/mios")
import mios_db_config
assert isinstance(mios_db_config.load_db_config(), dict) and mios_db_config._LOAD_DB_CONFIG_CACHE is not None'
works "mios_backup: the whole database, as in the backup service" may mios_backup root bash -c 'python3 /usr/lib/mios/mios_db_login.py pg_dump --no-password | grep "^k1"'
works "mios_optimize: the real program" may mios_optimize root /usr/libexec/mios/db/mios-pgvector-optimize.py
works "mios_account_sync: reads the people" may mios_account_sync root /usr/libexec/mios/mios-pg-query "SELECT coalesce(jsonb_agg(to_jsonb(a)), '[]') FROM account a"
works "mios_sys_env: the real program" may mios_sys_env root /usr/libexec/mios/mios-sys-env refresh
works "mios_passport: the list of keys" may mios_passport root /usr/libexec/mios/mios-passport list
works "mios_operator: the name on the dashboard" may mios_operator "$OPERATOR" /usr/libexec/mios/mios-pg-query "SELECT name FROM account WHERE kind = 'user' ORDER BY id LIMIT 1"
as mios-pgvector /usr/libexec/mios/db/mios-db-signin.py /run/mios-pgvector
cannot mios_agents "read a password hash" mios-ai "SELECT password_hash FROM account"
cannot mios_agents "make anyone an administrator" mios-ai "UPDATE account SET is_admin = true"
cannot mios_agent_pipe "make anyone an administrator" mios-ai "UPDATE account SET is_admin = true"
cannot mios_agent_pipe "change a tool" mios-ai "UPDATE verb SET cmd = 'x'"
cannot mios_agents "replace an agent's key" mios-ai "UPDATE agent_keypair SET public_key_pem = 'x'"
cannot mios_agents "run a program on the server" mios-ai "COPY event (summary) FROM PROGRAM 'id'"
cannot mios_agents "become another login" mios-ai "SET ROLE mios"
cannot mios_agents "make a table" mios-ai "CREATE TABLE t (x int)"
cannot mios_operator "read a password hash" "$OPERATOR" "SELECT password_hash FROM account"
cannot mios_account_sync "change the people" root "UPDATE account SET is_admin = true"
cannot mios_backup "change anything" root "DELETE FROM kanban"
cannot mios_sys_env "read the people" root "SELECT name FROM account"

echo "== Undo of step 3"
reload 'closed = false'
works "programs connect as before" query mios-ai 'SELECT 1'
works "the old door is open again" tcp mios-ai -c 'SELECT 1'
check "nothing was lost" "kept anna" "$(admin -c "SELECT (SELECT title FROM kanban) || ' ' || (SELECT name FROM account WHERE name = 'anna')")"

echo "== A new database, closed from the start"
as mios-pgvector bash -c 'pg_ctl -D /tmp/pgdata -m fast -w stop >/dev/null; mv /tmp/pgdata /tmp/old'
settings 'closed = true'
# shellcheck disable=SC2046
server $(sed -n 's/^Exec=//p' usr/share/containers/systemd/mios-pgvector.container | sed 's/\${MIOS_PORTS_PGVECTOR:-8600}/8600/')
as mios-pgvector psql -p 8600 -v ON_ERROR_STOP=0 -U mios -d mios -Xq -f /usr/share/mios/postgres/schema-init.sql -f /run/mios-pgvector/roles.sql >/dev/null 2>&1 || true
check "the programs use their own logins" mios_agents "$(query mios-ai 'SELECT current_user')"
refused "mios-editor is refused" tcp mios-editor -c 'SELECT 1'

echo "$failed failed"
[ "$failed" = 0 ]

#!/usr/bin/env bash
# AI-hint: Runs a test against real PostgreSQL servers in a throwaway container: no network, no volumes, no rights, only images that are already here.
# AI-related: tests/test-shared-login.py, tests/test-login-db.py
# usage: tests/fixtures/with-postgres.sh '<command from the repo root>'     $PY is a Python with the agent-pipe's libraries.
# A test starts its own servers. Everything ends with the container.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/../.."
PG_IMAGE="${MIOS_TEST_PG_IMAGE:-docker.io/pgvector/pgvector:pg18}"
PY_IMAGE="${MIOS_TEST_PY_IMAGE:-ghcr.io/open-webui/open-webui:main}"
VENV="${MIOS_TEST_VENV:-}"      # this machine's own Python libraries for PY_IMAGE, read only: /usr/lib/mios/agents/.venv

git ls-files -co --exclude-standard -z usr/lib/mios usr/share/mios usr/libexec/mios tests ':!usr/share/mios/vendored' ':!usr/lib/mios/portal' |
  tar --null --ignore-failed-read -T - -cf - 2>/dev/null |
  podman run --name mios-test-postgres --rm -i --init --timeout "${MIOS_TEST_TIMEOUT_S:-600}" --pull never --network none \
    --read-only --image-volume ignore --user 65534:65534 --cap-drop all --security-opt no-new-privileges \
    --memory 2g --memory-swap 2g --cpus 2 --pids-limit 1000 ${VENV:+--volume "$VENV:$VENV:ro" --env "PATH=$VENV/bin:/usr/bin:/usr/sbin"} \
    --tmpfs /tmp:rw,exec,size=1g,mode=1777 --mount "type=image,source=$PG_IMAGE,destination=/pg" \
    --entrypoint /bin/bash "$PY_IMAGE" -c '
set -euo pipefail
mkdir /tmp/repo /tmp/lib; tar -xf - -C /tmp/repo; cd /tmp/repo
# PostgreSQL brings the few libraries this image does not have; they may need others.
bin=$(echo /pg/usr/lib/postgresql/*/bin)
export LD_LIBRARY_PATH=/tmp/lib
for _ in 1 2 3 4; do
    for lib in $(ldd "$bin"/{postgres,psql,pg_basebackup} | sed -n "s/^[[:space:]]*\([^ ]*\) => not found/\1/p" | sort -u); do
        ln -s "/pg/usr/lib/x86_64-linux-gnu/$lib" /tmp/lib/
    done
done
export PATH="$bin:$PATH" PY=$(command -v python3) HOME=/tmp PYTHONDONTWRITEBYTECODE=1 LC_ALL=C
eval "$1"' with-postgres "$1"

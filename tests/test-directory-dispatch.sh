#!/bin/bash
# AI-hint: Validates the directory_lookup shim against a fixture index (fails naming the index when it returns no hits) and, when agent-pipe is listening, the verb dispatch.
# AI-doc: usr/share/doc/mios/manual/tests.md
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT

fail() { echo "FAIL: $*" >&2; exit 1; }

# Fixture: a stand-in for `mios-db --pg-json` returning the directory_entry rows
# the real index would hold. MIOS_DISPATCH_TEST_ROWS overrides them (negative test).
DEFAULT_ROWS='[{"path":"/usr/share/mios/mios.toml","parent":"/usr/share/mios","basename":"mios.toml","kind":"file","size":1,"ext":".toml","summary":"[identity]","root_label":"mios-vendor"}]'
ROWS="${MIOS_DISPATCH_TEST_ROWS-$DEFAULT_ROWS}"
printf '%s\n' "$ROWS" > "$WORK/rows.json"
cat > "$WORK/mios-db" <<EOS
#!/bin/bash
cat >/dev/null
cat "$WORK/rows.json"
EOS
chmod +x "$WORK/mios-db"

echo "── direct shim ──"
RC=0
OUT="$(MIOS_DIRECTORY_LOOKUP_DB="$WORK/mios-db" bash "$ROOT/tools/lib/miosd.sh" mios-directory-lookup 'mios.toml' --limit 2 --json)" || RC=$?
if [ "$RC" -eq 127 ]; then
    echo "  SKIP: mios-directory-lookup is not built (the command is above)"
    exit 0
fi
[ "$RC" -eq 0 ] || fail "mios-directory-lookup exited non-zero"
N="$(printf '%s' "$OUT" | python3 -c 'import json,sys; print(len(json.load(sys.stdin).get("hits") or []))')" \
    || fail "mios-directory-lookup did not print a JSON envelope"
echo "  hits=$N"
[ "$N" -ge 1 ] || fail "directory_lookup returned 0 hits for 'mios.toml': the directory index (pgvector table directory_entry, filled by mios-daemon index_loop) is missing or unpopulated; populate it first"
ROOTLABEL="$(printf '%s' "$OUT" | python3 -c 'import json,sys; print(json.load(sys.stdin)["hits"][0].get("root_label") or "")')"
[ -n "$ROOTLABEL" ] || fail "first hit carries no root_label"
echo "  root=$ROOTLABEL"

echo
echo "── agent-pipe verb dispatch ──"
PORT="${MIOS_PORTS_AGENT_PIPE:-8700}"
if ! (exec 3<>"/dev/tcp/127.0.0.1/$PORT") 2>/dev/null; then
    echo "  SKIP: agent-pipe is not listening on 127.0.0.1:$PORT (service-dependent half)"
    exit 0
fi
KEY=$(grep -oE 'API_SERVER_KEY=[a-f0-9]+' /etc/mios/hermes/api.env 2>/dev/null | head -1 | cut -d= -f2 || true)
[ -z "$KEY" ] && KEY="dummy"
RESP="$(curl -s -X POST "http://127.0.0.1:$PORT/v1/chat/completions" \
    -H "Authorization: Bearer $KEY" \
    -H "Content-Type: application/json" \
    --max-time 120 \
    -d '{"model":"mios-agent","stream":false,"messages":[{"role":"user","content":"directory_lookup query mios.toml"}]}')" \
    || fail "agent-pipe on port $PORT is listening but the request failed"
printf '%s' "$RESP" | python3 -c "
import json, sys
d = json.load(sys.stdin)
choices = d.get('choices') or []
if not choices:
    sys.exit('FAIL: agent-pipe returned no choices: ' + json.dumps(d)[:200])
content = (choices[0].get('message') or {}).get('content','')
print(f'  content len: {len(content)} chars')
print(f'  preview: {content[:300]}')
"

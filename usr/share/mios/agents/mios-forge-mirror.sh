#!/usr/bin/env bash
# AI-hint: Pull-mirrors every [workspace].repos entry into the Forgejo account [services.forge].mirror_owner; adopts existing mirrors, never passes the API token on a command line.
set -uo pipefail

ENV_FILE=/etc/mios/install.env
# shellcheck source=/dev/null
[ -r "$ENV_FILE" ] && { set -a; . "$ENV_FILE"; set +a; }

# Layered SSOT: user > host > vendor (MIOS_TOML pins one file, for tests).
if [ -n "${MIOS_TOML:-}" ]; then TOMLS=("$MIOS_TOML")
else TOMLS=(/usr/share/mios/mios.toml /etc/mios/mios.toml "${HOME:-/nonexistent}/.config/mios/mios.toml"); fi

# Emits: "C<TAB>owner<TAB>interval<TAB>admin<TAB>http_port" then one "R<TAB>name<TAB>url" per repo.
PLAN="$(python3 -I - "${TOMLS[@]}" <<'PY'
import os, re, sys, tomllib
data = {}
def merge(a, b):
    for k, v in b.items():
        if isinstance(v, dict) and isinstance(a.get(k), dict): merge(a[k], v)
        else: a[k] = v
for p in sys.argv[1:]:
    try:
        with open(p, "rb") as f: merge(data, tomllib.load(f))
    except (OSError, tomllib.TOMLDecodeError): pass
f = data.get("services", {}).get("forge", {})
urls = data.get("urls", {})
def sub(s):
    def one(m):
        k = m.group(1)
        if k.startswith("MIOS_URLS_"): return str(urls.get(k[10:].lower(), os.environ.get(k, "")))
        return os.environ.get(k, "")
    return re.sub(r"\$\{([A-Za-z0-9_]+)\}", one, s)
admin = os.environ.get("MIOS_FORGE_ADMIN_USER") or f.get("admin_user", "")
port = data.get("ports", {}).get("forge_http", 8400)
print("C\t%s\t%s\t%s\t%s" % (f.get("mirror_owner", ""), f.get("mirror_interval", ""), admin, port))
for r in data.get("workspace", {}).get("repos", []):
    if r.get("name") and r.get("url"): print("R\t%s\t%s" % (r["name"], sub(r["url"])))
PY
)" || { echo "ERROR: could not read the SSOT" >&2; exit 1; }

IFS=$'\t' read -r _ OWNER INTERVAL ADMIN PORT < <(grep '^C' <<<"$PLAN")
[ -n "$OWNER" ] || { echo "ERROR: [services.forge].mirror_owner is not set" >&2; exit 1; }
[ -n "$ADMIN" ] || { echo "ERROR: forge admin user not resolvable from the SSOT" >&2; exit 1; }
if [ "${OWNER,,}" = "${ADMIN,,}" ]; then
  echo "ERROR: mirror_owner '$OWNER' equals the forge admin; mirrors need their own account" >&2; exit 1
fi
FORGE="${FORGE_URL:-http://localhost:${PORT}}"
FORGE_EXEC=(${MIOS_FORGE_EXEC:-podman exec --user 816:816 mios-forge forgejo --config /data/gitea/conf/app.ini})

WORK="$(mktemp -d)"; chmod 700 "$WORK"; trap 'rm -rf "$WORK"' EXIT
TOKEN="$("${FORGE_EXEC[@]}" admin user generate-access-token \
          --username "$ADMIN" --token-name "mios-forge-mirror-$(date +%s)" \
          --scopes write:repository,write:user --raw 2>"$WORK/mint.err" | tr -d '[:space:]')"
if [ -z "$TOKEN" ]; then echo "ERROR: token mint failed:" >&2; cat "$WORK/mint.err" >&2; exit 1; fi
# The token reaches curl only through this 0600 header file (curl -H @file).
printf 'Authorization: token %s\nContent-Type: application/json\n' "$TOKEN" > "$WORK/hdr"
unset TOKEN
chmod 600 "$WORK/hdr"
api() { curl -sS -H @"$WORK/hdr" "$@"; }

rc=0
while IFS=$'\t' read -r kind name url; do
  [ "$kind" = R ] || continue
  repo="$OWNER/$name"
  have=$(api -o "$WORK/get.json" -w '%{http_code}' "$FORGE/api/v1/repos/$repo" || echo 000)
  if [ "$have" = 200 ]; then
    echo "Adopt: $repo exists; syncing without re-creation"
    [ -n "$INTERVAL" ] && printf '{"mirror_interval":"%s"}' "$INTERVAL" \
      | api -o /dev/null -X PATCH "$FORGE/api/v1/repos/$repo" --data-binary @- >/dev/null 2>&1
    api -o /dev/null -X POST "$FORGE/api/v1/repos/$repo/mirror-sync" && echo "OK: sync triggered $repo" || rc=1
    continue
  fi
  # Payload (with the optional source token) goes on stdin, not argv.
  { printf '{"clone_addr":"%s","repo_name":"%s","repo_owner":"%s","mirror":true,"private":false,"service":"git"' "$url" "$name" "$OWNER"
    [ -n "$INTERVAL" ] && printf ',"mirror_interval":"%s"' "$INTERVAL"
    [ -n "${GH_TOKEN:-}" ] && printf ',"auth_token":"%s"' "$GH_TOKEN"
    printf '}'; } | api -o "$WORK/out.json" -w '%{http_code}' -X POST "$FORGE/api/v1/repos/migrate" --data-binary @- > "$WORK/code" || echo 000 > "$WORK/code"
  code=$(cat "$WORK/code")
  case "$code" in
    201) echo "OK: mirror created -> $FORGE/$repo";;
    409) echo "Exists: $repo"; api -o /dev/null -X POST "$FORGE/api/v1/repos/$repo/mirror-sync" || rc=1;;
    *)   echo "FAILED $repo HTTP $code" >&2; cat "$WORK/out.json" >&2 2>/dev/null; rc=1;;
  esac
done <<<"$PLAN"
exit "$rc"

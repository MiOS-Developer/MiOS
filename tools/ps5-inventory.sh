#!/bin/sh
# AI-hint: Read-only inventory of localhost/mios-ps5* images and PS5 build-run logs; never builds, pulls, prunes or deletes.
# AI-related: tools/, usr/share/mios/mios.toml
# ps5-inventory.sh - read-only inventory of localhost/mios-ps5* images and PS5 build-run logs.
# Never builds, pulls, prunes, tags or deletes.
#
# Usage: ps5-inventory.sh [--root-dir DIR | --storage DIR] [--no-sudo]
#                         [--logs DIR]... [--expect TAG]
#   --root-dir/--storage DIR  use a podman store at DIR (plain podman, no sudo; for tests)
#   --no-sudo                 plain podman against the default store
#   --logs DIR                directory to scan for build logs (repeatable; replaces defaults)
#   --expect TAG              exit 0 only if TAG ("name:tag" or bare tag) exists with all fields
set -u

root_dir=""; use_sudo=1; expect=""; logdirs=""
while [ $# -gt 0 ]; do
  case "$1" in
    --root-dir|--storage) root_dir="${2:?missing value for $1}"; use_sudo=0; shift 2 ;;
    --no-sudo) use_sudo=0; shift ;;
    --logs) logdirs="$logdirs
${2:?missing value for --logs}"; shift 2 ;;
    --expect) expect="${2:?missing value for --expect}"; shift 2 ;;
    -h|--help) sed -n '2,10p' "$0"; exit 0 ;;
    *) echo "ps5-inventory: unknown option: $1" >&2; exit 2 ;;
  esac
done

# Read-only command wrapper: sudo only for the default (root store) mode.
rd() { if [ "$use_sudo" = 1 ]; then sudo -n "$@"; else "$@"; fi; }
pm() {
  if [ -n "$root_dir" ]; then
    rd podman --root "$root_dir" --runroot "$root_dir/.runroot" "$@"
  else
    rd podman "$@"
  fi
}

tab=$(printf '\t')
imgs=$(pm images --format "{{.Repository}}:{{.Tag}}" 2>/dev/null | grep -E '^localhost/mios-ps5' | sort -u)

rows=""
echo "== PS5 images =="
printf '%s\n' "TAG${tab}IMAGE_ID${tab}DIGEST${tab}CREATED${tab}REVISION"
for ref in $imgs; do
  line=$(pm image inspect --format '{{.Id}}|{{.Digest}}|{{.Created}}|{{index .Labels "org.opencontainers.image.revision"}}' "$ref" 2>/dev/null | head -1)
  id=${line%%|*}; r=${line#*|}
  dg=${r%%|*}; r=${r#*|}
  cr=${r%%|*}; rev=${r#*|}
  [ -z "$line" ] && { id=""; dg=""; cr=""; rev=""; }
  show() { if [ -z "$1" ] || [ "$1" = "<no value>" ]; then echo "-"; else echo "$1"; fi; }
  printf '%s\t%s\t%s\t%s\t%s\n' "$ref" "$(show "$(echo "$id" | cut -c1-12)")" "$(show "$dg")" "$(show "$cr")" "$(show "$rev")"
  rows="$rows
$ref|$id|$dg|$cr|$rev"
done
[ -z "$imgs" ] && echo "(no localhost/mios-ps5* images)"

echo
echo "== PS5 build runs =="
if [ -z "$logdirs" ]; then
  logdirs=$(for d in /var/tmp/ps5-build.* /var/tmp/mios-ps5-build*; do [ -e "$d" ] && echo "$d"; done)
fi
found=0
OLDIFS=$IFS; IFS='
'
for d in $logdirs; do
  [ -z "$d" ] && continue
  files=$(rd find "$d" -maxdepth 3 -type f -name '*.log' 2>/dev/null | sort)
  for f in $files; do
    found=1
    exitline=$(rd grep -E '^EXIT [0-9]+' "$f" 2>/dev/null | tail -1)
    mt=$(rd stat -c %y "$f" 2>/dev/null | cut -c1-19)
    if [ -n "$exitline" ]; then st="$exitline"; else st="NO-EXIT (running, killed or incomplete)"; fi
    printf '%s\t%s\t%s\n' "$f" "${mt:-unknown-mtime}" "$st"
  done
done
IFS=$OLDIFS
[ "$found" = 0 ] && echo "(no build logs found)"

if [ -n "$expect" ]; then
  match=""
  IFS='
'
  for r in $rows; do
    [ -z "$r" ] && continue
    ref=${r%%|*}
    if [ "$ref" = "$expect" ] || [ "${ref#*:}" = "$expect" ] || [ "$ref" = "localhost/$expect" ]; then match="$r"; break; fi
  done
  IFS=$OLDIFS
  echo
  if [ -z "$match" ]; then
    echo "MISSING: image tag '$expect' not found among localhost/mios-ps5* images"
    exit 1
  fi
  rest=${match#*|}; id=${rest%%|*}; rest=${rest#*|}; dg=${rest%%|*}; rest=${rest#*|}; cr=${rest%%|*}; rev=${rest#*|}
  miss=""
  [ -z "$id" ] && miss="$miss image-id"
  { [ -z "$dg" ] || [ "$dg" = "<none>" ]; } && miss="$miss digest"
  [ -z "$cr" ] && miss="$miss created"
  { [ -z "$rev" ] || [ "$rev" = "<no value>" ]; } && miss="$miss revision-label"
  if [ -n "$miss" ]; then
    echo "INCOMPLETE: '$expect' is missing:$miss"
    exit 1
  fi
  echo "OK: '$expect' present with all fields"
fi
exit 0

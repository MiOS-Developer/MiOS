#!/usr/bin/env bash
# MIOS_APPLY_CLASS=universal
# AI-hint: Lists native /usr/libexec/mios ELF binaries missing from (or hash/size-stale in) the fapolicyd trust manifest; exit 1 if any (task_1692).
# AI-related: automation/40-fapolicyd-trust.sh, automation/98-drift-checks.sh
# Usage: mios-native-trust-check.sh [ROOT] [MANIFEST]   (prints one missing path per line)
set -uo pipefail
root="${1:-/}"; root="${root%/}"
manifest="${2:-${MIOS_FAPOLICYD_MANIFEST:-}}"
[[ -n "$manifest" ]] || manifest="$root/etc/fapolicyd/trust.d/mios-native"
dir="$root/usr/libexec/mios"
[[ -d "$dir" ]] || exit 0
if [[ ! -r "$manifest" ]]; then echo "(manifest $manifest unreadable)"; exit 1; fi
declare -A size digest
while read -r p s h _; do
    [[ -n "${p:-}" ]] || continue
    size["$p"]="${s:-}"
    digest["$p"]="${h:-}"
done < "$manifest"
rc=0
while IFS= read -r -d '' f; do
    [[ "$(head -c4 "$f" 2>/dev/null | od -An -c | tr -d ' ')" == '177ELF' ]] || continue
    rel="${f#"$root"}"
    actual_size="$(stat -c %s "$f")"
    actual_hash="$(sha256sum -- "$f" | cut -d ' ' -f1)"
    if [[ "${size[$rel]:-}" != "$actual_size" || "${digest[$rel]:-}" != "$actual_hash" ]]; then
        echo "$rel"
        rc=1
    fi
done < <(find "$dir" -type f ! -perm /022 -print0 | sort -z)
exit "$rc"

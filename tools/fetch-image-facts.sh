#!/usr/bin/env bash
# AI-hint: Writes .artifacts/image-facts.json -- every release tag of the [image].machine_os_repo podman machine OS and its CoreOS stream -- for `mios-gate image-freshness`.
# AI-related: src/mios-rs/mios-gate/src/image_freshness.rs, usr/share/mios/mios.toml
set -euo pipefail

root="${1:-.}"
repo="$(MIOS_TOML_ROOT="$root" "${MIOS_TOML_GET:-$root/usr/libexec/mios/mios-toml-get}" image machine_os_repo)"
out="$root/.artifacts/image-facts.json"
native="$(dirname "${BASH_SOURCE[0]}")/lib/native.sh"
install -d "$root/.artifacts"

# json <args...>: read the JSON on stdin.
json() { "$native" mios-toml-get --from - "$@"; }

# fail <ref> <what> <detail>: name the image ref and the registry's reason, exit non-zero.
fail() {
    echo "[fetch-image-facts] failed: $2 for $1: $3" >&2
    exit 1
}

# skopeo_json <ref> <what> <skopeo args...>: run skopeo, keep stdout (JSON) on success;
# on a non-zero exit or a non-JSON body (CDN error page) name the ref and the HTTP status.
skopeo_json() {
    local ref="$1" what="$2" body err rc=0
    shift 2
    err="$(mktemp)"
    body="$(skopeo "$@" 2>"$err")" || rc=$?
    if [ "$rc" -ne 0 ] || ! json --value . <<<"$body" >/dev/null; then
        local why status
        why="$(tr '\n' ' ' <"$err" | cut -c1-300)"
        status="$(printf '%s' "$why" | grep -oiE 'status:? [0-9]{3}|[0-9]{3} [A-Za-z ]*(error|gateway|unavailable|forbidden|found)' | head -1 || true)"
        rm -f "$err"
        fail "$ref" "$what" "skopeo exit $rc${status:+, HTTP $status}${why:+ (${why})}"
    fi
    rm -f "$err"
    printf '%s' "$body"
}

list="$(skopeo_json "$repo" "list-tags" list-tags "docker://$repo")"
tags="$(json --lines Tags <<<"$list" | sed -nE '/^[0-9.]*[0-9][0-9.]*$/p')"
{
    printf '{"%s":{' "$repo"
    sep=""
    for tag in $tags; do
        cfg="$(skopeo_json "$repo:$tag" "inspect" inspect --override-os linux --override-arch amd64 --config "docker://$repo:$tag")"
        json --lines config.Labels <<<"$cfg" >/dev/null
        stream="$(json config.Labels com.coreos.stream <<<"$cfg")"
        printf '%s"%s":"%s"' "$sep" "$tag" "$stream"
        sep=","
    done
    printf '}}\n'
} > "$out.tmp"
json --value . <"$out.tmp" >/dev/null
mv "$out.tmp" "$out"
echo "[fetch-image-facts] $(wc -w <<<"$tags") tag(s) of $repo -> $out"

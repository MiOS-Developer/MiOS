#!/usr/bin/env bash
# AI-hint: Package-repository hygiene shared by 05-repos (apply) and 99-postcheck (gate): resolves the base distribution release from the RPM database, pins dnf's $releasever to it, and finds or removes ephemeral packit COPR .repo files.
# AI-doc: usr/share/doc/mios/manual/automation.md
#
# Sourced, never executed. Every function takes a root prefix ("" is /) so the
# gate and src/mios-rs/mios-tests/src/image_build/supply_chain.rs run it against fixture roots.

# Print the base distribution's release number for root $1, or nothing.
#
# MiOS replaces /usr/lib/os-release, and its VERSION_ID is the MiOS project
# version. PackageKit's dnf backend takes $releasever from that field, so the
# project version reaches repository metalinks unless $releasever is pinned.
# The RPM database is not overlaid: the package that provides system-release
# carries the base's release as its version. An os-release is evidence only
# while it is still the base's own (ID=fedora).
mios_base_release() {
    local root="${1:-}" rel="" osr
    if command -v rpm >/dev/null 2>&1; then
        rel="$(rpm ${root:+--root "$root"} -q --whatprovides system-release --qf '%{VERSION}\n' 2>/dev/null \
            | grep -m1 -E '^[0-9]+$' || true)"
    fi
    if [[ -z "$rel" ]]; then
        for osr in "${root}/etc/os-release" "${root}/usr/lib/os-release"; do
            [[ -r "$osr" ]] || continue
            if grep -Eq '^ID="?fedora"?$' "$osr"; then
                rel="$(sed -n 's/^VERSION_ID="\{0,1\}\([0-9][0-9]*\)"\{0,1\}$/\1/p' "$osr" | head -n1)"
            fi
            break
        done
    fi
    printf '%s' "$rel"
}

# Print each ephemeral packit COPR .repo file under root $1, one per line.
# Packit creates a short-lived COPR project per upstream pull request; a .repo
# for one left in a base image 404s as soon as the project is deleted. A file
# is one by name or by a section or URL owned by the packit COPR account.
mios_ephemeral_repo_files() {
    local root="${1:-}" dir f
    for dir in "${root}/etc/yum.repos.d" "${root}/usr/lib/yum.repos.d" "${root}/etc/distro.repos.d"; do
        [[ -d "$dir" ]] || continue
        for f in "$dir"/*.repo; do
            [[ -f "$f" || -L "$f" ]] || continue
            if [[ "${f##*/}" == *[Pp][Aa][Cc][Kk][Ii][Tt]* ]] \
                || grep -Eiq '^\[copr:[^]]*:packit:|copr[^[:space:]]*/(results|coprs)/packit/' "$f" 2>/dev/null; then
                printf '%s\n' "$f"
            fi
        done
    done
}

# Remove every ephemeral packit COPR .repo file under root $1.
mios_purge_ephemeral_repos() {
    local root="${1:-}" f
    while IFS= read -r f; do
        [[ -n "$f" ]] || continue
        rm -f -- "$f"
        printf 'removed ephemeral packit repo: %s\n' "$f"
    done < <(mios_ephemeral_repo_files "$root")
}

# Pin dnf's $releasever under root $1 to release $2. /etc/dnf/vars is read by
# dnf5 and by the libdnf that PackageKit links, and a vars file overrides the
# value either one detects.
mios_pin_releasever() {
    local root="${1:-}" rel="${2:-}"
    if [[ ! "$rel" =~ ^[0-9]+$ ]]; then
        printf 'releasever pin refused: [%s] is not a distribution release number\n' "$rel" >&2
        return 1
    fi
    install -d -m 0755 "${root}/etc/dnf/vars"
    printf '%s\n' "$rel" > "${root}/etc/dnf/vars/releasever"
    chmod 0644 "${root}/etc/dnf/vars/releasever"
}

# Gate for root $1: no ephemeral packit repo, and $releasever pinned to a
# release number that equals the base release ($2, else resolved from the root)
# when one is known. Prints one diagnostic per defect and returns 1 on any.
mios_check_repo_hygiene() {
    local root="${1:-}" want="${2:-}" pin="${1:-}/etc/dnf/vars/releasever" got="" rc=0 f
    while IFS= read -r f; do
        [[ -n "$f" ]] || continue
        printf 'REPO-HYGIENE: ephemeral packit COPR repo is shipped: %s\n' "$f" >&2
        rc=1
    done < <(mios_ephemeral_repo_files "$root")

    [[ -n "$want" ]] || want="$(mios_base_release "$root")"
    if [[ -z "$want" ]]; then
        printf 'REPO-HYGIENE: cannot resolve the authoritative base release; refusing a project-version-derived $releasever\n' >&2
        return 1
    fi
    if [[ ! -r "$pin" ]]; then
        printf 'REPO-HYGIENE: %s is missing; $releasever falls back to os-release VERSION_ID (the MiOS project version)\n' "$pin" >&2
        return 1
    fi
    got="$(tr -d '[:space:]' < "$pin")"
    if [[ ! "$got" =~ ^[0-9]+$ ]]; then
        printf 'REPO-HYGIENE: %s holds [%s], not a distribution release number\n' "$pin" "$got" >&2
        rc=1
    elif [[ -n "$want" && "$got" != "$want" ]]; then
        printf 'REPO-HYGIENE: %s pins %s but the base release is %s\n' "$pin" "$got" "$want" >&2
        rc=1
    fi
    return "$rc"
}

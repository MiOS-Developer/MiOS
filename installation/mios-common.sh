#!/usr/bin/env bash
# AI-hint: The ONE shared library for every Linux MiOS entrypoint (mios-install.sh, build-mios.sh,
# AI-related: automation/lib/root-merge.sh, mios-common.ps1, mios-install.sh, build-mios.sh, field/MiOS-Field.sh, usr/lib/mios/mios_toml.py, mios.toml

mios_ssot_layers() {
    local p
    for p in \
        "${HOME}/.config/mios/mios.toml" \
        "/etc/mios/mios.toml" \
        "${_MIOS_REPO_ROOT:-}/mios.toml" \
        "/usr/share/mios/mios.toml"; do
        [[ -n "$p" && "$p" != "/mios.toml" && -f "$p" ]] && printf '%s\n' "$p"
    done
    return 0   # never let a false final [[ -f ]] make the loop exit non-zero (breaks callers under set -o pipefail)
}
mios_ssot_value() {
    local section="$1" key="$2" default="${3:-}" path v
    while IFS= read -r path; do
        [[ -z "$path" ]] && continue
        v="$(awk -v section="$section" -v key="$key" '
            /^[[:space:]]*\[/ { h=$0; gsub(/^[[:space:]]*\[|\][[:space:]]*$/,"",h); insec=(h==section); next }
            insec && $0 ~ ("^[[:space:]]*" key "[[:space:]]*=") {
                line=$0
                if (match(line, /"[^"]*"/)) { print substr(line, RSTART+1, RLENGTH-2); exit }
                sub(/^[^=]*=[[:space:]]*/,"",line); sub(/[[:space:]]+#.*$/,"",line); sub(/[[:space:]]+$/,"",line)
                print line; exit
            }
        ' "$path" 2>/dev/null || true)"
        if [[ -n "$v" ]]; then printf '%s\n' "$v"; return 0; fi
    done < <(mios_ssot_layers)
    [[ -n "$default" ]] && printf '%s\n' "$default"
    return 0
}
mios_ssot_path() {
    if [[ -f "/usr/share/mios/mios.toml" ]]; then printf '/usr/share/mios/mios.toml\n'; return 0; fi
    mios_ssot_layers | tail -n1 || true
    return 0
}

_mios_rgb() { local h="${1#\#}"; [[ "$h" =~ ^[0-9A-Fa-f]{6}$ ]] || { printf ''; return; }; printf '%d;%d;%d' "0x${h:0:2}" "0x${h:2:2}" "0x${h:4:2}"; }
mios_init_theme() {
    _bold=''; _reset=''; _cInfo=''; _cOk=''; _cWarn=''; _cErr=''; _cAccent=''
    if [[ -n "${MIOS_NO_COLOR:-}${NO_COLOR:-}" ]] || [[ ! -t 1 && "${MIOS_FORCE_COLOR:-0}" != 1 ]]; then return 0; fi
    local info ok warn err accent
    info="$(_mios_rgb "$(mios_ssot_value colors info    '#1A407F')")"
    ok="$(_mios_rgb   "$(mios_ssot_value colors success '#3E7765')")"
    warn="$(_mios_rgb "$(mios_ssot_value colors warning '#F35C15')")"
    err="$(_mios_rgb  "$(mios_ssot_value colors error   '#DC271B')")"
    accent="$(_mios_rgb "$(mios_ssot_value colors accent '#1A407F')")"
    _bold=$'\033[1m'; _reset=$'\033[0m'
    [[ -n "$info" ]]   && _cInfo=$'\033[38;2;'"${info}m"
    [[ -n "$ok" ]]     && _cOk=$'\033[38;2;'"${ok}m"
    [[ -n "$warn" ]]   && _cWarn=$'\033[38;2;'"${warn}m"
    [[ -n "$err" ]]    && _cErr=$'\033[38;2;'"${err}m"
    [[ -n "$accent" ]] && _cAccent=$'\033[38;2;'"${accent}m"
}
mios_init_theme
log_info()  { printf '%s[INFO]%s %s\n' "${_cInfo}"   "${_reset}" "$*"; }
log_ok()    { printf '%s[ OK ]%s %s\n' "${_cOk}"     "${_reset}" "$*"; }
log_warn()  { printf '%s[WARN]%s %s\n' "${_cWarn}"   "${_reset}" "$*" >&2; }
log_err()   { printf '%s[ERR ]%s %s\n' "${_cErr}"    "${_reset}" "$*" >&2; }
log_phase() { printf '\n%s%s== %s ==%s\n\n' "${_bold}" "${_cAccent}" "$*" "${_reset}"; }
die()       { log_err "$*"; exit 1; }

find_mios_bin() {
    local name="$1" p
    if command -v "$name" >/dev/null 2>&1; then command -v "$name"; return 0; fi
    for p in "/usr/bin/${name}" "/usr/libexec/mios/${name}"; do
        [[ -x "$p" ]] && { printf '%s\n' "$p"; return 0; }
    done
    return 1
}

mios_self_elevate() {
    if [[ "$(id -u)" -eq 0 ]]; then return 0; fi
    log_info "this step needs root -- re-executing via 'sudo -E'..."
    exec sudo -E "$@"
}

mios_ensure_repo() {
    local root="${1:-$HOME/mios-bootstrap}"
    [[ -f "${root}/installation/mios-install.sh" ]] && { printf '%s\n' "$root"; return 0; }
    log_info "mios-bootstrap not present -- fetching it (git, else a GitHub tarball)..."
    if command -v git >/dev/null 2>&1; then
        git clone --depth 1 'https://github.com/mios-dev/mios-bootstrap.git' "$root" >/dev/null 2>&1 || true
    fi
    if [[ ! -f "${root}/installation/mios-install.sh" ]]; then
        local tgz; tgz="$(mktemp -d)/mios-bootstrap.tgz"
        if curl -fsSL 'https://codeload.github.com/mios-dev/mios-bootstrap/tar.gz/refs/heads/main' -o "$tgz" 2>/dev/null; then
            mkdir -p "$root"; tar -xzf "$tgz" -C "$root" --strip-components=1 2>/dev/null || true
        fi
        rm -rf "$(dirname "$tgz")" 2>/dev/null || true
    fi
    printf '%s\n' "$root"
}

mios_ensure_rust() {
    if command -v cargo >/dev/null 2>&1; then
        log_ok "Rust already present: $(cargo --version 2>/dev/null)"
        return 0
    fi
    if command -v dnf5 >/dev/null 2>&1; then
        dnf5 install -y rust cargo >/dev/null 2>&1 || true
    elif command -v dnf >/dev/null 2>&1; then
        dnf install -y rust cargo >/dev/null 2>&1 || true
    fi
    if ! command -v cargo >/dev/null 2>&1 && command -v curl >/dev/null 2>&1; then
        curl -fsSL https://sh.rustup.rs | sh -s -- -y --profile minimal >/dev/null 2>&1 || true
        [ -f "$HOME/.cargo/env" ] && . "$HOME/.cargo/env"
    fi
    if command -v cargo >/dev/null 2>&1; then
        log_ok "Rust installed: $(cargo --version 2>/dev/null)"
        return 0
    fi
    log_warn "Rust could not be installed (no repo/network?) -- native components deferred"
    return 1
}

# mios_root_merge <root> <repo> [branch] -- make <root> the MiOS Git worktree
# of <repo>@<branch> ("/ IS $ROOT"), then prove it. The one implementation:
# automation/lib/root-merge.sh and the Linux FHS installer both call this.
mios_root_merge() {
    local root="${1:-}" repo="${2:-}" branch="${3:-main}"
    [[ -n "$root" ]] || { log_err "[root-merge] empty root"; return 2; }
    [[ -n "$repo" ]] || { log_err "[root-merge] empty repository"; return 2; }
    # Git writes files as 0666/0777 minus the umask and records only the
    # executable bit, so an inherited umask 077 (sudo keeps the caller's)
    # would leave an OS root of 0600 data files that no service can read.
    # The subshell confines the umask to the merge.
    (
        umask 022
        mkdir -p -- "$root" || { log_err "[root-merge] cannot create root ${root}"; exit 2; }
        real="$(cd "$root" && pwd -P)" || exit 2
        g() { git -c safe.directory="$real" -C "$real" "$@"; }
        if [[ ! -e "${real}/.git" ]]; then
            g init -q -b "$branch" || { log_err "[root-merge] git init ${real} failed"; exit 1; }
        fi
        # An existing .git must make <root> itself the top level; otherwise git
        # resolves a parent repository and every later step would act on it.
        top="$(g rev-parse --show-toplevel 2>/dev/null)" || top=""
        [[ "$top" == "$real" ]] || {
            log_err "[root-merge] ${real}/.git is not the Git top level of ${real} (resolved '${top}')"
            exit 1
        }
        if g remote get-url origin >/dev/null 2>&1; then
            g remote set-url origin "$repo" || exit 1
        else
            g remote add origin "$repo" || exit 1
        fi
        g config core.autocrlf false || exit 1
        err="$(g fetch -q --depth=1 origin "$branch" 2>&1)" || {
            log_err "[root-merge] fetch ${branch} from ${repo} failed: ${err}"
            exit 1
        }
        g reset -q --hard FETCH_HEAD || { log_err "[root-merge] reset ${real} to FETCH_HEAD failed"; exit 1; }
        g checkout -q -B "$branch" || { log_err "[root-merge] checkout -B ${branch} failed"; exit 1; }
        g config "branch.${branch}.remote" origin || exit 1
        g config "branch.${branch}.merge" "refs/heads/${branch}" || exit 1
        # Post-conditions: the merged root is the fetched commit, on the branch,
        # with every tracked file (content and executable bit) unmodified.
        [[ "$(g rev-parse HEAD)" == "$(g rev-parse FETCH_HEAD)" ]] \
            || { log_err "[root-merge] HEAD is not the fetched ${branch}"; exit 1; }
        [[ "$(g symbolic-ref --short HEAD)" == "$branch" ]] \
            || { log_err "[root-merge] HEAD is not on ${branch}"; exit 1; }
        g diff --quiet --exit-code \
            || { log_err "[root-merge] tracked files differ from ${branch} after the merge"; exit 1; }
    )
}

# ============================================================================
#  MiOS-Data & OCI Bulk Staging (task_239 / task_3411)
# ============================================================================

get_mios_disk_info() {
    local drive="$1"
    local optSimDiskGB="${2:-0}"
    local optSimFreeGB="${3:-0}"

    if [[ ! -d "$drive" ]]; then
        return 1
    fi

    local diskSizeGB=0
    local freeSpaceGB=0

    if [[ "$optSimDiskGB" -gt 0 ]]; then
        diskSizeGB="$optSimDiskGB"
    elif command -v lsblk >/dev/null 2>&1; then
        local dev parent bytes
        dev=$(df -P "$drive" 2>/dev/null | awk 'NR==2 {print $1}')
        if [[ -b "$dev" ]]; then
            parent=$(lsblk -n -o PKNAME "$dev" 2>/dev/null | head -n 1)
            [[ -n "$parent" && -b "/dev/$parent" ]] && dev="/dev/$parent"
            bytes=$(lsblk -b -d -n -o SIZE "$dev" 2>/dev/null || true)
            [[ "$bytes" =~ ^[0-9]+$ ]] && diskSizeGB=$(( bytes / 1024 / 1024 / 1024 ))
        fi
    fi

    if [[ "$optSimFreeGB" -gt 0 ]]; then
        freeSpaceGB="$optSimFreeGB"
    elif df -B1 "$drive" >/dev/null 2>&1; then
        freeSpaceGB=$(df -B1 "$drive" | awk 'NR==2 {print int($4 / 1073741824)}')
    fi

    echo "$diskSizeGB $freeSpaceGB"
    return 0
}

# First string value of one dotted SSOT key across the given mios.toml files (first file
# that has it wins). Prints nothing and fails when none has it: callers never default it.
mios_field_toml_value() {
    local key="$1" t v
    shift
    command -v python3 >/dev/null 2>&1 || return 1
    for t in "$@"; do
        [[ -n "$t" && -f "$t" ]] || continue
        v="$(python3 - "$t" "$key" <<'PY' 2>/dev/null || true
import sys, tomllib
try:
    with open(sys.argv[1], 'rb') as stream:
        node = tomllib.load(stream)
    for part in sys.argv[2].split('.'):
        node = node[part]
except Exception:
    node = None
if isinstance(node, str) and node.strip():
    print(node.strip())
PY
)"
        [[ -n "$v" ]] && { printf '%s\n' "$v"; return 0; }
    done
    return 1
}

# [field.data_partition].image_archive: the OCI archive's path inside MiOS-Data. The stager
# writes it there and tools/install.sh reads it there. A path that leaves the volume is refused.
mios_field_image_archive() {
    local rel
    rel="$(mios_field_toml_value field.data_partition.image_archive "$@")" || return 1
    rel="${rel#/}"
    [[ -n "$rel" && "/$rel/" != */../* ]] || return 1
    printf '%s\n' "$rel"
}

# ADR-0008 D4 / task_241: the offline dnf, flatpak and pip mirrors inside MiOS-Data.
# Reads [field.mirrors] (<name>_enable, <name>_dir) and the SSOT's own lists, first file that
# has a key wins (the same per-key overlay as automation/lib/packages.sh):
#   dnf     -- enabled [packages].sections with their requires_sections closure
#   flatpak -- [desktop].flatpaks, a "remote:" prefix dropped
#   pip     -- the files [packages.ai].python_requirements names, found under the source root
#              or this checkout
# Writes <plan>/<name>.items (one entry per line) and prints "name<TAB>state<TAB>dir<TAB>reason"
# per mirror, state run|disabled|skipped. Never defaults a key: a missing one is a named skip.
MIOS_FIELD_MIRROR_PLAN_PY='
import os, sys, tomllib
plan, src_root, repo_root, *files = sys.argv[1:]
docs = []
for path in files:
    try:
        with open(path, "rb") as stream:
            docs.append(tomllib.load(stream))
    except Exception:
        pass
MISSING = object()
def lookup(dotted):
    for doc in docs:
        node = doc
        try:
            for part in dotted.split("."):
                node = node[part]
        except (KeyError, TypeError):
            continue
        return node
    return MISSING
def rpm_items():
    sections = lookup("packages.sections")
    if not isinstance(sections, list):
        raise ValueError("[packages].sections is not set")
    out = []
    def closure(name, trail):
        if name in trail:
            raise ValueError("cyclic [packages] section dependency: " + " -> ".join(trail + [name]))
        pkgs = lookup("packages." + name + ".pkgs")
        if not isinstance(pkgs, list):
            raise ValueError("[packages." + name + "].pkgs is not set")
        deps = lookup("packages." + name + ".requires_sections")
        for dep in deps if isinstance(deps, list) else []:
            if lookup("packages." + dep + ".enable") is False:
                raise ValueError("[packages." + name + "] requires disabled [packages." + dep + "]")
            closure(dep, trail + [name])
        out.extend(str(p) for p in pkgs)
    for name in sections:
        if lookup("packages." + name + ".enable") is not False:
            closure(name, [])
    return out
def flatpak_items():
    refs = lookup("desktop.flatpaks")
    if not isinstance(refs, list):
        raise ValueError("[desktop].flatpaks is not set")
    return [str(r).split(":", 1)[-1] for r in refs]
def pip_items():
    reqs = lookup("packages.ai.python_requirements")
    if not isinstance(reqs, list):
        raise ValueError("[packages.ai].python_requirements is not set")
    found, missing = [], []
    for rel in reqs:
        rel = str(rel).lstrip("/")
        hit = next((os.path.join(b, rel) for b in (src_root, repo_root) if os.path.isfile(os.path.join(b, rel))), None)
        (found if hit else missing).append(hit or rel)
    if missing:
        raise ValueError("requirements file(s) not found under the source root or checkout: " + ", ".join(missing))
    return found
for name, items in (("dnf", rpm_items), ("flatpak", flatpak_items), ("pip", pip_items)):
    enable = lookup("field.mirrors." + name + "_enable")
    sub = lookup("field.mirrors." + name + "_dir")
    sub = sub.strip().replace("\\", "/").strip("/") if isinstance(sub, str) else ""
    state, reason, entries = "run", "", []
    if not isinstance(enable, bool):
        state, reason = "skipped", "[field.mirrors]." + name + "_enable is not set"
    elif not sub or "/" + sub + "/" != ("/" + sub + "/").replace("/../", "/"):
        state, reason, sub = "skipped", "[field.mirrors]." + name + "_dir is not set or leaves MiOS-Data", ""
    elif not enable:
        state, reason = "disabled", "[field.mirrors]." + name + "_enable = false"
    else:
        try:
            entries = list(dict.fromkeys(items()))
        except Exception as exc:
            state, reason = "skipped", str(exc) if isinstance(exc, ValueError) else "could not read the SSOT list: " + repr(exc)
        if state == "run" and not entries:
            state, reason = "skipped", "the SSOT list for this mirror is empty"
    with open(os.path.join(plan, name + ".items"), "w", encoding="utf-8") as stream:
        stream.write("".join(e + "\n" for e in entries))
    print("\t".join((name, state, sub, reason.replace("\t", " "))))
'

# Fill the mirrors into <dataDir> and print the manifest's "mirrors" JSON object on stdout
# (tool output goes to stderr). Best effort per tool: a missing tool or a tool that fails is
# recorded by name and the stage goes on; nothing here reports a mirror it did not build.
invoke_mios_data_mirrors() {
    local dataDir="$1" srcRoot="$2" repoRoot="$3"
    shift 3
    local plan name state sub reason tool dest rc status count
    plan="$(mktemp -d)" || return 1
    : > "$plan/results.tsv"
    if ! command -v python3 >/dev/null 2>&1; then
        for name in dnf flatpak pip; do
            printf '%s\tskipped\t\tpython3 not found (needed to read the SSOT lists)\t0\t0\t\n' "$name" >> "$plan/results.tsv"
        done
    else
        python3 -c "$MIOS_FIELD_MIRROR_PLAN_PY" "$plan" "${srcRoot%/}" "$repoRoot" "$@" > "$plan/plan.tsv" \
            || log_warn 'Could not read the SSOT for the offline mirrors.'
        while IFS=$'\t' read -r name state sub reason; do
            local -a items=()
            mapfile -t items < "$plan/$name.items"
            status="$state" tool="" count=0
            dest="$dataDir/$sub"
            if [[ "$state" == run ]]; then
                mkdir -p "$dest"
                case "$name" in
                    dnf)
                        if ! command -v dnf >/dev/null 2>&1; then
                            status=skipped reason='dnf not found on PATH'
                        else
                            tool=dnf
                            log_info "Mirroring ${#items[@]} rpm package(s) into $dest..." >&2
                            dnf download --resolve --alldeps --destdir "$dest/Packages" "${items[@]}" >&2; rc=$?
                            if (( rc != 0 )); then
                                status=failed reason="dnf download exited $rc"
                            elif ! command -v createrepo_c >/dev/null 2>&1; then
                                status=incomplete reason='createrepo_c not found on PATH: packages downloaded without repo metadata'
                            else
                                tool="dnf+createrepo_c"
                                createrepo_c --update "$dest" >&2; rc=$?
                                if (( rc == 0 )); then status=ok reason=''; else status=failed reason="createrepo_c exited $rc"; fi
                            fi
                            count="$(find "$dest" -type f -name '*.rpm' 2>/dev/null | wc -l | tr -d ' ')"
                        fi ;;
                    flatpak)
                        if ! command -v flatpak >/dev/null 2>&1; then
                            status=skipped reason='flatpak not found on PATH'
                        else
                            tool=flatpak
                            log_info "Mirroring ${#items[@]} flatpak ref(s) into $dest..." >&2
                            flatpak create-usb --allow-partial "$dest" "${items[@]}" >&2; rc=$?
                            if (( rc == 0 )); then status=ok reason='' count="${#items[@]}"; else status=failed reason="flatpak create-usb exited $rc"; fi
                        fi ;;
                    pip)
                        local pipBin=""
                        for tool in pip3 pip; do command -v "$tool" >/dev/null 2>&1 && { pipBin="$tool"; break; }; done
                        tool="$pipBin"
                        if [[ -z "$pipBin" ]]; then
                            status=skipped reason='pip3/pip not found on PATH'
                        else
                            local -a reqArgs=()
                            local req
                            for req in "${items[@]}"; do reqArgs+=(-r "$req"); done
                            log_info "Mirroring wheels for ${#items[@]} requirements file(s) into $dest..." >&2
                            "$pipBin" download -d "$dest" "${reqArgs[@]}" >&2; rc=$?
                            if (( rc == 0 )); then status=ok reason=''; else status=failed reason="$pipBin download exited $rc"; fi
                            count="$(find "$dest" -maxdepth 1 -type f \( -name '*.whl' -o -name '*.tar.gz' -o -name '*.zip' \) 2>/dev/null | wc -l | tr -d ' ')"
                        fi ;;
                esac
            fi
            [[ "$status" == ok ]] || log_warn "Offline $name mirror: $status${reason:+ ($reason)}"
            printf '%s\t%s\t%s\t%s\t%s\t%s\t%s\n' "$name" "$status" "$sub" "$reason" "${#items[@]}" "$count" "$tool" >> "$plan/results.tsv"
        done < "$plan/plan.tsv"
        for name in dnf flatpak pip; do
            grep -q "^$name"$'\t' "$plan/results.tsv" \
                || printf '%s\tskipped\t\tcould not read the SSOT for this mirror\t0\t0\t\n' "$name" >> "$plan/results.tsv"
        done
    fi
    python3 - "$plan/results.tsv" "$dataDir" <<'PY' 2>/dev/null || printf '{}\n'
import hashlib, json, os, sys
def digest(root):
    # Cheap, stable store fingerprint (task_241): sha256 over sorted "relative path, size" lines,
    # so a deployed host compares it with the stick's manifest to see whether its store is current.
    if not os.path.isdir(root):
        return ''
    rows = []
    for d, _, files in os.walk(root):
        for f in files:
            full = os.path.join(d, f)
            rows.append('%s\t%d' % (os.path.relpath(full, root), os.path.getsize(full)))
    return hashlib.sha256('\n'.join(sorted(rows)).encode()).hexdigest()
out = {}
for line in open(sys.argv[1], encoding='utf-8').read().splitlines():
    name, status, sub, reason, requested, count, tool = line.split('\t')
    out[name] = {'status': status, 'path': 'MiOS-Data/' + sub if sub else '', 'requested': int(requested),
                 'count': int(count), 'tool': tool, 'reason': reason,
                 'digest': digest(os.path.join(sys.argv[2], sub)) if sub and status == 'ok' else ''}
print(json.dumps(out, indent=2))
PY
    rm -rf "$plan" 2>/dev/null
    return 0
}

test_mios_media_layout() {
    local drive="${1:-/mnt/usb}"
    local minDiskGB="${2:-512}"

    if [[ ! -d "$drive" ]]; then
        log_err "Target drive '$drive' not found or inaccessible."
        return 1
    fi

    local info
    info=$(get_mios_disk_info "$drive") || {
        log_err "Could not inspect target drive '$drive'."
        return 1
    }
    local diskSizeGB
    diskSizeGB=$(echo "$info" | awk '{print $1}')
    (( diskSizeGB > 0 )) || { log_err "Cannot determine physical disk size for '$drive'."; return 1; }

    local repoDir="$drive/MiOS-Repo"
    local dataDir="$drive/MiOS-Data"

    local repoValid=0
    if [[ -d "$repoDir" && -f "$repoDir/mios.toml" && -d "$repoDir/repos" ]]; then
        repoValid=1
    fi

    local isLargeDisk=0
    if (( diskSizeGB >= minDiskGB )); then
        isLargeDisk=1
    fi

    if [[ "$isLargeDisk" -eq 1 ]]; then
        local dataValid=0 archiveRel
        archiveRel="$(mios_field_image_archive "$repoDir/mios.toml" \
            "$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)/usr/share/mios/mios.toml" \
            "/usr/share/mios/mios.toml")" \
            || log_err '[field.data_partition].image_archive is not set in any mios.toml'
        if [[ -n "$archiveRel" && -d "$dataDir" && -f "$dataDir/manifest.json" ]]; then
            if [[ -f "$dataDir/$archiveRel" && -d "$dataDir/models" ]] &&
                test_mios_oci_archive "$dataDir/$archiveRel" &&
                python3 - "$dataDir/manifest.json" "$dataDir/$archiveRel" <<'PY'
import hashlib, json, sys
try:
    manifest = json.load(open(sys.argv[1], encoding='utf-8'))
    assert manifest['gate_passed'] is True
    expected = manifest['oci_archive']['sha256']
    digest = hashlib.sha256()
    with open(sys.argv[2], 'rb') as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b''):
            digest.update(chunk)
    assert digest.hexdigest() == expected
except (OSError, ValueError, KeyError, AssertionError):
    sys.exit(1)
PY
            then
                dataValid=1
            fi
        fi

        if [[ "$repoValid" -eq 1 && "$dataValid" -eq 1 ]]; then
            log_ok "Media layout verified: large disk (${diskSizeGB} GB >= ${minDiskGB} GB), valid MiOS-Repo + MiOS-Data."
            return 0
        else
            log_err "Media layout invalid: large disk missing required MiOS-Repo or MiOS-Data structures."
            return 1
        fi
    else
        local dataAbsent=0
        if [[ ! -d "$dataDir" ]]; then
            dataAbsent=1
        fi

        if [[ "$repoValid" -eq 1 && "$dataAbsent" -eq 1 ]]; then
            log_ok "Media layout verified: small disk (${diskSizeGB} GB < ${minDiskGB} GB), valid MiOS-Repo, MiOS-Data skipped per task_239."
            return 0
        else
            log_err "Media layout invalid: small disk must contain MiOS-Repo and omit MiOS-Data."
            return 1
        fi
    fi
}

test_mios_oci_archive() {
    local archiveFilePath="$1"
    [[ -s "$archiveFilePath" ]] || return 1
    command -v python3 >/dev/null 2>&1 || return 1
    python3 - "$archiveFilePath" <<'PY'
import hashlib, json, sys, tarfile

def fail():
    sys.exit(1)

try:
    with tarfile.open(sys.argv[1], 'r:*') as archive:
        members = {member.name.lstrip('./'): member for member in archive.getmembers()}
        if any(member.name.startswith('/') or '..' in member.name.replace('\\', '/').split('/')
               or member.issym() or member.islnk() for member in archive.getmembers()):
            fail()
        def read(name):
            member = members.get(name)
            if member is None or not member.isfile(): fail()
            return archive.extractfile(member).read()
        def blob(descriptor):
            digest = descriptor['digest']
            if not digest.startswith('sha256:') or len(digest) != 71: fail()
            data = read('blobs/sha256/' + digest[7:])
            if len(data) != descriptor['size'] or hashlib.sha256(data).hexdigest() != digest[7:]: fail()
            return data
        if json.loads(read('oci-layout'))['imageLayoutVersion'] != '1.0.0': fail()
        index = json.loads(read('index.json'))
        if index['schemaVersion'] != 2 or not index['manifests']: fail()
        for item in index['manifests']:
            if item['mediaType'] != 'application/vnd.oci.image.manifest.v1+json': fail()
            manifest = json.loads(blob(item))
            layers = manifest['layers']
            if manifest['schemaVersion'] != 2 or not layers: fail()
            config = json.loads(blob(manifest['config']))
            if config['os'] != 'linux' or len(config['rootfs']['diff_ids']) != len(layers): fail()
            for layer in layers:
                descriptor = layer['digest']
                if not descriptor.startswith('sha256:') or len(descriptor) != 71: fail()
                member = members.get('blobs/sha256/' + descriptor[7:])
                if member is None or not member.isfile() or member.size != layer['size'] or member.size == 0: fail()
                stream = archive.extractfile(member)
                digest = hashlib.sha256()
                for chunk in iter(lambda: stream.read(1024 * 1024), b''):
                    digest.update(chunk)
                if digest.hexdigest() != descriptor[7:]: fail()
except (OSError, ValueError, KeyError, TypeError, tarfile.TarError):
    fail()
PY
}

new_mios_oci_archive() {
    local archiveFilePath="$1" sourceArchivePath="${2:-}"
    [[ -n "$sourceArchivePath" ]] && test_mios_oci_archive "$sourceArchivePath" || {
        log_err "A real MiOS OCI image archive is required. Supply its path."
        return 1
    }
    cp "$sourceArchivePath" "$archiveFilePath"
}

expand_mios_oci_image() {
    local archiveFilePath="$1" destinationPath="$2"
    test_mios_oci_archive "$archiveFilePath" || { log_err "Invalid MiOS OCI archive: $archiveFilePath"; return 1; }
    mkdir -p "$destinationPath"
    tar -xf "$archiveFilePath" -C "$destinationPath"
}

invoke_mios_stage() {
    log_phase "Stage MiOS-Data and MiOS-Repo"
    local drive="/mnt/usb"
    local optMinDiskGB=0
    local optSimDiskGB=0
    local optSimFreeGB=0
    local optExtract=0
    local optForce=0
    local optArchive=""
    # Root of the MiOS overlay the stager copies from (models, configurator, Portal);
    # "/" on a MiOS host, a fixture tree in tests, a mounted target root offline.
    local srcRoot="${MIOS_FIELD_SOURCE_ROOT:-/}"

    while [[ $# -gt 0 ]]; do
        case "$1" in
            --source-root)
                [[ $# -ge 2 ]] || { log_err '--source-root requires a path'; return 1; }
                srcRoot="$2"; shift 2 ;;
            --min-disk-gb)
                optMinDiskGB="$2"; shift 2 ;;
            --simulated-disk-gb)
                optSimDiskGB="$2"; shift 2 ;;
            --simulated-free-gb)
                optSimFreeGB="$2"; shift 2 ;;
            --extract)
                optExtract=1; shift ;;
            --archive)
                [[ $# -ge 2 ]] || { log_err '--archive requires a path'; return 1; }
                optArchive="$2"; shift 2 ;;
            --force)
                optForce=1; shift ;;
            -*)
                shift ;;
            *)
                drive="$1"; shift ;;
        esac
    done

    if [[ ! -d "$drive" ]]; then
        log_err "Target drive '$drive' not found or inaccessible."
        return 1
    fi

    # Disk info
    local info
    info=$(get_mios_disk_info "$drive" "$optSimDiskGB" "$optSimFreeGB") || {
        log_err "Target drive '$drive' not found or inaccessible."
        return 1
    }
    local diskSizeGB
    local freeSpaceGB
    diskSizeGB=$(echo "$info" | awk '{print $1}')
    freeSpaceGB=$(echo "$info" | awk '{print $2}')
    (( diskSizeGB > 0 )) || { log_err "Cannot determine physical disk size for '$drive'."; return 1; }

    # Read min_disk_gb from parameter, env, or SSOT [field.data_partition] (default 512)
    local minDiskGB=512
    if [[ "$optMinDiskGB" -gt 0 ]]; then
        minDiskGB="$optMinDiskGB"
    elif [[ -n "${MIOS_FIELD_DATA_PARTITION_MIN_DISK_GB:-}" && "$MIOS_FIELD_DATA_PARTITION_MIN_DISK_GB" -gt 0 ]]; then
        minDiskGB="$MIOS_FIELD_DATA_PARTITION_MIN_DISK_GB"
    else
        local tomlCandidates=(
            "/usr/share/mios/mios.toml"
            "/etc/mios/mios.toml"
            "$(dirname "${BASH_SOURCE[0]}")/../mios.toml"
            "$(dirname "${BASH_SOURCE[0]}")/../usr/share/mios/mios.toml"
            "C:/MiOS/usr/share/mios/mios.toml"
            "C:/MiOS/mios.toml"
        )
        for t in "${tomlCandidates[@]}"; do
            if [[ -f "$t" ]]; then
                if command -v python3 >/dev/null 2>&1; then
                    local val
                    val="$(python3 -c "
import sys
try:
    import tomllib
    with open('$t', 'rb') as f:
        d = tomllib.load(f)
        c = (d.get('field') or {}).get('data_partition') or {}
        if 'min_disk_gb' in c:
            print(c['min_disk_gb'])
            sys.exit(0)
except Exception:
    pass
sys.exit(1)
" 2>/dev/null || true)"
                    if [[ -n "$val" && "$val" -gt 0 ]]; then
                        minDiskGB="$val"
                        break
                    fi
                fi
                local awkVal
                awkVal="$(awk '/^\[field\.data_partition\]/{flag=1;next} /^\[/{flag=0} flag && /min_disk_gb/{gsub(/[^0-9]/,"",$0); if (length($0)>0) {print $0; exit}}' "$t" 2>/dev/null || true)"
                if [[ -n "$awkVal" && "$awkVal" -gt 0 ]]; then
                    minDiskGB="$awkVal"
                    break
                fi
            fi
        done
    fi

    echo "Target disk: $drive (Total: $diskSizeGB GB, Free: $freeSpaceGB GB, min_disk_gb: $minDiskGB GB)"

    local sourceArchive="" podmanRef=""
    local repoRoot
    repoRoot="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
    # The SSOT this checkout carries, then the host's; the staged MiOS-Repo copy goes first
    # once it exists (it is what tools/install.sh reads on the stick).
    local ssotFiles=("$repoRoot/usr/share/mios/mios.toml" "$repoRoot/mios.toml"
        "/usr/share/mios/mios.toml" "C:/MiOS/usr/share/mios/mios.toml")
    if (( diskSizeGB >= minDiskGB )); then
        for candidate in "$optArchive" "${MIOS_OCI_ARCHIVE:-}" \
            "$repoRoot/build/oci-archive/mios-latest.tar" "$repoRoot/build/mios-latest.tar"; do
            [[ -n "$candidate" && -f "$candidate" ]] || continue
            if ! test_mios_oci_archive "$candidate"; then
                log_err "Invalid OCI archive: $candidate"
                return 1
            fi
            sourceArchive="$candidate"
            break
        done
        # No prebuilt archive: save the image this host already has ([image].local_tag, then
        # [image].ref) with podman. Nothing is built or pulled here.
        if [[ -z "$sourceArchive" ]] && command -v podman >/dev/null 2>&1; then
            local imageKey imageRef
            for imageKey in image.local_tag image.ref; do
                imageRef="$(mios_field_toml_value "$imageKey" "${ssotFiles[@]}")" || continue
                if podman image exists "$imageRef" >/dev/null 2>&1; then
                    podmanRef="$imageRef"
                    break
                fi
            done
        fi
        [[ -n "$sourceArchive" || -n "$podmanRef" ]] || {
            log_err 'Large media requires a real MiOS OCI archive. Supply --archive or MIOS_OCI_ARCHIVE, or have [image].local_tag or [image].ref present in podman.'
            return 1
        }
    fi

    # Verify free disk space (Negative Control)
    local requiredSpaceGB=1
    if (( diskSizeGB >= minDiskGB )); then
        requiredSpaceGB=10
    fi
    if (( freeSpaceGB < requiredSpaceGB && optForce == 0 )); then
        log_err "Insufficient disk space on '$drive'. Required: ${requiredSpaceGB} GB, Available: ${freeSpaceGB} GB."
        return 1
    fi

    # task_238: Always create MiOS-Repo (the lightweight config brain < 16GB)
    local repoDir="$drive/MiOS-Repo"
    local reposDir="$repoDir/repos"
    mkdir -p "$reposDir"

    # Copy shadow config into MiOS-Repo
    if [[ ! -f "$repoDir/mios.toml" ]]; then
        for tomlPath in "$HOME/.config/mios/mios.toml" \
            "$(dirname "${BASH_SOURCE[0]}")/../mios.toml" \
            "/usr/share/mios/mios.toml" "C:/MiOS/usr/share/mios/mios.toml"; do
            if [[ -f "$tomlPath" ]]; then
                cp "$tomlPath" "$repoDir/mios.toml" || return 1
                break
            fi
        done
    fi
    [[ -f "$repoDir/mios.toml" ]] || { log_err 'No mios.toml available for MiOS-Repo'; return 1; }

    # Clone/copy repos into MiOS-Repo
    if [[ ! -d "$reposDir/MiOS" ]]; then
        if [[ -d "C:/MiOS/.git" ]]; then
            git clone --depth 1 "C:/MiOS" "$reposDir/MiOS" 2>/dev/null || true
        fi
        [[ ! -d "$reposDir/MiOS" ]] && git clone https://github.com/mios-dev/mios.git "$reposDir/MiOS" 2>/dev/null || true
    fi
    if [[ ! -d "$reposDir/mios-bootstrap" ]]; then
        if [[ -d "C:/mios-bootstrap/.git" ]]; then
            git clone --depth 1 "C:/mios-bootstrap" "$reposDir/mios-bootstrap" 2>/dev/null || true
        fi
        [[ ! -d "$reposDir/mios-bootstrap" ]] && git clone https://github.com/mios-dev/mios-bootstrap.git "$reposDir/mios-bootstrap" 2>/dev/null || true
    fi

    # ADR-0008 D4: MiOS-Repo also carries the configurator (mios.html), the Portal assets
    # and a copy of the launcher (field/). The configurator directory is read from the staged
    # SSOT ([paths].share_dir / share_configurator_dir); the Portal has no key of its own and
    # sits at <share_dir>/portal. Overlay sources, first hit wins: the source root, the MiOS
    # clone just staged under repos/, then C:/MiOS.
    local shareDir="/usr/share/mios" configuratorDir=""
    if command -v python3 >/dev/null 2>&1; then
        local tomlDirs
        tomlDirs="$(python3 - "$repoDir/mios.toml" <<'PY' 2>/dev/null || true
import sys, tomllib
try:
    with open(sys.argv[1], 'rb') as stream:
        paths = tomllib.load(stream).get('paths') or {}
except Exception:
    paths = {}
share = str(paths.get('share_dir') or '/usr/share/mios').rstrip('/')
conf = str(paths.get('share_configurator_dir') or '${MIOS_SHARE_DIR}/configurator')
print(share)
print(conf.replace('${MIOS_SHARE_DIR}', share).rstrip('/'))
PY
)"
        if [[ -n "$tomlDirs" ]]; then
            shareDir="$(sed -n 1p <<<"$tomlDirs")"
            configuratorDir="$(sed -n 2p <<<"$tomlDirs")"
        fi
    fi
    [[ -n "$configuratorDir" ]] || configuratorDir="$shareDir/configurator"
    local overlayRoot htmlSrc="" portalSrc=""
    for overlayRoot in "${srcRoot%/}" "$reposDir/MiOS" "C:/MiOS"; do
        [[ -z "$htmlSrc" && -f "$overlayRoot$configuratorDir/mios.html" ]] && htmlSrc="$overlayRoot$configuratorDir/mios.html"
        [[ -z "$portalSrc" && -d "$overlayRoot$shareDir/portal" ]] && portalSrc="$overlayRoot$shareDir/portal"
    done
    if [[ -n "$htmlSrc" ]]; then
        cp -f "$htmlSrc" "$repoDir/mios.html" || return 1
    else
        log_warn "No configurator (mios.html) found under $configuratorDir; MiOS-Repo carries none."
    fi
    if [[ -n "$portalSrc" ]]; then
        mkdir -p "$repoDir/portal" && cp -Rf "$portalSrc/." "$repoDir/portal/" || return 1
    else
        log_warn "No Portal assets found under $shareDir/portal; MiOS-Repo carries none."
    fi
    local launcherSrc=""
    for launcherSrc in "$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)/field" "$reposDir/mios-bootstrap/field"; do
        [[ -f "$launcherSrc/MiOS-Field.sh" ]] && break
        launcherSrc=""
    done
    if [[ -n "$launcherSrc" ]]; then
        mkdir -p "$repoDir/field" && cp -Rf "$launcherSrc/." "$repoDir/field/" || return 1
    else
        log_warn "No launcher (field/) found beside this script or under repos/mios-bootstrap; MiOS-Repo carries none."
    fi

    # task_239: Stage separate MiOS-Data bulk store ONLY on disks meeting min_disk_gb gate
    if (( diskSizeGB >= minDiskGB )); then
        log_info "Disk >= ${minDiskGB}GB gate met ($diskSizeGB GB). Staging separate MiOS-Data bulk store..."
        local dataDir="$drive/MiOS-Data"
        local imagesDir="$dataDir/images"
        local modelsDir="$dataDir/models"
        mkdir -p "$imagesDir" "$modelsDir"

        # Stage the OCI archive at [field.data_partition].image_archive, where tools/install.sh
        # looks first.
        local archiveRel
        archiveRel="$(mios_field_image_archive "$repoDir/mios.toml" "${ssotFiles[@]}")" || {
            log_err '[field.data_partition].image_archive is not set (or leaves MiOS-Data) in any mios.toml'
            return 1
        }
        local stagedArchive="$dataDir/$archiveRel"
        mkdir -p "$(dirname "$stagedArchive")"
        log_info "Staging OCI archive to $stagedArchive..."
        if [[ -n "$sourceArchive" ]]; then
            if [[ "$(realpath "$sourceArchive")" != "$(realpath -m "$stagedArchive")" ]]; then
                cp "$sourceArchive" "$stagedArchive" || return 1
            fi
        else
            log_info "Saving local image $podmanRef with podman..."
            rm -f "$stagedArchive.partial"
            if ! podman save --format oci-archive -o "$stagedArchive.partial" "$podmanRef" \
                || ! mv -f "$stagedArchive.partial" "$stagedArchive"; then
                rm -f "$stagedArchive.partial"
                log_err "podman save of $podmanRef failed"
                return 1
            fi
        fi
        test_mios_oci_archive "$stagedArchive" || { log_err 'Staged OCI archive failed validation'; return 1; }

        # If extract requested, expand and verify OCI layout
        local extractedOk=false
        if [[ "$optExtract" -eq 1 ]]; then
            local extractDir="$imagesDir/extracted"
            if expand_mios_oci_image "$stagedArchive" "$extractDir"; then
                extractedOk=true
            else
                return 1
            fi
        fi

        # Copy disk image artifacts if available
        # [field.data_partition].artifact_dirs / artifact_exts name where `just all` leaves them.
        local artDirs artExts artDir artExt
        artDirs="$(mios_field_toml_value field.data_partition.artifact_dirs "$repoDir/mios.toml" "${ssotFiles[@]}")" || artDirs="build"
        artExts="$(mios_field_toml_value field.data_partition.artifact_exts "$repoDir/mios.toml" "${ssotFiles[@]}")" || artExts="vhdx raw qcow2 iso"
        for artDir in $artDirs; do
            for artExt in $artExts; do
                for art in "$artDir"/*."$artExt"; do
                    [[ -f "$art" ]] && { cp "$art" "$imagesDir/" 2>/dev/null || true; }
                done
            done
        done

        # Stage model artifacts into MiOS-Data/models/
        log_info "Staging model artifacts to $modelsDir..."
        local stagedModels=0
        # The heavy lane serves /var/lib/mios/vllm/model (wave 8 provision target); hosts
        # provisioned before that still carry /usr/share/mios/vllm/model. Only the first of
        # the two that exists is staged, and it goes first: a file name staged once in this
        # run is never overwritten by a later source.
        local vllmSrc="" rootPrefix="${srcRoot%/}"
        for msrc in "$rootPrefix/var/lib/mios/vllm/model" "$rootPrefix/usr/share/mios/vllm/model"; do
            [[ -d "$msrc" ]] && { vllmSrc="$msrc"; break; }
        done
        local -A stagedNames=()
        for msrc in ${vllmSrc:+"$vllmSrc"} "$rootPrefix/var/lib/mios/finetune" "$rootPrefix/usr/share/mios/models" "models" "build/models" "C:/MiOS/models"; do
            if [[ -d "$msrc" ]]; then
                for mf in "$msrc"/*.gguf "$msrc"/*.bin "$msrc"/*.safetensors "$msrc"/*.pt "$msrc"/*.json; do
                    if [[ -f "$mf" && -z "${stagedNames[${mf##*/}]:-}" ]]; then
                        cp "$mf" "$modelsDir/" 2>/dev/null || continue
                        stagedNames[${mf##*/}]=1
                        stagedModels=$(( stagedModels + 1 ))
                    fi
                done
            fi
        done

        # Write models inventory
        local date_str
        date_str=$(date -u +"%Y-%m-%dT%H:%M:%SZ" 2>/dev/null || echo "2026-09-29T12:00:00Z")
        python3 - "$modelsDir" <<'PY' > "$modelsDir/models.json"
import hashlib, json, pathlib, sys
root = pathlib.Path(sys.argv[1])
catalog = []
for path in sorted(root.iterdir()):
    if not path.is_file() or path.name == 'models.json':
        continue
    digest = hashlib.sha256()
    with path.open('rb') as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b''):
            digest.update(chunk)
    catalog.append({'name': path.name, 'size_bytes': path.stat().st_size, 'sha256': digest.hexdigest()})
print(json.dumps({'staged_count': len(catalog), 'catalog': catalog}, indent=2))
PY

        # Compute archive hash and size
        local archiveSize=0
        local archiveHash=""
        if [[ -f "$stagedArchive" ]]; then
            archiveSize=$(wc -c < "$stagedArchive" | tr -d ' ')
            if command -v sha256sum >/dev/null 2>&1; then
                archiveHash=$(sha256sum "$stagedArchive" | awk '{print $1}')
            fi
        fi

        # Offline dnf/flatpak/pip mirrors ([field.mirrors]); `update` re-runs this stage, so it
        # refreshes them and re-stamps the manifest below.
        local mirrorsJson
        mirrorsJson="$(invoke_mios_data_mirrors "$dataDir" "$srcRoot" "$repoRoot" \
            "$repoDir/mios.toml" "${ssotFiles[@]}")" || mirrorsJson='{}'

        # Write MiOS-Data manifest.json
        cat <<EOF > "$dataDir/manifest.json"
{
  "version": "1.0",
  "updated": "$date_str",
  "disk_size_gb": $diskSizeGB,
  "min_disk_gb": $minDiskGB,
  "gate_passed": true,
  "oci_archive": {
    "file": "${archiveRel##*/}",
    "path": "MiOS-Data/$archiveRel",
    "size_bytes": $archiveSize,
    "sha256": "$archiveHash",
    "extracted": $extractedOk
  },
  "components": {
    "images": "MiOS-Data/images",
    "models": "MiOS-Data/models"
  },
  "mirrors": $mirrorsJson
}
EOF
        log_ok "MiOS-Data bulk store staged successfully ($dataDir/manifest.json)."
    else
        log_warn "Disk size ($diskSizeGB GB) < min_disk_gb ($minDiskGB GB) gate from [field.data_partition]."
        log_warn "Skipping separate MiOS-Data bulk store staging per task_239 specification (degrade-open offline mode: small USB stick carries MiOS-Repo config brain only)."
    fi

    return 0
}

invoke_mios_verify() {
    local drive="${1:-/mnt/usb}"
    local minDiskGB="${2:-512}"
    log_phase "Verify Media Layout"
    if test_mios_media_layout "$drive" "$minDiskGB"; then
        log_ok "Verification PASS: Media layout strictly satisfies specifications."
        return 0
    else
        log_err "Verification FAIL: Media layout does not meet specification requirements."
        return 1
    fi
}

# Backward Compatibility Aliases (task_3411)
Get_MiOS_Disk_Info() { get_mios_disk_info "$@"; }
Test_MiOS_Media_Layout() { test_mios_media_layout "$@"; }
New_MiOSOCIArchive() { new_mios_oci_archive "$@"; }
New_MiOS_OCI_Archive() { new_mios_oci_archive "$@"; }
Expand_MiOSOCIImage() { expand_mios_oci_image "$@"; }
Expand_MiOS_OCI_Image() { expand_mios_oci_image "$@"; }
Invoke_MiOSFieldStage() { invoke_mios_stage "$@"; }
Invoke_MiOSFieldVerify() { invoke_mios_verify "$@"; }

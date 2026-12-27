#!/bin/bash
# MIOS_APPLY_CLASS=universal
# AI-hint: Installs the unified Hermes-Agent and opencode components into the MiOS agent plane, configuring the shared Python venv, sy...
# AI-doc: usr/share/doc/mios/manual/automation.md
set -euo pipefail
# shellcheck source=/dev/null  # Resolve the repository or installed FHS logging library.
for _mlog in "$(dirname "${BASH_SOURCE[0]}")/../usr/lib/mios/log.sh" /usr/lib/mios/log.sh; do [ -r "$_mlog" ] && . "$_mlog" && break; done

source "$(dirname "$0")/lib/common.sh" 2>/dev/null || {
    mios_warn "Lib/common.sh unavailable"
    exit 0
}
source "$(dirname "$0")/lib/packages.sh"

STAGE_ROOT="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)"
HERMES_REPO="${MIOS_HERMES_AGENT_REPO:-https://github.com/NousResearch/hermes-agent.git}"
HERMES_REF="${MIOS_HERMES_AGENT_REF:-main}"
AGENTS_ROOT=/usr/lib/mios/agents
VENV_ROOT="${MIOS_HERMES_DIR:-${AGENTS_ROOT}/hermes-agent}"   # Hermes vendor code (FHS /usr/lib)
VENV_DIR="${MIOS_HERMES_VENV:-${AGENTS_ROOT}/.venv}"          # shared interpreter (sibling)
BIN_DIR="${VENV_ROOT}/bin"

_guard_live_agent_venv() {
    if [[ "${MIOS_LIVE_APPLY:-0}" == 1 && ( -e "$VENV_DIR" || -L "$VENV_DIR" ) ]]; then
        mios_err "Live shared agent venv already exists at ${VENV_DIR}; refusing in-place installation"
        return 1
    fi
}
_validate_hermes_tar() {
    if ! gzip -t -- "$1" || ! tar -tzf "$1" >/dev/null; then
        mios_err "Invalid Hermes source archive: $1"
        return 1
    fi
}
_check_hermes_imports() {
    "${VENV_DIR}/bin/python3" - "$VENV_ROOT" <<'PY'
import importlib.util, os, sys, sysconfig
if not (3, 11) <= sys.version_info[:2] < (3, 14):
    sys.exit("Hermes requires Python >=3.11,<3.14")
roots = (os.path.realpath(sysconfig.get_paths()["purelib"]), os.path.realpath(sys.argv[1]))
for mod in ("hermes_cli", "gateway"):
    spec = importlib.util.find_spec(mod)
    origin = os.path.realpath(spec.origin) if spec and spec.origin else ""
    if not any(origin.startswith(root + os.sep) for root in roots):
        sys.exit(f"{mod}: resolved to {origin or 'nothing'}, not under {roots}")
PY
}
_guard_live_agent_venv

CONSTRAINTS_FILE="${MIOS_HERMES_CONSTRAINTS:-/usr/share/mios/agents/constraints.txt}"
PIP_CONSTRAINTS_ARG=""
if [[ -f "$CONSTRAINTS_FILE" ]]; then
    PIP_CONSTRAINTS_ARG="-c ${CONSTRAINTS_FILE}"
else
    mios_warn "Pip constraints ${CONSTRAINTS_FILE} absent"
fi

mios_log "Direct install: repo=${HERMES_REPO} ref=${HERMES_REF} constraints=${PIP_CONSTRAINTS_ARG:-none}"

_missing=""
for tool in python3 git; do
    command -v "$tool" >/dev/null 2>&1 || _missing="${_missing} ${tool}"
done
if [[ -n "$_missing" ]]; then
    mios_warn "Missing build tools:${_missing}"
    exit 0
fi

PIP_OFFLINE_ARGS=""
LOCAL_SOURCE=""
if [ -d "/usr/share/mios/vendored/hermes-agent" ]; then
    mios_log "Found offline vendored hermes-agent directory"
    LOCAL_SOURCE="/usr/share/mios/vendored/hermes-agent"
elif [ -f "/usr/share/mios/vendored/hermes-agent.zip" ]; then
    mios_log "Found offline vendored hermes-agent.zip, extracting"
    unzip -tq /usr/share/mios/vendored/hermes-agent.zip >/dev/null
    _hermes_unpack="$(mktemp -d)"
    trap 'rm -rf -- "$_hermes_unpack"' EXIT
    unzip -q /usr/share/mios/vendored/hermes-agent.zip -d "$_hermes_unpack"
    LOCAL_SOURCE="$_hermes_unpack/hermes-agent"
    [[ -f "$LOCAL_SOURCE/pyproject.toml" || -f "$LOCAL_SOURCE/setup.py" ]] \
        || { mios_err "Hermes ZIP has no Python project root"; exit 1; }
elif [ -f "/usr/share/mios/vendored/hermes_agent.whl" ]; then
    mios_log "Found offline vendored hermes_agent.whl"
    LOCAL_SOURCE="/usr/share/mios/vendored/hermes_agent.whl"
elif [ -f "/usr/share/mios/vendored/wheels/hermes_agent.tar.gz" ]; then
    mios_log "Found offline vendored hermes_agent.tar.gz, extracting"
    _validate_hermes_tar /usr/share/mios/vendored/wheels/hermes_agent.tar.gz
    _hermes_unpack="$(mktemp -d)"
    trap 'rm -rf -- "$_hermes_unpack"' EXIT
    tar -xzf /usr/share/mios/vendored/wheels/hermes_agent.tar.gz \
        -C "$_hermes_unpack"
    # Take whatever single top-level directory the archive unpacked to, rather
    # than hardcoding the upstream's branch-derived name (hermes-agent-main).
    for _cand in "$_hermes_unpack"/*/; do
        [ -f "${_cand}pyproject.toml" ] || [ -f "${_cand}setup.py" ] || continue
        LOCAL_SOURCE="${_cand%/}"
        break
    done
    [ -n "$LOCAL_SOURCE" ] \
        || { mios_err "Hermes archive has no Python project root"; exit 1; }
fi

# Validate source before creating or changing the shared interpreter or vendor tree.
install -d -m 0755 "${AGENTS_ROOT}" "${VENV_ROOT}" "${BIN_DIR}"
VENV_PY=python3
for _py in python3.13 python3.12 python3.11; do
    command -v "${_py}" >/dev/null 2>&1 && { VENV_PY="${_py}"; break; }
done
"$VENV_PY" -c 'import sys; sys.exit(not (3, 11) <= sys.version_info[:2] < (3, 14))' \
    || { mios_err "Hermes requires Python >=3.11,<3.14"; exit 1; }
mios_log "Venv interpreter: ${VENV_PY}"
"${VENV_PY}" -m venv "${VENV_DIR}"
if [ -x "${VENV_DIR}/bin/${VENV_PY}" ]; then
    ln -sf "${VENV_PY}" "${VENV_DIR}/bin/python3"
    ln -sf "${VENV_PY}" "${VENV_DIR}/bin/python"
fi

# Upstream refuses wheel/sdist builds. Editable installs must point at the
# persistent vendor tree, never at the temporary archive extraction.
if [ -n "$LOCAL_SOURCE" ]; then
    PIP_OFFLINE_ARGS="--no-index --find-links=/usr/share/mios/vendored/wheels/"
    if [[ -d "$LOCAL_SOURCE" ]]; then
        [[ "$LOCAL_SOURCE" -ef "$VENV_ROOT" ]] || cp -a "$LOCAL_SOURCE/." "$VENV_ROOT/"
        INSTALL_TARGET=(-e "$VENV_ROOT")
    else
        INSTALL_TARGET=("$LOCAL_SOURCE")
    fi
else
    # No usable vendored source. That is fine for an online build, but on an
    # offline/air-gapped build the clone below cannot succeed, and failing
    # quietly is what let the broken vendored asset go unnoticed.
    if [[ "${MIOS_ONLINE_BUILD:-0}" != "1" ]]; then
        mios_warn "OFFLINE build found no usable vendored hermes-agent source" \
                  "(checked vendored/hermes-agent{,.zip}, hermes_agent.whl," \
                  "wheels/hermes_agent.tar.gz) -- falling back to a network clone"
    fi
    if [ ! -d "${VENV_ROOT}/.git" ]; then
        mios_log "Cloning ${HERMES_REPO} to ${VENV_ROOT}"
        rm -rf "${VENV_ROOT}"
        git clone --depth 1 --branch "${HERMES_REF}" "${HERMES_REPO}" "${VENV_ROOT}" 2>/dev/null || \
            git clone "${HERMES_REPO}" "${VENV_ROOT}" 2>/dev/null || true
    fi
    INSTALL_TARGET=(-e "$VENV_ROOT")
    if [ -d "/usr/share/mios/vendored/wheels" ]; then
        PIP_OFFLINE_ARGS="--find-links=/usr/share/mios/vendored/wheels/"
        if [[ "${MIOS_ONLINE_BUILD:-0}" != "1" ]]; then
            PIP_OFFLINE_ARGS="--no-index --find-links=/usr/share/mios/vendored/wheels/"
        fi
    fi
fi

if [[ -n "${PIP_OFFLINE_ARGS:-}" ]]; then
    "${VENV_DIR}/bin/pip" install --no-input --disable-pip-version-check ${PIP_OFFLINE_ARGS} --only-binary=:all: setuptools wheel 2>/dev/null || true
elif [[ "${MIOS_ONLINE_BUILD:-0}" == "1" ]]; then
    "${VENV_DIR}/bin/pip" install --no-input --disable-pip-version-check setuptools wheel 2>/dev/null || true
fi

_REQ_ARGS=()
_REQ_FILES="$(get_package_list_setting ai python_requirements)"
[[ -n "${_REQ_FILES// }" ]] || { mios_err "[packages.ai].python_requirements is empty"; exit 1; }
for _req in ${_REQ_FILES}; do
    _req="/${_req#/}"
    [[ -f "$_req" ]] || { mios_err "Missing agent runtime requirements: $_req"; exit 1; }
    _REQ_ARGS+=(-r "$_req")
done
# --- hash-locked offline install (Law 12 BAKE-NOT-FETCH) -----------------------
# [packages.ai].python_lock names a pinned requirements.lock (name==ver with
# --hash=sha256:). When present, the venv is built ONLY from vendored wheels:
# --no-index --only-binary=:all: --require-hashes, no retry, no network. The
# resolved package set is then verified against the lock and written to the SBOM
# so two builds provably carry the same set.
# LOCKED-INSTALL-BEGIN
_PY_LOCK_REL="$(get_package_list_setting ai python_lock 2>/dev/null | tr -d '[:space:]' || true)"
_PY_LOCK="${MIOS_HERMES_LOCK:-${_PY_LOCK_REL:+/${_PY_LOCK_REL#/}}}"
SBOM_DIR="${MIOS_AGENT_SBOM_DIR:-/usr/share/mios/sbom}"
_locked_install() {
    local wheels="${MIOS_VENDORED_WHEELS:-/usr/share/mios/vendored/wheels/}" pip="${VENV_DIR}/bin/pip"
    [[ -f "$_PY_LOCK" && ! -L "$_PY_LOCK" && -r "$_PY_LOCK" ]] \
        || { mios_err "Lock ${_PY_LOCK} must be a readable non-symlink regular file"; return 1; }
    [[ -d "$wheels" && -r "$wheels" ]] && compgen -G "${wheels%/}/*.whl" >/dev/null \
        || { mios_err "Vendored wheel directory ${wheels} is missing or contains no .whl files"; return 1; }
    grep -q -- '--hash=sha256:' "$_PY_LOCK" \
        || { mios_err "Lock ${_PY_LOCK} carries no --hash=sha256 entries"; return 1; }
    "$pip" install --no-input --disable-pip-version-check --no-index --find-links="$wheels" \
        --only-binary=:all: --require-hashes --no-deps -r "$_PY_LOCK" || return 1
    "$pip" install --no-input --disable-pip-version-check --no-index --no-build-isolation \
        --no-deps "${INSTALL_TARGET[@]}" || return 1
    install -d -m 0755 "$SBOM_DIR"
    "${VENV_DIR}/bin/python3" - "$_PY_LOCK" "${SBOM_DIR}/agent-venv-packages.txt" <<'PY' || return 1
import platform, re, sys, hashlib
from importlib import metadata
norm = lambda n: re.sub(r"[-_.]+", "-", n).lower()
want = {}
for line in open(sys.argv[1]):
    m = re.match(r"\s*([A-Za-z0-9._-]+)==([^\s;\\]+)(?:\s*;\s*platform_machine==\"(\w+)\")?", line)
    if m and m[3] in (None, platform.machine()):
        want[norm(m[1])] = m[2]
have = {norm(d.metadata["Name"]): d.version for d in metadata.distributions()}
missing = sorted(k for k, v in want.items() if have.get(k) != v)
if missing:
    sys.exit("venv differs from lock: " + ", ".join(missing))
body = "".join(f"{k}=={have[k]}\n" for k in sorted(have))
open(sys.argv[2], "w").write(body + "# sha256 " + hashlib.sha256(body.encode()).hexdigest() + "\n")
PY
}
# LOCKED-INSTALL-END
_venv_pip_ok=""
if [[ -n "$_PY_LOCK" ]]; then
    if [[ -f "$_PY_LOCK" ]]; then
        _locked_install || { mios_err "Hash-locked offline agent-venv install failed"; exit 1; }
        _venv_pip_ok=1
    elif [[ "${MIOS_ONLINE_BUILD:-0}" != "1" ]]; then
        mios_err "Python lock ${_PY_LOCK} missing; offline bakes require the hash-locked wheel set"
        exit 1
    else
        mios_warn "Python lock ${_PY_LOCK} missing; online build falls back to unlocked resolve"
    fi
elif [[ "${MIOS_ONLINE_BUILD:-0}" != "1" ]]; then
    mios_err "[packages.ai].python_lock is unset; offline bakes require a hash-locked wheel set"
    exit 1
fi
# Retries may fall back to the package index only on an explicitly online
# build; an offline bake keeps --no-index on every attempt so it never
# silently reaches the network.
_PIP_ARGS_RETRY="${PIP_OFFLINE_ARGS}"
if [[ "${MIOS_ONLINE_BUILD:-0}" == "1" ]]; then
    _PIP_ARGS_RETRY="${PIP_OFFLINE_ARGS//--no-index/}"
fi
for _venv_attempt in 1 2 3; do
    [ -n "${_venv_pip_ok}" ] && break
    _pa="${PIP_OFFLINE_ARGS}"
    [ "${_venv_attempt}" -ge 2 ] && _pa="${_PIP_ARGS_RETRY}"
    if "${VENV_DIR}/bin/pip" install --no-input --disable-pip-version-check --no-build-isolation ${_pa} ${PIP_CONSTRAINTS_ARG} \
            "${INSTALL_TARGET[@]}" "${_REQ_ARGS[@]}" \
            aiohttp websockets "discord.py>=2.4,<3" "psycopg[binary]" "firecrawl-py" \
            "smolagents>=1.0.0" "litellm>=1.0.0" "mcp>=2.1.1,<3" 2>&1 | tail -8; then
        _venv_pip_ok=1; break
    fi
    if [ "${_venv_attempt}" -eq 1 ]; then
        mios_warn "Agent-venv offline install incomplete"
    else
        mios_warn "Agent-venv pip install attempt ${_venv_attempt}/3 failed"
    fi
    sleep $((_venv_attempt*8))
done
if [ -z "${_venv_pip_ok}" ]; then
    mios_err "Agent-venv pip install failed after 3 attempts"
    exit 1
fi

# bin/hermes alone proves nothing: require both current upstream packages to
# resolve inside the venv or its configured persistent editable source.
if ! _check_hermes_imports
then
    mios_err "Hermes venv incomplete: hermes_cli or gateway is not importable in ${VENV_DIR}"
    exit 1
fi

if [[ -x "${VENV_DIR}/bin/hermes" ]]; then
    install -d -m 0755 "${BIN_DIR}"
    ln -sf "${VENV_DIR}/bin/hermes" "${BIN_DIR}/hermes"
    mios_ok "Installed ${VENV_DIR}/bin/hermes -> ${BIN_DIR}/hermes"
    record_version "hermes-agent" "${HERMES_REF}" "$(${VENV_DIR}/bin/hermes --version 2>&1 | head -1)" 2>/dev/null || true
else
    mios_err "Pip succeeded but no 'hermes' entry-point in venv"
    exit 1
fi

shopt -s nullglob
for site_packages in "${VENV_DIR}/lib/"python*/site-packages; do
    searxng_dir="${site_packages}/plugins/web/searxng"
    if [[ -d "$searxng_dir" && ! -f "${searxng_dir}/plugin.yaml" ]]; then
        cat > "${searxng_dir}/plugin.yaml" <<YAML
name: searxng
kind: backend
version: ${MIOS_VERSION:-Unknown}
description: SearXNG web-search provider (the local self-hosted instance at SEARXNG_URL, port key searxng).
register: plugins.web.searxng:register
YAML
        mios_ok "Seeded ${searxng_dir#${VENV_DIR}/}/plugin.yaml"
    fi
    firecrawl_dir="${site_packages}/plugins/web/firecrawl"
    if [[ -d "$firecrawl_dir" && ! -f "${firecrawl_dir}/plugin.yaml" ]]; then
        cat > "${firecrawl_dir}/plugin.yaml" <<YAML
name: firecrawl
kind: backend
version: ${MIOS_VERSION:-Unknown}
description: Firecrawl web provider (self-hosted at FIRECRAWL_API_URL; DORMANT -- SDK v2 vs container v1 mismatch, web.extract_backend defaults to miosfetch).
register: plugins.web.firecrawl:register
YAML
        mios_ok "Seeded ${firecrawl_dir#${VENV_DIR}/}/plugin.yaml"
    fi
    _mf_src="/usr/share/mios/hermes/plugins/web/miosfetch"
    _mf_dst="${site_packages}/plugins/web/miosfetch"
    if [[ -d "$_mf_src" ]]; then
        install -d "$_mf_dst"
        cp -f "$_mf_src"/provider.py "$_mf_src"/__init__.py "$_mf_src"/plugin.yaml "$_mf_dst"/ 2>/dev/null \
            && mios_ok "Deployed miosfetch plugin -> ${_mf_dst#${VENV_DIR}/}"
    fi
    _wt="${site_packages}/tools/web_tools.py"
    if [[ -f "$_wt" ]] && ! grep -q 'backend == "miosfetch"' "$_wt"; then
        sed -i 's/^    if backend == "exa":/    if backend == "miosfetch":  # MiOS offline direct-fetch provider (stdlib; always usable)\n        return True\n    if backend == "exa":/' "$_wt" \
            && mios_ok "Patched web_tools._is_backend_available for miosfetch"
    fi
done
shopt -u nullglob

if command -v git >/dev/null 2>&1; then
    DASH_TMP=$(mktemp -d)
    if (cd "$DASH_TMP" && git archive --remote="${HERMES_REPO}" "${HERMES_REF}" plugins 2>/dev/null | tar -x 2>/dev/null) ||
       git clone --depth 1 --branch "${HERMES_REF}" --filter=blob:none --sparse "${HERMES_REPO}" "$DASH_TMP/repo" 2>&1 | tail -3 &&
       (cd "$DASH_TMP/repo" && git sparse-checkout set plugins 2>/dev/null) ; then
        DASH_SRC="$DASH_TMP/plugins"
        [[ -d "$DASH_TMP/repo/plugins" ]] && DASH_SRC="$DASH_TMP/repo/plugins"
        shopt -s nullglob
        for site_packages in "${VENV_DIR}/lib/"python*/site-packages; do
            for plugin_name in kanban example-dashboard hermes-achievements; do
                src_dash="$DASH_SRC/$plugin_name/dashboard"
                dst_dash="$site_packages/plugins/$plugin_name/dashboard"
                if [[ -d "$src_dash" && -d "$dst_dash" ]]; then
                    [[ -f "$src_dash/manifest.json" && ! -f "$dst_dash/manifest.json" ]] && \
                        cp "$src_dash/manifest.json" "$dst_dash/manifest.json"
                    if [[ -d "$src_dash/dist" ]]; then
                        mkdir -p "$dst_dash/dist"
                        cp -n "$src_dash/dist/"*.{js,css} "$dst_dash/dist/" 2>/dev/null || true
                    fi
                fi
            done
        done
        shopt -u nullglob
        rm -rf "$DASH_TMP"
        mios_ok "Seeded plugins/{kanban,example-dashboard,hermes-achievements}/dashboard/{manifest.json,dist}"
    else
        mios_warn "Could not fetch upstream dashboard manifests; kanban tab will not appear"
        rm -rf "$DASH_TMP"
    fi
fi

if ! "${VENV_DIR}/bin/python3" -c "import fastapi, uvicorn, ptyprocess" 2>/dev/null; then
    if "${VENV_DIR}/bin/pip" install --no-input --disable-pip-version-check ${PIP_CONSTRAINTS_ARG} \
            "fastapi>=0.110" "uvicorn[standard]>=0.30" "python-multipart" "ptyprocess>=0.7" 2>&1 | tail -3; then
        mios_ok "Installed fastapi + uvicorn + ptyprocess into venv"
    else
        mios_warn "Dashboard runtime deps install failed"
    fi
fi

if ! "${VENV_DIR}/bin/python3" -c "from importlib.metadata import version; assert int(version('mcp').split('.')[0]) >= 2" 2>/dev/null; then
    if "${VENV_DIR}/bin/pip" install --no-input --disable-pip-version-check ${PIP_CONSTRAINTS_ARG} "mcp>=2.1.1,<3" 2>&1 | tail -3; then
        mios_ok "Installed mcp SDK into venv"
    else
        mios_warn "Mcp SDK install failed"
    fi
fi

TOK_BACKEND="${MIOS_TOKENIZER_BACKEND:-}"
TOK_ENCODING="${MIOS_TOKENIZER_ENCODING:-}"
TOK_CACHE_DIR="${MIOS_TOKENIZER_CACHE_DIR:-}"
if [[ "$TOK_BACKEND" == "tiktoken" ]]; then
    if ! "${VENV_DIR}/bin/python3" -c "import tiktoken" 2>/dev/null; then
        if "${VENV_DIR}/bin/pip" install --no-input --disable-pip-version-check ${PIP_CONSTRAINTS_ARG} "tiktoken>=0.7" 2>&1 | tail -3; then
            mios_ok "Installed tiktoken into the agent venv"
        else
            mios_warn "Tiktoken install failed"
        fi
    fi
    if [[ -n "$TOK_ENCODING" && -n "$TOK_CACHE_DIR" ]] && "${VENV_DIR}/bin/python3" -c "import tiktoken" 2>/dev/null; then
        mkdir -p "$TOK_CACHE_DIR" 2>/dev/null || true
        if TIKTOKEN_CACHE_DIR="$TOK_CACHE_DIR" "${VENV_DIR}/bin/python3" \
                -c "import sys, tiktoken; tiktoken.get_encoding(sys.argv[1])" "$TOK_ENCODING" 2>&1 | tail -2; then
            mios_ok "Pre-warmed tiktoken encoding ${TOK_ENCODING} into ${TOK_CACHE_DIR}"
        else
            mios_warn "Tiktoken encoding pre-warm failed"
        fi
    fi
fi

if ! "${VENV_DIR}/bin/python3" -c "import smolagents, litellm" 2>/dev/null; then
    if "${VENV_DIR}/bin/pip" install --no-input --disable-pip-version-check ${PIP_CONSTRAINTS_ARG} \
            "smolagents>=1.0.0" "litellm>=1.0.0" 2>&1 | tail -3; then
        mios_ok "Installed smolagents + litellm into the agent venv"
    else
        mios_warn "Smolagents + litellm install failed"
    fi
fi

_guard_hermes_dashboard_build() {
    python3 - <<'PY'
from pathlib import Path
import sys
marker = Path("/run/.containerenv")
values = dict(line.split("=", 1) for line in marker.read_text().splitlines() if "=" in line) if marker.is_file() else {}
values = {k: v.strip().strip("\"'") for k, v in values.items()}
name, engine = values.get("name", ""), values.get("engine", "")
safe_name = bool(name) and all(c.isascii() and (c.isalnum() or c in "-_.") for c in name)
named_dev = safe_name and engine.startswith("podman-") and (name == "podman-MiOS-DEV" or name.startswith("podman-MiOS-DEV-"))
image_bake = safe_name and engine.startswith("buildah-") and name.endswith("-working-container")
if not (named_dev or image_bake):
    sys.exit("Hermes dashboard build requires the actual MiOS-DEV container or its image bake; refusing live npm")
PY
}

_hermes_dashboard_dist_root() {
    MIOS_TOML_ROOT="$STAGE_ROOT" "${MIOS_TOML_GET:-$STAGE_ROOT/usr/libexec/mios/mios-toml-get}" --vendor --section units | python3 -c '
import json, pathlib, sys
service = json.load(sys.stdin)["hermes-dashboard.service"]["Service"]
values = [v for k, v in service.items() if k == "Environment" or k.startswith("Environment#")]
assignments = [a for v in values for a in (v if isinstance(v, list) else [v])]
roots = [a.split("=", 1)[1] for a in assignments if a.startswith("HERMES_WEB_DIST=")]
if len(roots) != 1 or not pathlib.Path(roots[0]).is_absolute() or roots[0] == "/":
    sys.exit("Hermes dashboard SSOT must declare one absolute HERMES_WEB_DIST")
print(roots[0])'
}

_install_hermes_dashboard_dist() {
    python3 - "$1" "$2" "$3" <<'PY'
from html.parser import HTMLParser
from pathlib import Path, PurePosixPath
from urllib.parse import urlsplit
import hashlib, json, os, shutil, sys, tempfile
source, built, destination = map(Path, sys.argv[1:])
class References(HTMLParser):
    def __init__(self):
        super().__init__()
        self.refs, self.scripts = [], []
    def handle_starttag(self, tag, attrs):
        attrs = dict(attrs)
        ref = attrs.get("src") if tag == "script" else attrs.get("href") if tag == "link" else None
        if ref:
            self.refs.append(ref)
            if tag == "script": self.scripts.append(ref)
index = built / "index.html"
if not index.is_file() or not index.stat().st_size:
    sys.exit("Hermes dashboard artifact has no nonempty index.html")
parser = References()
parser.feed(index.read_text(encoding="utf-8"))
if not parser.scripts:
    sys.exit("Hermes dashboard artifact has no compiled script; API-only stubs are not a SPA")
for ref in parser.refs:
    url = urlsplit(ref)
    path = PurePosixPath(url.path)
    asset = built / url.path.lstrip("/")
    if url.scheme or url.netloc or ".." in path.parts or not asset.resolve().is_relative_to(built.resolve()):
        sys.exit("Hermes dashboard artifact references an external or escaping asset")
    if not asset.is_file() or not asset.stat().st_size:
        sys.exit(f"Hermes dashboard artifact is incomplete: {url.path}")
if not any(urlsplit(ref).path.startswith("/assets/") and urlsplit(ref).path.endswith(".js") for ref in parser.scripts):
    sys.exit("Hermes dashboard artifact has no compiled assets/*.js")
if not destination.is_absolute() or destination == Path("/") or destination.is_symlink():
    sys.exit("Hermes dashboard destination must be an absolute non-symlink directory")
if destination.exists() and not destination.is_dir():
    sys.exit("Hermes dashboard destination is not a directory")
for file in built.rglob("*"):
    if file.is_symlink(): sys.exit("Hermes dashboard artifact contains a symlink")
sha = lambda p: hashlib.sha256(p.read_bytes()).hexdigest()
inputs = {rel: sha(source / rel) for rel in ("hermes_cli/main.py", "hermes_cli/web_server.py", "web/package.json", "package-lock.json")}
files = {str(p.relative_to(built)): {"bytes": p.stat().st_size, "sha256": sha(p)} for p in sorted(built.rglob("*")) if p.is_file()}
receipt = {"schema": 1, "source": "installed persistent Hermes vendor tree", "source_inputs_sha256": inputs, "assets": files}
destination.parent.mkdir(parents=True, exist_ok=True)
staged = Path(tempfile.mkdtemp(prefix=".mios-hermes-dashboard-", dir=destination.parent))
previous = staged.with_name(staged.name + ".previous")
try:
    shutil.copytree(built, staged, dirs_exist_ok=True)
    staged.chmod(0o755)
    for item in staged.rglob("*"):
        item.chmod(0o755 if item.is_dir() else 0o644)
    (staged / "mios-dashboard-artifact.json").write_text(json.dumps(receipt, indent=2) + "\n")
    (staged / "mios-dashboard-artifact.json").chmod(0o644)
    if destination.exists(): os.replace(destination, previous)
    try:
        os.replace(staged, destination)
    except BaseException:
        if previous.exists(): os.replace(previous, destination)
        raise
    if previous.exists(): shutil.rmtree(previous)
finally:
    if staged.exists(): shutil.rmtree(staged)
print(f"Hermes dashboard installed: {len(files)} files, {sum(v['bytes'] for v in files.values())} bytes")
PY
}

_BUILD_SPA() {
    _guard_hermes_dashboard_build || return 1
    command -v node >/dev/null 2>&1 || { mios_err "Node not installed in MiOS-DEV"; return 1; }
    command -v npm >/dev/null 2>&1 || { mios_err "npm not installed in MiOS-DEV"; return 1; }
    # Build the same validated, persistent source that supplies the editable
    # backend. Never resolve another floating ref for the frontend.
    [[ -s "$VENV_ROOT/package-lock.json" && -s "$VENV_ROOT/web/package.json" ]] \
        || { mios_err "Hermes vendor tree has no locked web workspace"; return 1; }
    local lock_sha
    lock_sha="$(sha256sum "$VENV_ROOT/package-lock.json" | cut -d' ' -f1)"
    if ! (cd "$VENV_ROOT" && npm ci --workspace=web --include-workspace-root=false \
            --ignore-scripts --no-audit --no-fund); then
        mios_err "Hermes dashboard locked npm install failed"; return 1
    fi
    if ! (cd "$VENV_ROOT" && npm run build --workspace=web); then
        mios_err "Hermes dashboard build failed"; return 1
    fi
    [[ "$(sha256sum "$VENV_ROOT/package-lock.json" | cut -d' ' -f1)" == "$lock_sha" ]] \
        || { mios_err "Hermes dashboard build changed its pinned lockfile"; return 1; }
    local built="$VENV_ROOT/hermes_cli/web_dist" destination
    local strip_helper="$STAGE_ROOT/automation/support/hermes-dashboard-strip-externals.py"
    [[ -f "$strip_helper" ]] || { mios_err "Hermes dashboard strip-externals helper missing"; return 1; }
    python3 "$strip_helper" "$built" || return 1
    destination="$(_hermes_dashboard_dist_root)" || return 1
    _install_hermes_dashboard_dist "$VENV_ROOT" "$built" "$destination" || return 1
    mios_ok "Hermes dashboard real SPA installed at $destination"
}

_install_prebuilt_hermes_dashboard_dist() {
    local staged result
    staged="$(mktemp -d)" || return 1
    if ! python3 - "$1" "$2" "$3" "$staged" <<'PY'
from pathlib import Path, PurePosixPath
import hashlib, json, re, sys, tarfile
source, archive, expected, staged = Path(sys.argv[1]), Path(sys.argv[2]), sys.argv[3], Path(sys.argv[4])
sha = lambda p: hashlib.sha256(p.read_bytes()).hexdigest()
if not re.fullmatch(r"[0-9a-f]{64}", expected) or sha(archive) != expected:
    sys.exit("Hermes dashboard prebuilt archive digest differs from SSOT")
with tarfile.open(archive) as tar:
    members = tar.getmembers()
    if len(members) > 4096 or sum(m.size for m in members) > 32 * 1024 * 1024:
        sys.exit("Hermes dashboard prebuilt archive exceeds its bounded artifact size")
    names = set()
    for item in members:
        path = PurePosixPath(item.name)
        if path.is_absolute() or ".." in path.parts or item.name in names or not (item.isfile() or item.isdir()):
            sys.exit("Hermes dashboard prebuilt archive has an unsafe member")
        names.add(item.name)
    tar.extractall(staged, filter="data")
receipt = staged / "mios-dashboard-artifact.json"
metadata = json.loads(receipt.read_text())
inputs = ("hermes_cli/main.py", "hermes_cli/web_server.py", "web/package.json", "package-lock.json")
if metadata.get("schema") != 1 or set(metadata.get("source_inputs_sha256", {})) != set(inputs):
    sys.exit("Hermes dashboard prebuilt artifact has no complete paired-source receipt")
if any(metadata["source_inputs_sha256"][rel] != sha(source / rel) for rel in inputs):
    sys.exit("Hermes dashboard prebuilt artifact does not match the installed backend and lockfile")
files = {str(p.relative_to(staged)): p for p in staged.rglob("*") if p.is_file() and p != receipt}
if set(files) != set(metadata.get("assets", {})):
    sys.exit("Hermes dashboard prebuilt artifact file inventory differs from its receipt")
for rel, p in files.items():
    if metadata["assets"][rel] != {"bytes": p.stat().st_size, "sha256": sha(p)}:
        sys.exit("Hermes dashboard prebuilt artifact asset differs from its receipt")
# The normal publisher revalidates real index/assets and writes a fresh receipt
# from the persistent installed source, without including the receipt in itself.
receipt.unlink()
PY
    then
        rm -rf -- "$staged"
        return 1
    fi
    if _install_hermes_dashboard_dist "$1" "$staged" "$4"; then result=0; else result=$?; fi
    rm -rf -- "$staged"
    return "$result"
}

_PREPARE_SPA() {
    local settings artifact digest destination
    settings="$(MIOS_TOML_ROOT="$STAGE_ROOT" "${MIOS_TOML_GET:-$STAGE_ROOT/usr/libexec/mios/mios-toml-get}" --vendor --section ai | python3 -c '
import json, pathlib, re, sys
ai = json.load(sys.stdin)
path = ai.get("hermes_dashboard_artifact", "")
digest = ai.get("hermes_dashboard_artifact_sha256", "")
if not isinstance(path, str) or not pathlib.Path(path).is_absolute() or not re.fullmatch(r"[0-9a-f]{64}", digest):
    sys.exit("Hermes dashboard requires its SSOT prebuilt artifact path and SHA256")
print(path + "\n" + digest)')" || return 1
    artifact="${settings%%$'\n'*}"
    digest="${settings#*$'\n'}"
    if [[ -f "$artifact" ]]; then
        destination="$(_hermes_dashboard_dist_root)" || return 1
        _install_prebuilt_hermes_dashboard_dist "$VENV_ROOT" "$artifact" "$digest" "$destination"
    else
        # Source-only image/DEV builds may create the artifact; a live host is
        # rejected by the existing natural-context guard before npm can run.
        _BUILD_SPA
    fi
}

_PREPARE_SPA || { mios_err "Hermes dashboard real SPA was not installed; refusing a stub substitution"; exit 1; }

_VENDOR_OPENUI="${BASH_SOURCE[0]%/*}/support/mios-vendor-openui.sh"
if [[ -x "$_VENDOR_OPENUI" || -f "$_VENDOR_OPENUI" ]]; then
    bash "$_VENDOR_OPENUI" || mios_warn "OpenUI bundle download failed; render panel will report 'bundle missing' until re-run"
else
    mios_warn "Mios-vendor-openui.sh missing at $_VENDOR_OPENUI"
fi

_PTY_PATCH="${BASH_SOURCE[0]%/*}/support/hermes-dashboard-shell-patch.py"
shopt -s nullglob
for site_packages in "${VENV_DIR}/lib/"python*/site-packages; do
    _ws="$site_packages/hermes_cli/web_server.py"
    if [[ -f "$_ws" && -f "$_PTY_PATCH" ]]; then
        if python3 "$_PTY_PATCH" "$_ws" 2>&1 | tail -2; then
            : # ok; idempotent — re-runs are no-ops once marker present
        else
            mios_warn "HERMES_PTY_SHELL patch failed on $_ws"
        fi
    fi
done
shopt -u nullglob

_BGREVIEW_PATCH="${BASH_SOURCE[0]%/*}/support/hermes-background-review-tools-patch.py"
shopt -s nullglob
for site_packages in "${VENV_DIR}/lib/"python*/site-packages; do
    _br="$site_packages/agent/background_review.py"
    if [[ -f "$_br" && -f "$_BGREVIEW_PATCH" ]]; then
        if python3 "$_BGREVIEW_PATCH" "$_br" 2>&1 | tail -2; then
            : # ok; idempotent -- re-runs are no-ops once marker present
        else
            mios_warn "Background-review tool patch failed on $_br"
        fi
    fi
done
shopt -u nullglob

# Hermes' frame title, credit, compact banner and status marks come from the active skin (mios: mios.toml).
_BRAND_PATCH="${BASH_SOURCE[0]%/*}/support/hermes-brand-patch.py"
if [[ -f "${VENV_ROOT}/hermes_cli/banner.py" && -f "$_BRAND_PATCH" ]]; then
    python3 "$_BRAND_PATCH" "$VENV_ROOT" 2>&1 | tail -3 || mios_warn "Brand patch failed on $VENV_ROOT"
fi

# The venv carries mcp 2.x (snake_case fields); Hermes' MCP client reads the 1.x camelCase names, so
# without this every MCP tool call fails (no .isError) and every MCP tool loses its parameters (no .inputSchema).
_MCP_COMPAT_PATCH="${BASH_SOURCE[0]%/*}/support/hermes-mcp-v2-compat-patch.py"
if [[ -f "${VENV_ROOT}/tools/mcp_tool.py" && -f "$_MCP_COMPAT_PATCH" ]]; then
    python3 "$_MCP_COMPAT_PATCH" "$VENV_ROOT" 2>&1 | tail -2 || mios_warn "MCP 2.x compat patch failed on $VENV_ROOT"
fi

OPENCODE_VERSION="${MIOS_OPENCODE_VERSION:-latest}"
OPENCODE_INSTALL_URL="${MIOS_OPENCODE_INSTALL_URL:-https://opencode.ai/install}"
OPENCODE_BIN="${MIOS_OPENCODE_BIN:-/usr/lib/mios/agents/opencode/bin/opencode}"
OPENCODE_BIN_DIR="$(dirname "${OPENCODE_BIN}")"
OPENCODE_ROOT="$(dirname "${OPENCODE_BIN_DIR}")"
OPENCODE_CONFIG="${MIOS_OPENCODE_CONFIG:-/etc/mios/opencode/opencode.json}"
OPENCODE_CONFIG_DIR="$(dirname "${OPENCODE_CONFIG}")"
OPENCODE_VENDOR_CONFIG=/usr/share/mios/opencode/opencode.json

mios_log "Opencode phase: version=${OPENCODE_VERSION} root=${OPENCODE_ROOT}"

if [[ -f "${OPENCODE_VENDOR_CONFIG}" ]]; then
    if install -d -m 0750 "${OPENCODE_CONFIG_DIR}" 2>/dev/null; then
        if [[ ! -f "${OPENCODE_CONFIG}" ]]; then
            if install -m 0640 "${OPENCODE_VENDOR_CONFIG}" "${OPENCODE_CONFIG}"; then
                if getent group mios-ai >/dev/null 2>&1; then
                    chgrp mios-ai "${OPENCODE_CONFIG}" 2>/dev/null \
                        && chmod 0640 "${OPENCODE_CONFIG}" 2>/dev/null || true
                fi
                mios_ok "Landed opencode.json -> ${OPENCODE_CONFIG}"
            else
                mios_warn "Failed to land opencode.json into ${OPENCODE_CONFIG}"
            fi
        else
            mios_skip "${OPENCODE_CONFIG} already present (admin override) -- not overwriting"
        fi
    else
        mios_warn "Could not create ${OPENCODE_CONFIG_DIR}"
    fi
else
    mios_warn "Vendored ${OPENCODE_VENDOR_CONFIG} missing"
fi

_oc_missing=""
for tool in curl bash; do
    command -v "$tool" >/dev/null 2>&1 || _oc_missing="${_oc_missing} ${tool}"
done
if [[ -n "$_oc_missing" ]]; then
    mios_warn "Opencode phase: missing tools:${_oc_missing}"
elif [[ -x "${OPENCODE_BIN}" ]]; then
    mios_skip "opencode binary already present at ${OPENCODE_BIN} -- skipping fetch"
elif ! install -d -m 0755 "${OPENCODE_ROOT}" "${OPENCODE_BIN_DIR}" 2>/dev/null; then
    mios_warn "Mkdir ${OPENCODE_ROOT} failed"
elif ! curl -fsSL --max-time 60 "${OPENCODE_INSTALL_URL}" -o /tmp/opencode-install.sh; then
    mios_warn "Could not fetch opencode installer from ${OPENCODE_INSTALL_URL}"
else
    _oc_ver_env=""
    if [[ "${OPENCODE_VERSION}" != "latest" && -n "${OPENCODE_VERSION}" ]]; then
        _oc_ver_env="${OPENCODE_VERSION}"
    fi
    OPENCODE_INSTALL_DIR="${OPENCODE_BIN_DIR}" \
    OPENCODE_VERSION="${_oc_ver_env}" \
        bash /tmp/opencode-install.sh 2>&1 | tail -10 || \
        mios_warn "Opencode installer exited non-zero"
    rm -f /tmp/opencode-install.sh 2>/dev/null || true

    if [[ ! -x "${OPENCODE_BIN}" ]]; then
        for cand in "${OPENCODE_BIN_DIR}/opencode" "${OPENCODE_ROOT}/opencode" \
                    "${HOME:-/root}/.opencode/bin/opencode" /root/.opencode/bin/opencode \
                    /var/home/mios/.opencode/bin/opencode; do
            if [[ -x "$cand" ]]; then
                if [[ "$cand" != "${OPENCODE_BIN}" ]]; then
                    install -d -m 0755 "${OPENCODE_BIN_DIR}"
                    install -m 0755 "$cand" "${OPENCODE_BIN}" \
                        && mios_ok "Copied opencode ${cand} -> ${OPENCODE_BIN}"
                fi
                break
            fi
        done
    fi

    if [[ -x "${OPENCODE_BIN}" ]]; then
        ln -sf "${OPENCODE_BIN}" /usr/local/bin/opencode 2>/dev/null || true
        record_version "opencode" "${OPENCODE_VERSION}" "$("${OPENCODE_BIN}" --version 2>&1 | head -1 || echo unknown)" 2>/dev/null || true
        mios_ok "Installed opencode ${OPENCODE_BIN}"
    else
        mios_warn "Opencode binary not found at ${OPENCODE_BIN} or fallbacks"
    fi
fi

# The interactive agent catalog is owned by the development container.
mios_ok "Done"
exit 0

#!/bin/bash
# AI-hint: Bootstraps the MiOS agent workspace by regenerating directory manifests, syncing Wiki docs, building the RAG knowledge base, and refreshing environment configs to prepare the system for agent interaction.
# AI-related: /etc/mios/profile.toml

set -euo pipefail

echo "[ai-bootstrap] Initializing 'MiOS' agent workspace"

if [[ -f ".env.mios" ]]; then
    echo "[ai-bootstrap] Loading legacy environment from .env.mios"
    set -a
    source .env.mios
    set +a
fi

_mios_generate() {
    local subcmd="$1"; shift
    local bin=""
    for cand in "${MIOS_GEN_BIN:-}" \
                "$(command -v mios-gen 2>/dev/null || true)" \
                "tools/native/target/release/mios-gen" \
                "tools/native/target/debug/mios-gen" \
                "/usr/libexec/mios/mios-gen"; do
        if [[ -n "$cand" && -x "$cand" ]]; then
            bin="$cand"
            break
        fi
    done
    if [[ -n "$bin" ]]; then
        "$bin" "$subcmd" "$@"
    else
        echo "[ai-bootstrap] WARN: mios-gen not found; skipping $subcmd (build: cd tools/native && cargo build -p mios-gen)"
        return 1
    fi
}

echo "[ai-bootstrap] Generating directory manifests"
_mios_generate ai-manifest || echo "[ai-bootstrap] WARN: manifest generation failed"

echo "[ai-bootstrap] Syncing Wiki"
_mios_generate sync-wiki || echo "[ai-bootstrap] WARN: wiki sync failed"

if [[ -f "usr/libexec/mios/mios-manual" ]]; then
    echo "[ai-bootstrap] Generating manual audit index"
    [[ -f "tools/dev/journal-sync.py" ]] && { python3 tools/dev/journal-sync.py || true; }
    python3 usr/libexec/mios/mios-manual audit --json > usr/share/mios/reference/audit-index.json || echo "[ai-bootstrap] WARN: manual audit index generation failed"
fi

if [[ -d "agents/research" ]]; then
    echo "[ai-bootstrap] Initializing agents/research scratchpad"
else
    echo "[ai-bootstrap] WARN: agents/research directory not found"
fi

echo "[ai-bootstrap] Refreshing environment configs and dotfiles via tools/dev/refresh-env.py"
if [[ -f "tools/dev/refresh-env.py" ]]; then
    python3 tools/dev/refresh-env.py
else
    echo "[ai-bootstrap] WARN: tools/dev/refresh-env.py not found"
fi

echo "[ai-bootstrap] Workspace initialization complete"

echo "[ai-bootstrap] Copying artifacts/repo-rag-snapshot.json.gz into .ai/foundation/shared-tmp/ and agents/research/"
if [[ -f "artifacts/repo-rag-snapshot.json.gz" ]]; then
    mkdir -p .ai/foundation/shared-tmp/
    cp artifacts/repo-rag-snapshot.json.gz .ai/foundation/shared-tmp/latest-context.json.gz
    cp artifacts/repo-rag-snapshot.json.gz agents/research/latest-context.json.gz
    echo "[ai-bootstrap] Context seeded to .ai/foundation/shared-tmp/ and agents/research/"
else
    echo "[ai-bootstrap] WARN: artifacts/repo-rag-snapshot.json.gz not found; skipping seed"
fi

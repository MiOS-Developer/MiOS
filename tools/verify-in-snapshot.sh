#!/usr/bin/env bash
# AI-hint: ROADMAP #2439 isolated verification runner. Checks out a named commit into a private detached git worktree so verification measurements cannot race concurrent edits in the main working tree.
# AI-related: tools/README.md, automation/98-drift-checks.sh

set -euo pipefail

usage() {
    cat <<'EOF'
Usage: tools/verify-in-snapshot.sh [--ref COMMIT] [--keep] -- <cmd> [args...]

Creates an isolated detached git worktree at COMMIT (default: HEAD), exports
MIOS_DRIFT_ROOT=<snapshot> and MIOS_VERIFY_SNAPSHOT_COMMIT=<sha>, runs <cmd>
inside the snapshot, and removes the worktree on exit (preserving exit code).
EOF
}

REF="HEAD"
KEEP=0

while (( $# )); do
    case "$1" in
        --ref)
            REF="${2:?--ref requires a git revision}"
            shift 2
            ;;
        --keep)
            KEEP=1
            shift
            ;;
        -h|--help)
            usage
            exit 0
            ;;
        --)
            shift
            break
            ;;
        *)
            echo "verify-in-snapshot: unknown option '$1' (separate command with --)" >&2
            usage >&2
            exit 2
            ;;
    esac
done

if (( $# == 0 )); then
    echo "verify-in-snapshot: missing command after --" >&2
    usage >&2
    exit 2
fi

REPO_ROOT="$(git rev-parse --show-toplevel)"
COMMIT="$(git -C "$REPO_ROOT" rev-parse --verify "${REF}^{commit}")"
SNAP_DIR="$(mktemp -d "${TMPDIR:-/tmp}/mios-verify-snap.XXXXXX")" || {
    echo "verify-in-snapshot: failed to create temp dir" >&2
    exit 1
}

cleanup() {
    local rc=$?
    if (( KEEP == 0 )); then
        git -C "$REPO_ROOT" worktree remove --force "$SNAP_DIR" >/dev/null 2>&1 || true
        rm -rf "$SNAP_DIR" 2>/dev/null || true
    else
        echo "[verify-in-snapshot] kept snapshot at $SNAP_DIR ($COMMIT)" >&2
    fi
    exit "$rc"
}
trap cleanup EXIT

git -C "$REPO_ROOT" worktree add --quiet --detach "$SNAP_DIR" "$COMMIT"
export MIOS_DRIFT_ROOT="$SNAP_DIR"
export MIOS_VERIFY_SNAPSHOT_COMMIT="$COMMIT"
cd "$SNAP_DIR"
"$@"

#!/usr/bin/env bash
# AI-hint: Explicit bounded development readiness; no autonomous/federation startup.
set -euo pipefail
bundle="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
python3 "$bundle/services.py" start
python3 "$bundle/services.py" check

#!/usr/bin/env bash
# AI-hint: Reverses registered integration; retains namespaced dependencies and evidence.
set -euo pipefail
bundle="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
python3 "$bundle/services.py" stop
python3 "$bundle/manage.py" rollback

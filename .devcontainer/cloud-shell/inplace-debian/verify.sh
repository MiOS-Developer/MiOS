#!/usr/bin/env bash
# AI-hint: Readiness checks for this bounded development profile; no settings writes.
set -euo pipefail
bundle="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
p=/workspace/mios-inplace-dev
r=/workspace/MiOS
MIOS_CASE='Debian bundle' CARGO_TARGET_DIR="$p/target" "$p/env" \
    cargo test --locked --manifest-path "$r/src/mios-rs/Cargo.toml" -p mios-tests cloud
for script in install.sh resume.sh rollback.sh setup-field.sh verify.sh; do
    bash -n "$bundle/$script"
done
"$p/env" "$p/venv/bin/python" "$r/usr/lib/mios/test_mios_callers.py" \
    TestOwner TestProcOwner TestDiagReply TestWhoIsAllowed \
    TestServers.test_the_mcp_servers_refuse_an_account_that_is_not_allowed \
    TestServers.test_a_session_stays_with_the_account_that_opened_it -v
python3 "$bundle/services.py" check
"$p/env" "$p/venv/bin/python" "$bundle/mcp-smoke.py"
"$p/env" "$p/venv/bin/python" "$bundle/http-auth-fixed-smoke.py"
python3 "$bundle/verify-protected.py"

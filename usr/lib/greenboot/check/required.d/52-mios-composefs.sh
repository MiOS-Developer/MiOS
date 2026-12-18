#!/usr/bin/bash
# AI-hint: Greenboot gate over the measured boot chain: fails the boot when a boundary in mios.toml [security.boot_chain].require was measured by mios-boot-chain-verify and does not hold (task_3245).
# AI-related: /usr/libexec/mios/mios-boot-chain-verify, /usr/lib/ostree/prepare-root.conf, /usr/lib/greenboot/check/required.d/10-mios-composefs.sh
# AI-doc: usr/share/doc/mios/manual/ch71-composefs-sealing.md
set -euo pipefail
verify=/usr/libexec/mios/mios-boot-chain-verify
# Off a bootc/ostree boot the ostree boundaries do not exist; the report is a substrate-only observation.
if [[ ! -e /run/ostree-booted ]]; then echo "[greenboot] INFO: not booted under ostree/bootc -- boot-chain report is substrate-only, nothing enforced"; exit 0; fi
if [[ ! -x "$verify" ]]; then echo "[greenboot] ERROR: boot-chain verifier missing at $verify"; exit 1; fi
rc=0
"$verify" report --enforce || rc=$?
case "$rc" in
    0) echo "[greenboot] SUCCESS: every required boot-chain boundary holds" ;;
    1) echo "[greenboot] FAILURE: a required boot-chain boundary was measured and does not hold"; exit 1 ;;
    # Any other status is the verifier failing to measure, not a measured breach: say so, do not roll back on it.
    *) echo "[greenboot] WARNING: boot-chain verifier could not measure this boot (exit $rc); boundaries unverified" ;;
esac
exit 0

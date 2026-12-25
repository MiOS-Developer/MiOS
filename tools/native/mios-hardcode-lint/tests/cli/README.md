# mios-hardcode-lint golden-master corpus (port oracle)

Each `<case>.toml` is a trycmd cmd fixture (`args`, `status.code`, `stdout`,
`stderr`, optional `[env.add]`); `<case>.in/` is its scan root and the working
directory. Expected output was captured from the frozen Python reference
(`_ORACLE_SOURCE` in `tests/test_hardcode_lint_parity.py`, the former
`usr/libexec/mios/mios-hardcode-lint`), not from the native binary. The native
binary must reproduce every fixture byte for byte.

Input files carry a `.fixture` suffix so the repository lint never scans them;
strip it when materialising a case.

Cases: pass, date-in-comment-py/-sh, date-in-string-py, header-bom-ps1,
header-shebang-sh, port-py, port-ip-generic, chpasswd-ventoy, soft
(`MIOS_HARDCODE_LINT_SOFT=1`, exit 0), missing-root, empty-root.

Re-capture: `python3 tests/test-task-2097-capture-golden-master-trycmd.py --capture`
Verify: `cargo test -p mios-hardcode-lint --test cli`, or `python3 tests/test-task-2097-capture-golden-master-trycmd.py`
(set `MIOS_HARDCODE_LINT_BIN` to also replay the native binary).

#!/usr/bin/env python3
# AI-hint: Regression test verifying that 50-mios.sh exports MIOS_AI_GATEWAY_MODEL from MIOS_AI_AGENT_MODEL or unsets it.
# AI-related: etc/profile.d/50-mios.sh, usr/share/mios/ai/system.md, usr/share/mios/mios.toml
# AI-doc: usr/share/doc/mios/manual/tests.md
"""Verify etc/profile.d/50-mios.sh exports MIOS_AI_GATEWAY_MODEL from MIOS_AI_AGENT_MODEL,
and leaves it unset (not empty) when unknown."""

from __future__ import annotations

import os
import subprocess
import sys
import tempfile

_HERE = os.path.dirname(os.path.abspath(__file__))
_ROOT = os.environ.get("MIOS_DRIFT_ROOT") or os.environ.get("MIOS_ROOT") or os.path.normpath(os.path.join(_HERE, ".."))
_PROFILE_SCRIPT = os.path.join(_ROOT, "etc/profile.d/50-mios.sh")
if not os.path.isfile(_PROFILE_SCRIPT):
    _PROFILE_SCRIPT = "/etc/profile.d/50-mios.sh"


def run_profile_test(
    env_overrides: dict[str, str],
    probe_cmd: str,
    script_content: str | None = None,
) -> subprocess.CompletedProcess[str]:
    """Source 50-mios.sh inside an interactive bash subshell with isolated host env files."""
    if script_content is None:
        with open(_PROFILE_SCRIPT, "r", encoding="utf-8") as fh:
            script_content = fh.read()
    with tempfile.TemporaryDirectory(prefix="mios-profile-gw-") as tmpdir:
        isolated = (
            script_content.replace("/etc/mios", os.path.join(tmpdir, "etc-mios"))
            .replace("/usr/lib/mios/userenv.sh", os.path.join(tmpdir, "no-userenv.sh"))
            .replace("/usr/share/mios/tools/lib/userenv.sh", os.path.join(tmpdir, "no-userenv2.sh"))
        )
        script_path = os.path.join(tmpdir, "50-mios.sh")
        with open(script_path, "w", encoding="utf-8") as fh:
            fh.write(isolated)
        base_env = {
            "PATH": os.environ.get("PATH", "/usr/bin:/bin"),
            "HOME": tmpdir,
            "MIOS_SKIP_MOTD": "1",
            "MIOS_THEME_PROJECTED": "1",
        }
        base_env.update(env_overrides)
        full_cmd = f'. "{script_path}" >/dev/null 2>&1\n{probe_cmd}'
        return subprocess.run(
            ["bash", "--norc", "--noprofile", "-i", "-c", full_cmd],
            env=base_env,
            capture_output=True,
            text=True,
        )


def test_positive_control_model_fallback() -> None:
    assert os.path.isfile(_PROFILE_SCRIPT), f"Missing {_PROFILE_SCRIPT}"

    with open(_PROFILE_SCRIPT, "r", encoding="utf-8") as f:
        content = f.read()
    assert '_mios_gm="${MIOS_AI_GATEWAY_MODEL:-${MIOS_AI_AGENT_MODEL:-}}"' in content, (
        "Missing gateway model fallback assignment in 50-mios.sh"
    )
    assert 'if [ -n "$_mios_gm" ]; then export MIOS_AI_GATEWAY_MODEL="$_mios_gm"; else unset MIOS_AI_GATEWAY_MODEL; fi' in content, (
        "Missing unset branch for MIOS_AI_GATEWAY_MODEL in 50-mios.sh"
    )

    probe_fallback = (
        'if [ "${MIOS_AI_GATEWAY_MODEL:-}" = "agent-model-8b" ]; then '
        'echo "MATCH"; exit 0; else echo "MISMATCH: ${MIOS_AI_GATEWAY_MODEL:-}"; exit 1; fi'
    )
    res = run_profile_test({"MIOS_AI_AGENT_MODEL": "agent-model-8b"}, probe_fallback)
    assert res.returncode == 0, f"Fallback failed: {res.stdout} {res.stderr}"

    probe_override = (
        'if [ "${MIOS_AI_GATEWAY_MODEL:-}" = "override-gw" ]; then '
        'echo "MATCH"; exit 0; else exit 1; fi'
    )
    res_override = run_profile_test(
        {"MIOS_AI_GATEWAY_MODEL": "override-gw", "MIOS_AI_AGENT_MODEL": "agent-model-8b"},
        probe_override,
    )
    assert res_override.returncode == 0, "Explicit gateway model was clobbered by agent model"

    probe_unset = (
        'if [ -v MIOS_AI_GATEWAY_MODEL ]; then '
        'echo "FAILED: variable is set to $MIOS_AI_GATEWAY_MODEL"; exit 1; else echo "UNSET_OK"; exit 0; fi'
    )
    res_unset = run_profile_test({}, probe_unset)
    assert res_unset.returncode == 0, f"Unset assertion failed: {res_unset.stdout} {res_unset.stderr}"


def test_negative_control_empty_string_rejection() -> None:
    with open(_PROFILE_SCRIPT, "r", encoding="utf-8") as f:
        content = f.read()

    broken_empty = content.replace(
        'if [ -n "$_mios_gm" ]; then export MIOS_AI_GATEWAY_MODEL="$_mios_gm"; else unset MIOS_AI_GATEWAY_MODEL; fi',
        'export MIOS_AI_GATEWAY_MODEL="$_mios_gm"',
    )
    probe_unset = 'if [ -v MIOS_AI_GATEWAY_MODEL ]; then exit 1; else exit 0; fi'
    res = run_profile_test({}, probe_unset, script_content=broken_empty)
    assert res.returncode != 0, "Negative control failed: empty string export was not rejected"

    broken_fallback = content.replace(
        '_mios_gm="${MIOS_AI_GATEWAY_MODEL:-${MIOS_AI_AGENT_MODEL:-}}"',
        '_mios_gm="${MIOS_AI_GATEWAY_MODEL:-}"',
    )
    probe_fallback = 'if [ "${MIOS_AI_GATEWAY_MODEL:-}" = "agent-model-8b" ]; then exit 0; else exit 1; fi'
    res_broken = run_profile_test(
        {"MIOS_AI_AGENT_MODEL": "agent-model-8b"},
        probe_fallback,
        script_content=broken_fallback,
    )
    assert res_broken.returncode != 0, "Negative control failed: missing fallback was not detected"



def test_obsolete_recursive_exports_are_removed_without_changing_settings() -> None:
    with open(_PROFILE_SCRIPT, "r", encoding="utf-8") as f:
        content = f.read()
    # Exercise the early migration independently of installed helpers/profile files.
    preamble = content[:content.index("# ============================================================================")]
    exports = {
        "MIOS_IDENTITY_ROLE": "operator",
        "MIOS_ENV_CUSTOM": "explicit value",
        "MIOS_CUSTOM": "another explicit value",
        "MIOS_ENV_MIOS_IDENTITY_ROLE": "obsolete",
        "MIOS_ENV_MIOS_ENV_MIOS_IDENTITY_ROLE": "recursive obsolete",
    }
    probe = ('[[ "$MIOS_IDENTITY_ROLE" == operator && "$MIOS_ENV_CUSTOM" == "explicit value" '
             '&& "$MIOS_CUSTOM" == "another explicit value" '
             '&& -z "' + chr(36) + '{!MIOS_ENV_MIOS_@}" ]]')
    good = run_profile_test(exports, probe, script_content=preamble)
    assert good.returncode == 0, f"Export migration failed: {good.stderr}"
    bad = run_profile_test(exports, probe, script_content=":")
    assert bad.returncode != 0, "Negative control failed to detect inherited recursive aliases"


def test_minimal_rocky_host_missing_helpers_clean_exit() -> None:
    """Verify sourcing 50-mios.sh exits 0 with empty stderr when optional helpers/files are absent."""
    with open(_PROFILE_SCRIPT, "r", encoding="utf-8") as fh:
        content = fh.read()

    def run_isolated_missing(
        interactive: bool,
        env_extra: dict[str, str],
        script_text: str = content,
    ) -> subprocess.CompletedProcess[str]:
        with tempfile.TemporaryDirectory(prefix="mios-profile-min-") as tmpdir:
            isolated = script_text
            for real, repl in (
                ("/etc/mios", os.path.join(tmpdir, "no-etc-mios")),
                ("/usr/lib/mios", os.path.join(tmpdir, "no-lib-mios")),
                ("/usr/share/mios", os.path.join(tmpdir, "no-share-mios")),
                ("/usr/libexec/grepconf.sh", os.path.join(tmpdir, "no-grepconf.sh")),
                ("/etc/DIR_COLORS", os.path.join(tmpdir, "no-DIR_COLORS")),
                ("/etc/wslmotd", os.path.join(tmpdir, "no-wslmotd")),
                ("/usr/local/bin/enterns", os.path.join(tmpdir, "no-enterns")),
                ("/usr/bin/mios-toml-get", os.path.join(tmpdir, "no-mios-toml-get")),
                ("/usr/libexec/mios/mios-terminal", os.path.join(tmpdir, "no-mios-terminal")),
                ("/usr/libexec/mios/mios-unit-gen", os.path.join(tmpdir, "no-mios-unit-gen")),
                ("/usr/libexec/mios/mios-gen", os.path.join(tmpdir, "no-mios-gen")),
            ):
                isolated = isolated.replace(real, repl)
            script_path = os.path.join(tmpdir, "50-mios.sh")
            with open(script_path, "w", encoding="utf-8") as fh:
                fh.write(isolated)
            env = {
                "PATH": os.environ.get("PATH", "/usr/bin:/bin"),
                "HOME": tmpdir,
                "TERM": "xterm-256color",
            }
            env.update(env_extra)
            args = ["bash", "--norc", "--noprofile"]
            if interactive:
                args.append("-i")
            args.extend(["-c", f'. "{script_path}"'])
            return subprocess.run(args, env=env, capture_output=True, text=True)

    # Positive controls: interactive non-TMUX, interactive TMUX, and non-interactive shells
    for label, interactive, extra in (
        ("interactive non-TMUX", True, {}),
        ("interactive TMUX", True, {"TMUX": "/tmp/missing-tmux-sock,1,0"}),
        ("non-interactive", False, {}),
    ):
        res = run_isolated_missing(interactive, extra)
        assert res.returncode == 0, f"{label} returned {res.returncode}: stderr={res.stderr!r}"
        assert res.stderr.strip() == "", f"{label} emitted unexpected stderr: {res.stderr!r}"

    # Negative control: an unguarded helper call returns non-zero and/or emits stderr
    broken = content.replace(
        "[ -x /usr/libexec/grepconf.sh ] || return 0\n/usr/libexec/grepconf.sh -c || return 0",
        "/usr/libexec/grepconf.sh -c || return",
        1,
    )
    res_bad = run_isolated_missing(True, {}, script_text=broken)
    assert res_bad.returncode != 0 or res_bad.stderr.strip() != "", (
        "Negative control failed: unguarded grepconf.sh call succeeded silently"
    )


def test_nounset_and_empty_path_clean_exit() -> None:
    """Verify sourcing 50-mios.sh under set -u and PATH='' exits 0 with zero stderr."""
    with open(_PROFILE_SCRIPT, "r", encoding="utf-8") as fh:
        content = fh.read()

    def run_shell(
        shell_args: list[str],
        path_val: str,
        script_text: str = content,
    ) -> subprocess.CompletedProcess[str]:
        with tempfile.TemporaryDirectory(prefix="mios-profile-strict-") as tmpdir:
            isolated = script_text
            for real, repl in (
                ("/etc/mios", os.path.join(tmpdir, "no-etc-mios")),
                ("/usr/lib/mios", os.path.join(tmpdir, "no-lib-mios")),
                ("/usr/share/mios", os.path.join(tmpdir, "no-share-mios")),
                ("/usr/libexec/mios/mios-terminal", os.path.join(tmpdir, "no-mios-terminal")),
                ("/usr/libexec/mios/mios-unit-gen", os.path.join(tmpdir, "no-mios-unit-gen")),
                ("/usr/libexec/mios/mios-gen", os.path.join(tmpdir, "no-mios-gen")),
                ("/usr/bin/mios-toml-get", os.path.join(tmpdir, "no-mios-toml-get")),
            ):
                isolated = isolated.replace(real, repl)
            script_path = os.path.join(tmpdir, "50-mios.sh")
            with open(script_path, "w", encoding="utf-8") as fh:
                fh.write(isolated)
            env = {
                "PATH": path_val,
                "HOME": tmpdir,
                "TERM": "xterm-256color",
                "MIOS_SKIP_MOTD": "1",
                "MIOS_THEME_PROJECTED": "1",
            }
            return subprocess.run(
                shell_args + [f'. "{script_path}"'],
                env=env,
                stdin=subprocess.DEVNULL,
                capture_output=True,
                text=True,
            )

    shells: list[tuple[str, list[str]]] = [
        ("bash -uc", ["/usr/bin/bash", "--norc", "--noprofile", "-uc"]),
        ("bash -iuc", ["/usr/bin/bash", "--norc", "--noprofile", "-iuc"]),
        ("bash -c", ["/usr/bin/bash", "--norc", "--noprofile", "-c"]),
        ("bash -ic", ["/usr/bin/bash", "--norc", "--noprofile", "-ic"]),
        ("sh -uc", ["/usr/bin/sh", "-uc"]),
    ]
    if os.path.exists("/usr/bin/zsh"):
        shells.append(("zsh -uc", ["/usr/bin/zsh", "-uc"]))

    for label, args in shells:
        for path_label, path_val in (("normal PATH", "/usr/bin:/bin"), ("empty PATH", "")):
            res = run_shell(args, path_val)
            assert res.returncode == 0, f"{label} ({path_label}) returned {res.returncode}: stderr={res.stderr!r}"
            assert res.stderr.strip() == "", f"{label} ({path_label}) emitted stderr: {res.stderr!r}"

    # Negative controls: bare $DEBUGINFOD_URLS under set -u and bare tr under PATH=""
    broken_nounset = content.replace('if [ -z "${DEBUGINFOD_URLS:-}" ]', 'if [ -z "$DEBUGINFOD_URLS" ]', 1)
    res_bad_u = run_shell(["/usr/bin/bash", "--norc", "--noprofile", "-uc"], "/usr/bin:/bin", script_text=broken_nounset)
    assert res_bad_u.returncode != 0 or "unbound variable" in res_bad_u.stderr, (
        "Negative control failed: unguarded DEBUGINFOD_URLS under set -u did not fail"
    )

    old_tr = (
        '    if command -v tr >/dev/null 2>&1; then\n'
        '        _val="$(eval echo "\\"\\${${_var}:-}\\"" 2>/dev/null | tr -d \'"\\\\\')"\n'
        '    elif [ -x /usr/bin/tr ]; then\n'
        '        _val="$(eval echo "\\"\\${${_var}:-}\\"" 2>/dev/null | /usr/bin/tr -d \'"\\\\\')"\n'
        '    else\n'
        '        _val="$(eval echo "\\"\\${${_var}:-}\\"" 2>/dev/null)"\n'
        '    fi'
    )
    new_tr = '    _val="$(eval echo "\\"\\${${_var}:-}\\"" 2>/dev/null | tr -d \'"\\\\\')"'
    assert old_tr in content, "Expected guarded tr block in 50-mios.sh"
    broken_tr = content.replace(old_tr, new_tr, 1)
    res_bad_path = run_shell(["/usr/bin/bash", "--norc", "--noprofile", "-c"], "", script_text=broken_tr)
    assert "tr: command not found" in res_bad_path.stderr, (
        f"Negative control failed: unguarded tr with PATH='' did not emit stderr: {res_bad_path.stderr!r}"
    )


def main() -> int:
    print("[test-profile-gateway-model] Running positive controls (model fallback and unset check)...")
    test_positive_control_model_fallback()
    test_obsolete_recursive_exports_are_removed_without_changing_settings()
    test_minimal_rocky_host_missing_helpers_clean_exit()
    test_nounset_and_empty_path_clean_exit()
    print("[test-profile-gateway-model] Running negative controls...")
    test_negative_control_empty_string_rejection()
    print("[test-profile-gateway-model] PASS: Gateway model profile rules verified.")
    return 0


if __name__ == "__main__":
    sys.exit(main())

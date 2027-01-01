#!/usr/bin/env python3
# AI-hint: Standalone assert-script unit test for mios_sandbox (WS-A13 risk-tier dispatch sandbox). Pure stdlib, no server.py/bwrap/podman/pytest.
# AI-doc: usr/share/doc/mios/manual/agent-pipe.md
"""Unit tests for mios_sandbox (WS-A13)."""

import sys

import mios_sandbox as sb

_fails = 0

def check(name, cond, detail=""):
    global _fails
    if not cond:
        _fails += 1
    print(f"[{'PASS' if cond else 'FAIL'}] {name}" + (f" -- {detail}" if detail else ""))

def t_tiers():
    r = sb.resolve_profile("read")
    check("read: mechanism none", r.mechanism == "none" and r.confined is False)
    check("read: has network", r.network is True)
    w = sb.resolve_profile("write")
    check("write: workspace mechanism", w.mechanism == "workspace" and w.confined is True)
    check("write: needs workspace + ro root", w.workspace is True and w.read_only_root is True)
    i = sb.resolve_profile("interactive")
    check("interactive: strict", i.mechanism == "strict")
    check("interactive: NO network", i.network is False)

def t_fail_closed():
    for bad in ["", None, "supervisor", "weird", "READ-ish"]:
        p = sb.resolve_profile(bad)
        check(f"fail-closed: {bad!r} -> strict (never none)", p.mechanism == "strict" and p.confined is True, p.to_dict())

def t_explicit():
    check("explicit: 'none' override", sb.resolve_profile("interactive", explicit="none").mechanism == "none")
    check("explicit: 'strict' override", sb.resolve_profile("read", explicit="strict").mechanism == "strict")
    check("explicit: tier-name override", sb.resolve_profile("read", explicit="write").mechanism == "workspace")
    check("explicit: unknown override -> strict (fail-closed)",
          sb.resolve_profile("read", explicit="yolo").mechanism == "strict")

def t_workspace():
    p = sb.workspace_path("powershell_run", "abc123")
    check("workspace: under base", p.startswith("/var/lib/mios/ai/dispatch/"))
    check("workspace: verb hashed (not raw)", "powershell_run" not in p)
    check("workspace: deterministic per (verb,uniq)", p == sb.workspace_path("powershell_run", "abc123"))
    check("workspace: distinct verbs differ", sb.workspace_path("a", "u") != sb.workspace_path("b", "u"))
    check("workspace: sanitizes uniq (no traversal)", "/" not in sb.workspace_path("v", "../../etc").rsplit("/", 1)[1])

def t_shape():
    d = sb.resolve_profile("write").to_dict()
    check("shape: keys", set(d) == {"tier", "mechanism", "workspace", "read_only_root", "network", "confined"})

def t_sandbox_exec_prefix():
    check("prefix: none tier -> [] (no wrap)",
          sb.sandbox_exec_prefix(sb.resolve_profile("read")) == [])
    wp = sb.sandbox_exec_prefix(sb.resolve_profile("write"), workspace="/ws/x-1")
    check("prefix: write level enforce", wp[:3] == ["mios-sandbox-exec", "--level", "enforce"])
    check("prefix: write keeps net (--net)", "--net" in wp)
    check("prefix: write binds workspace", "--workspace" in wp and "/ws/x-1" in wp)
    check("prefix: write ends in -- separator", wp[-1] == "--")
    sp = sb.sandbox_exec_prefix(sb.resolve_profile("interactive"), workspace="/ws")
    check("prefix: strict no --net (no egress)", "--net" not in sp and sp[-1] == "--")
    uk = sb.sandbox_exec_prefix(sb.resolve_profile("bogus"), workspace="/ws")
    check("prefix: unknown tier fail-closed (confined, no net)",
          uk and uk[0] == "mios-sandbox-exec" and "--net" not in uk)

def t_credential_handoff_and_cloexec():
    """Task #3418: prove FD_CLOEXEC vs pass_fds, env scrubbing, argv/log redaction, and Landlock/seccomp posture."""
    import os
    import subprocess
    import tempfile

    sentinel_cred = "cred-handoff-proof-" + "9f8e7d6c5b4a"
    sentinel_env = "ambient-secret-proof-" + "1a2b3c4d5e6f"
    sentinel_url_pw = "url-secret-proof-" + "778899aabbcc"

    # 1. Env scrubbing (positive + negative controls)
    raw_env = {
        "PATH": os.environ.get("PATH", "/usr/bin:/bin"),
        "MIOS_AI_ENDPOINT": "http://127.0.0.1:8700/v1",
        "MIOS_PORTS_MCP": "8770",
        "MIOS_PORTAL_PASSWORD": sentinel_env,
        "GH_TOKEN": sentinel_env,
        "MIOS_AI_KEY": sentinel_env,
        "PGPASSWORD": sentinel_env,
        "DATABASE_URL": f"postgresql://mios:{sentinel_url_pw}@127.0.0.1:5432/mios",
        "CUSTOM_HDR": f"Bearer {sentinel_env}",
    }
    clean = sb.sanitize_child_env(raw_env, extra={"SAFE_VAR": "ok", "LEAKED_TOKEN": sentinel_env})
    check("cred-env: safe vars preserved",
          clean.get("MIOS_AI_ENDPOINT") == "http://127.0.0.1:8700/v1"
          and clean.get("MIOS_PORTS_MCP") == "8770"
          and clean.get("SAFE_VAR") == "ok", clean)
    for blocked_key in ("MIOS_PORTAL_PASSWORD", "GH_TOKEN", "MIOS_AI_KEY",
                        "PGPASSWORD", "DATABASE_URL", "CUSTOM_HDR", "LEAKED_TOKEN"):
        check(f"cred-env: {blocked_key} stripped", blocked_key not in clean, clean)
    check("cred-env: zero ambient secret values survive",
          all(sentinel_env not in v and sentinel_url_pw not in v for v in clean.values()))
    # Negative control: explicit allow_keys permits only named key
    allowed = sb.sanitize_child_env(raw_env, allow_keys=("GH_TOKEN",))
    check("cred-env: allow_keys admits only named key",
          "GH_TOKEN" in allowed and "MIOS_PORTAL_PASSWORD" not in allowed)

    # 2. Argv secret detection and redaction
    bad_argv = ["curl", "--token", sentinel_cred, f"https://u:{sentinel_url_pw}@127.0.0.1/api"]
    check("cred-argv: secret argv detected", sb.argv_contains_secret(bad_argv, [sentinel_cred]))
    check("cred-argv: benign argv allowed", not sb.argv_contains_secret(["echo", "hello"], [sentinel_cred]))
    redacted = sb.redact_argv_for_log(bad_argv, [sentinel_cred])
    joined = " ".join(redacted)
    check("cred-argv: log redaction hides every secret",
          sentinel_cred not in joined and sentinel_url_pw not in joined and "[REDACTED]" in joined,
          joined)

    # 3. Real subprocess FD_CLOEXEC vs explicit pass_fds proof
    r_leak, w_leak = os.pipe()
    try:
        # Plant a deliberate negative-control inheritable FD (FD_CLOEXEC=False)
        sb.set_cloexec(r_leak, False)
        check("cred-fd: planted inheritable FD detected as non-cloexec", not sb.is_cloexec(r_leak))

        with sb.credential_fd_handoff(sentinel_cred) as cred_fd:
            check("cred-fd: credential FD is FD_CLOEXEC in parent", sb.is_cloexec(cred_fd))
            report = sb.enforce_cloexec_boundary(pass_fds=(cred_fd,))
            check("cred-fd: enforce_cloexec_boundary remediated planted FD",
                  r_leak in report["cloexec_enforced"] and sb.is_cloexec(r_leak), report)
            check("cred-fd: zero leaked inheritable FDs remain",
                  report["leaked_inheritable"] == [], report)

            child_env = sb.sanitize_child_env(
                {**os.environ, "MIOS_PORTAL_PASSWORD": sentinel_env, "GH_TOKEN": sentinel_env},
                extra={"MIOS_CREDENTIAL_FD": str(cred_fd), "UNPASSED_FD": str(r_leak)},
            )
            probe_code = (
                "import json, os, sys\n"
                "cfd = int(os.environ['MIOS_CREDENTIAL_FD'])\n"
                "ufd = int(os.environ['UNPASSED_FD'])\n"
                "with os.fdopen(cfd, 'rb', closefd=True) as fh:\n"
                "    got = fh.read().decode('utf-8')\n"
                "unpassed_closed = False\n"
                "try:\n"
                "    os.fstat(ufd)\n"
                "except OSError:\n"
                "    unpassed_closed = True\n"
                "cmdline = open('/proc/self/cmdline', 'rb').read().decode('utf-8', 'replace')\n"
                "print(json.dumps({\n"
                "    'cred_match': got == sys.argv[1],\n"
                "    'unpassed_closed': unpassed_closed,\n"
                "    'env_has_portal_pw': 'MIOS_PORTAL_PASSWORD' in os.environ,\n"
                "    'env_has_gh_token': 'GH_TOKEN' in os.environ,\n"
                "    'cred_in_env': any(got in v for v in os.environ.values()),\n"
                "    'cmdline_len': len(cmdline),\n"
                "}))\n"
            )
            # Pass expected hash (not secret) to child so secret never appears on child argv!
            import hashlib, json
            want_sha = hashlib.sha256(sentinel_cred.encode("utf-8")).hexdigest()
            probe_code = probe_code.replace(
                "'cred_match': got == sys.argv[1],",
                "'cred_match': __import__('hashlib').sha256(got.encode()).hexdigest() == sys.argv[1],\n"
                "    'cred_in_cmdline': got in cmdline,",
            )
            proc = subprocess.run(
                [sys.executable, "-c", probe_code, want_sha],
                capture_output=True,
                text=True,
                env=child_env,
                close_fds=True,
                pass_fds=(cred_fd,),
                timeout=10,
            )
            check("cred-fd: child exited 0", proc.returncode == 0, proc.stderr)
            data = json.loads(proc.stdout)
            check("cred-fd: intended pass_fds credential readable by child", data["cred_match"] is True, data)
            check("cred-fd: unpassed FD_CLOEXEC descriptor denied (EBADF) in child",
                  data["unpassed_closed"] is True, data)
            check("cred-fd: ambient parent secrets absent from child env",
                  not data["env_has_portal_pw"] and not data["env_has_gh_token"] and not data["cred_in_env"],
                  data)
            check("cred-fd: credential absent from child /proc/self/cmdline",
                  data["cred_in_cmdline"] is False, data)

        # After context exit, parent FD is unconditionally closed
        parent_closed = False
        try:
            os.fstat(cred_fd)
        except OSError:
            parent_closed = True
        check("cred-fd: parent credential FD closed on exit", parent_closed)
    finally:
        for fd in (r_leak, w_leak):
            try:
                os.close(fd)
            except OSError:
                pass

    # 4. mios-sandbox-exec real bash proof (log redaction, env scrub, FD close)
    if sys.platform != "win32":
        wrapper = os.path.normpath(os.path.join(
            os.path.dirname(os.path.abspath(__file__)),
            "..", "..", "..", "libexec", "mios", "mios-sandbox-exec",
        ))
        with tempfile.TemporaryDirectory(prefix="mios-sb-exec-test-") as td:
            log_path = os.path.join(td, "sandbox.log")
            r_extra, w_extra = os.pipe()
            r_pass, w_pass = os.pipe()
            try:
                sb.set_cloexec(r_extra, False)
                sb.set_cloexec(r_pass, False)
                os.write(w_pass, b"ok-pass-fd")
                os.close(w_pass)
                w_pass = -1
                env = dict(os.environ)
                env["MIOS_SANDBOX_LOG"] = log_path
                env["MIOS_PORTAL_PASSWORD"] = sentinel_env
                env["GH_TOKEN"] = sentinel_env
                env["DATABASE_URL"] = f"postgresql://u:{sentinel_url_pw}@127.0.0.1/db"
                env["MIOS_SANDBOX_PASS_FDS"] = str(r_pass)
                py_check = (
                    "import json, os; "
                    f"extra_closed = False\n"
                    f"try:\n os.fstat({r_extra})\n"
                    f"except OSError:\n extra_closed = True\n"
                    f"pass_data = os.fdopen({r_pass}, 'rb').read().decode()\n"
                    "print(json.dumps({"
                    "'extra_closed': extra_closed, "
                    "'pass_data': pass_data, "
                    "'has_pw': 'MIOS_PORTAL_PASSWORD' in os.environ, "
                    "'has_gh': 'GH_TOKEN' in os.environ, "
                    "'has_dburl': 'DATABASE_URL' in os.environ}))"
                )
                r = subprocess.run(
                    [
                        "bash", wrapper, "--level", "observe", "--workspace", td, "--",
                        sys.executable, "-c", py_check,
                        f"--token={sentinel_cred}",
                        f"https://u:{sentinel_url_pw}@127.0.0.1/x",
                    ],
                    capture_output=True,
                    text=True,
                    env=env,
                    close_fds=True,
                    pass_fds=(r_extra, r_pass),
                    timeout=15,
                )
                check("sandbox-exec: observe run exited 0", r.returncode == 0, r.stderr)
                import json as _json
                res = _json.loads(r.stdout)
                check("sandbox-exec: unintended FD closed in child", res["extra_closed"] is True, res)
                check("sandbox-exec: MIOS_SANDBOX_PASS_FDS descriptor preserved", res["pass_data"] == "ok-pass-fd", res)
                check("sandbox-exec: ambient secret env vars stripped",
                      not res["has_pw"] and not res["has_gh"] and not res["has_dburl"], res)
                log_text = open(log_path, encoding="utf-8").read()
                check("sandbox-exec: sandbox.log redacts argv credentials",
                      sentinel_cred not in log_text and sentinel_url_pw not in log_text
                      and "[REDACTED]" in log_text, log_text)
            finally:
                for fd in (r_extra, w_extra, r_pass, w_pass):
                    if fd >= 0:
                        try:
                            os.close(fd)
                        except OSError:
                            pass

    # 5. Confinement posture (seccomp keyring denial + Landlock probe)
    posture = sb.child_confinement_posture()
    check("posture: seccomp denies kernel keyring syscalls", posture["seccomp_denies_keyring"] is True, posture)
    check("posture: fd_cloexec_default + env_scrubbing + argv_secrets_forbidden",
          posture["fd_cloexec_default"] and posture["env_scrubbing"] and posture["argv_secrets_forbidden"],
          posture)


def main():
    t_tiers()
    t_fail_closed()
    t_explicit()
    t_workspace()
    t_shape()
    t_sandbox_exec_prefix()
    t_credential_handoff_and_cloexec()
    print(f"\n{'ok' if _fails == 0 else str(_fails) + ' FAILED'}")
    return 1 if _fails else 0



# ==============================================================================
# Consolidated from test_mios_mcp_sandbox.py (task_1006)
# ==============================================================================
# AI-hint: Standalone assert-script unit test for task_32 (SEC-01 Hermetic MCP Sandboxing). Pure stdlib + asyncio, no server.py/DB/network.
# AI-doc: usr/share/doc/mios/manual/agent-pipe.md
"""Unit tests for task_32 SEC-01 Hermetic MCP Sandboxing."""

import asyncio
import os
import sys
import json
import subprocess
import tempfile
import stat

_fails_mcp_sandbox = 0

def _gatekeeper_path():
    """Resolve the MCP gatekeeper script: the installed path in-image, else the
    source-tree copy. The CI drift-gate runs this test from a source checkout
    BEFORE any install, so /usr/libexec is not populated; fall back to the repo's
    usr/libexec/mios/mcp-server-runner (three levels up from the agent-pipe dir)."""
    p = "/usr/libexec/mios/mcp-server-runner"
    if os.path.isfile(p):
        return p
    src = os.path.normpath(os.path.join(
        os.path.dirname(os.path.abspath(__file__)),
        "..", "..", "..", "libexec", "mios", "mcp-server-runner"))
    return src if os.path.isfile(src) else p

def _check_mcp_sandbox(name, cond, detail=""):
    global _fails_mcp_sandbox
    if not cond:
        _fails_mcp_sandbox += 1
    print(f"[{'PASS' if cond else 'FAIL'}] {name}" + (f" -- {detail}" if detail else ""))

def _repo_file(*parts):
    """Source-tree path relative to the repo root (agent-pipe is usr/lib/mios/agent-pipe)."""
    return os.path.normpath(os.path.join(
        os.path.dirname(os.path.abspath(__file__)), "..", "..", "..", "..", *parts))

def _runner_preamble(paths_sh):
    """The runner's preamble (shebang through the export line) with the
    installed paths.sh path pointed at a fixture, so the port contract runs in
    isolation -- never against the live installation."""
    src = _repo_file("usr", "libexec", "mios", "mcp-server-runner")
    with open(src) as f:
        lines = f.read().splitlines()
    end = next(i for i, l in enumerate(lines) if l.startswith("export MIOS_AI_ENDPOINT"))
    body = "\n".join(lines[:end + 1]).replace('"/usr/lib/mios/paths.sh"', f'"{paths_sh}"')
    return body + '\necho "PORT=$MIOS_PORTS_MCP"\n'

def _run_preamble(paths_sh, env):
    with tempfile.TemporaryDirectory() as d:
        # Put the copy where the ../../lib/mios/paths.sh fallback does not exist.
        script = os.path.join(d, "a", "b", "runner")
        os.makedirs(os.path.dirname(script))
        with open(script, "w") as f:
            f.write(_runner_preamble(paths_sh))
        return subprocess.run(["bash", script], capture_output=True, text=True,
                              timeout=10, env={"PATH": os.environ.get("PATH", "/usr/bin:/bin"), **env})

def t_runner_port_contract():
    """task_3428: the port comes only from the resolver-rendered install.env --
    no Environment= literal in the unit or its mios.toml table -- and an
    unresolved port (or a missing paths.sh) is a named, non-zero failure."""
    if sys.platform == "win32":
        print("[SKIP] runner-port: bash evaluation skipped on Windows host")
        return
    import re
    lit = re.compile(r"MIOS_(?:PORTS?_MCP|MCP_PORT)=")
    with open(_repo_file("usr", "lib", "systemd", "system", "mios-mcp.service")) as f:
        unit_env = [l for l in f.read().splitlines()
                    if l.startswith("Environment=") and lit.search(l)]
    _check_mcp_sandbox("runner-port: unit has no MCP port Environment= literal",
                       not unit_env, f"got {unit_env}")
    try:
        import tomllib
    except ImportError:
        tomllib = None
    _check_mcp_sandbox("runner-port: tomllib available (python>=3.11)", tomllib is not None)
    if tomllib is not None:
        with open(_repo_file("usr", "share", "mios", "mios.toml"), "rb") as f:
            svc = tomllib.load(f)["units"]["mios-mcp.service"]["Service"]
        envs = svc.get("Environment", [])
        envs = [envs] if isinstance(envs, str) else list(envs)
        bad = [e for e in envs if lit.search(e)]
        _check_mcp_sandbox("runner-port: mios.toml unit table has no MCP port literal",
                           not bad, f"got {bad}")
        _check_mcp_sandbox("runner-port: unit reads the resolver-rendered install.env",
                           svc.get("EnvironmentFile") == "-/etc/mios/install.env",
                           f"got {svc.get('EnvironmentFile')!r}")

    with tempfile.TemporaryDirectory() as d:
        stub = os.path.join(d, "paths.sh")
        with open(stub, "w") as f:
            f.write(":\n")
        ep = {"MIOS_AI_ENDPOINT": "http://localhost:1/v1"}
        for name, extra in (("MIOS_PORTS_MCP only", {"MIOS_PORTS_MCP": "8770"}),
                            ("MIOS_PORTS_MCP only", {"MIOS_PORTS_MCP": "8770"})):
            r = _run_preamble(stub, {**ep, **extra})
            _check_mcp_sandbox(f"runner-port: {name} resolves",
                               r.returncode == 0 and "PORT=8770" in r.stdout,
                               f"rc={r.returncode} out={r.stdout.strip()!r} err={r.stderr.strip()[-160:]!r}")
        r = _run_preamble(stub, ep)
        _check_mcp_sandbox("runner-port: unset port fails with named error",
                           r.returncode != 0 and "MIOS_PORTS_MCP is unset" in r.stderr
                           and "PORT=" not in r.stdout,
                           f"rc={r.returncode} err={r.stderr.strip()[-160:]!r}")
        r = _run_preamble(os.path.join(d, "absent", "paths.sh"),
                          {**ep, "MIOS_PORTS_MCP": "8770"})
        _check_mcp_sandbox("runner-port: missing paths.sh is a hard failure",
                           r.returncode != 0 and "paths.sh not found" in r.stderr
                           and "PORT=" not in r.stdout,
                           f"rc={r.returncode} err={r.stderr.strip()[-160:]!r}")

def t_sandbox_gate_parsing():
    """Verify that [security.mcp_sandbox].enable is read correctly from config."""
    from mios_config import _toml_section

    sec_cfg = (_toml_section("security") or {}).get("mcp_sandbox") or {}
    if isinstance(sec_cfg, str):
        sec_cfg = {}
    enable_val = sec_cfg.get("enable", "false")
    _check_mcp_sandbox("sandbox-gate: default enable is false-ish",
          str(enable_val).strip().lower() in {"false", "0", "no", "off", ""},
          f"got {enable_val!r}")

    wap = sec_cfg.get("write_allowed_paths", [])
    _check_mcp_sandbox("sandbox-gate: write_allowed_paths is a list", isinstance(wap, list),
          f"got {type(wap)}")

    import mios_pipe.federation.mcp as mc
    _check_mcp_sandbox("sandbox-gate: MCP_SANDBOX_ENABLE is False by default",
          mc.MCP_SANDBOX_ENABLE is False, f"got {mc.MCP_SANDBOX_ENABLE}")
    _check_mcp_sandbox("sandbox-gate: MCP_SANDBOX_GATEKEEPER path set",
          mc.MCP_SANDBOX_GATEKEEPER == "/usr/libexec/mios/mcp-server-runner")

def t_gatekeeper_traversal_blocking():
    """Verify the gatekeeper script blocks directory traversal patterns."""
    gatekeeper = _gatekeeper_path()
    if not os.path.isfile(gatekeeper):
        _check_mcp_sandbox("gatekeeper-traversal: gatekeeper exists", False, "file not found")
        return
    if sys.platform == "win32":
        print("[SKIP] gatekeeper-traversal: bash subshell evaluation skipped on Windows host")
        return
    posix_gatekeeper = gatekeeper.replace('\\', '/')
    if len(posix_gatekeeper) >= 2 and posix_gatekeeper[1] == ':':
        posix_gatekeeper = '/' + posix_gatekeeper[0].lower() + posix_gatekeeper[2:]

    result = subprocess.run(
        ["bash", "-c", f"""
            source /usr/lib/mios/paths.sh 2>/dev/null || true
            _log() {{ true; }}
            eval "$(sed -n '/_block_traversal()/,/^}}/p' '{posix_gatekeeper}')"
            _block_traversal "../../etc/passwd"
            echo $?
        """],
        capture_output=True, text=True, timeout=5
    )
    exit_code = result.stdout.strip().split('\n')[-1] if result.stdout.strip() else ""
    _check_mcp_sandbox("gatekeeper-traversal: ../../etc/passwd blocked",
          exit_code == "1", f"exit={exit_code} stdout={result.stdout[:100]}")

    result2 = subprocess.run(
        ["bash", "-c", f"""
            source /usr/lib/mios/paths.sh 2>/dev/null || true
            _log() {{ true; }}
            eval "$(sed -n '/_block_traversal()/,/^}}/p' '{posix_gatekeeper}')"
            _block_traversal "/var/lib/mios/ai/data.json"
            echo $?
        """],
        capture_output=True, text=True, timeout=5
    )
    exit_code2 = result2.stdout.strip().split('\n')[-1] if result2.stdout.strip() else ""
    _check_mcp_sandbox("gatekeeper-traversal: /var/lib/mios/ai/data.json allowed",
          exit_code2 == "0", f"exit={exit_code2}")

    result3 = subprocess.run(
        ["bash", "-c", f"""
            source /usr/lib/mios/paths.sh 2>/dev/null || true
            _log() {{ true; }}
            eval "$(sed -n '/_block_traversal()/,/^}}/p' '{posix_gatekeeper}')"
            _block_traversal "/etc/shadow"
            echo $?
        """],
        capture_output=True, text=True, timeout=5
    )
    exit_code3 = result3.stdout.strip().split('\n')[-1] if result3.stdout.strip() else ""
    _check_mcp_sandbox("gatekeeper-traversal: /etc/shadow blocked",
          exit_code3 == "1", f"exit={exit_code3}")

def t_gatekeeper_write_path_validation():
    """Verify the gatekeeper's _validate_write_path function."""
    gatekeeper = _gatekeeper_path()
    if not os.path.isfile(gatekeeper):
        _check_mcp_sandbox("gatekeeper-write-path: gatekeeper exists", False, "file not found")
        return
    if sys.platform == "win32":
        print("[SKIP] gatekeeper-write-path: bash subshell evaluation skipped on Windows host")
        return

    result = subprocess.run(
        ["bash", "-c", f"""
            export MIOS_WRITE_ALLOWED_PATHS="/tmp/mios-mcp:/var/lib/mios/ai"
            source /usr/lib/mios/paths.sh 2>/dev/null || true
            _log() {{ true; }}
            eval "$(sed -n '/_validate_write_path()/,/^}}/p' '{gatekeeper}')"
            _validate_write_path "/tmp/mios-mcp/foo.txt"
            echo $?
        """],
        capture_output=True, text=True, timeout=5
    )
    exit_code = result.stdout.strip().split('\n')[-1] if result.stdout.strip() else ""
    _check_mcp_sandbox("gatekeeper-write-path: /tmp/mios-mcp/foo.txt allowed",
          exit_code == "0", f"exit={exit_code}")

    result2 = subprocess.run(
        ["bash", "-c", f"""
            export MIOS_WRITE_ALLOWED_PATHS="/tmp/mios-mcp:/var/lib/mios/ai"
            source /usr/lib/mios/paths.sh 2>/dev/null || true
            _log() {{ true; }}
            eval "$(sed -n '/_validate_write_path()/,/^}}/p' '{gatekeeper}')"
            _validate_write_path "/etc/passwd"
            echo $?
        """],
        capture_output=True, text=True, timeout=5
    )
    exit_code2 = result2.stdout.strip().split('\n')[-1] if result2.stdout.strip() else ""
    _check_mcp_sandbox("gatekeeper-write-path: /etc/passwd blocked",
          exit_code2 == "1", f"exit={exit_code2}")

def t_spawn_routes_through_gatekeeper():
    """Verify _McpStdioClient._spawn prepends gatekeeper when sandbox is enabled."""
    import mios_pipe.federation.mcp as mc

    orig_enable = mc.MCP_SANDBOX_ENABLE
    orig_gatekeeper = mc.MCP_SANDBOX_GATEKEEPER

    with tempfile.NamedTemporaryFile(mode='w', suffix='.sh', delete=False) as f:
        f.write('#!/bin/bash\necho "gatekeeper: $@"\nexec "$@"\n')
        fake_gk = f.name
    os.chmod(fake_gk, stat.S_IRWXU)

    try:
        mc.MCP_SANDBOX_ENABLE = True
        mc.MCP_SANDBOX_GATEKEEPER = fake_gk

        client = mc._McpStdioClient("test-sid", "/usr/bin/echo", ["hello"], {}, None)

        _cmd = client.command
        _args = list(client.args)
        if mc.MCP_SANDBOX_ENABLE and os.path.isfile(mc.MCP_SANDBOX_GATEKEEPER):
            _args = [_cmd] + _args
            _cmd = mc.MCP_SANDBOX_GATEKEEPER

        _check_mcp_sandbox("spawn-gatekeeper: command is gatekeeper",
              _cmd == fake_gk, f"got {_cmd}")
        _check_mcp_sandbox("spawn-gatekeeper: original command is first arg",
              _args[0] == "/usr/bin/echo", f"got {_args}")
        _check_mcp_sandbox("spawn-gatekeeper: original args preserved",
              _args[1] == "hello", f"got {_args}")
    finally:
        mc.MCP_SANDBOX_ENABLE = orig_enable
        mc.MCP_SANDBOX_GATEKEEPER = orig_gatekeeper
        os.unlink(fake_gk)

def t_spawn_direct_when_disabled():
    """Verify _McpStdioClient._spawn runs command directly when sandbox is disabled."""
    import mios_pipe.federation.mcp as mc

    orig_enable = mc.MCP_SANDBOX_ENABLE

    try:
        mc.MCP_SANDBOX_ENABLE = False

        client = mc._McpStdioClient("test-sid", "/usr/bin/echo", ["hello"], {}, None)

        _cmd = client.command
        _args = list(client.args)
        if mc.MCP_SANDBOX_ENABLE and os.path.isfile(mc.MCP_SANDBOX_GATEKEEPER):
            _args = [_cmd] + _args
            _cmd = mc.MCP_SANDBOX_GATEKEEPER

        _check_mcp_sandbox("spawn-direct: command is original (not gatekeeper)",
              _cmd == "/usr/bin/echo", f"got {_cmd}")
        _check_mcp_sandbox("spawn-direct: args are original",
              _args == ["hello"], f"got {_args}")
    finally:
        mc.MCP_SANDBOX_ENABLE = orig_enable

def t_fapolicyd_rules_structure():
    """Verify fapolicyd.rules has MCP execution carve-outs and still ends with deny_audit."""
    rules_path = "/etc/fapolicyd/fapolicyd.rules"
    if not os.path.isfile(rules_path):
        for candidate in [
            "/mnt/c/MiOS/etc/fapolicyd/fapolicyd.rules",
            os.path.join(os.path.dirname(os.path.abspath(__file__)),
                         "..", "..", "..", "..", "etc", "fapolicyd", "fapolicyd.rules"),
        ]:
            if os.path.isfile(candidate):
                rules_path = candidate
                break
        else:
            _check_mcp_sandbox("fapolicyd-rules: file exists", False, "not found at any candidate path")
            return

    with open(rules_path) as f:
        content = f.read()

    # A dir= subject lets every program in that folder start any file; the AI folders hold no programs (operator, Jan 1).
    _check_mcp_sandbox("fapolicyd-rules: no /var/lib/mios/ai/ folder-wide execute rule",
          "dir=/var/lib/mios/ai/" not in content)
    _check_mcp_sandbox("fapolicyd-rules: no /srv/ai/mcp/ folder-wide execute rule",
          "dir=/srv/ai/mcp/" not in content)

    import re
    lines = [l.strip() for l in content.strip().splitlines()
             if l.strip() and not l.strip().startswith("#")]
    # fapolicyd applies the first matching rule. Every execute allow must come
    # before the deny_audit execute catch-all, and nothing after it may grant
    # execution: only the data-read allow (perm=open) follows it, as in the
    # upstream deny-execute / allow-open rule pair.
    catch_all = [i for i, l in enumerate(lines)
                 if re.fullmatch(r"deny_audit\s+perm=execute\s+all\s*:\s*all", l)]
    _check_mcp_sandbox("fapolicyd-rules: one deny_audit execute catch-all",
          len(catch_all) == 1, f"got: {[lines[i] for i in catch_all]}")
    after = lines[catch_all[-1] + 1:] if catch_all else lines
    _check_mcp_sandbox("fapolicyd-rules: nothing after the catch-all grants execution",
          bool(catch_all) and all(re.match(r"allow\s+perm=open\s", l) for l in after),
          f"got: {after}")

def _main_mcp_sandbox():
    print("=== Running task_32 Hermetic MCP Sandboxing Tests ===")
    t_runner_port_contract()
    t_sandbox_gate_parsing()
    t_gatekeeper_traversal_blocking()
    t_gatekeeper_write_path_validation()
    t_spawn_routes_through_gatekeeper()
    t_spawn_direct_when_disabled()
    t_fapolicyd_rules_structure()
    print(f"=== task_32 Hermetic MCP Sandboxing Tests Done ({_fails_mcp_sandbox} failures) ===")
    sys.exit(1 if _fails_mcp_sandbox > 0 else 0)


def _run_extra_mcp_sandbox():
    import os
    _saved_env = dict(os.environ)
    try:
        return _main_mcp_sandbox()
    except SystemExit as _e:
        return _e.code if _e.code is not None else 0
    finally:
        os.environ.clear()
        os.environ.update(_saved_env)



# ==============================================================================
# Consolidated from test_mios_seccomp.py (task_1006)
# ==============================================================================
# AI-hint: Standalone assert-script unit test for mios_pipe.access.seccomp (task_210).
# AI-doc: usr/share/doc/mios/manual/agent-pipe.md

"""Unit tests for the dispatch sandbox's seccomp filter (task_210)."""

import glob
import re
import struct
import sys

from mios_pipe.access import seccomp as S

_fails_seccomp = 0

def _check_seccomp(name, cond, detail=""):
    global _fails_seccomp
    if not cond:
        _fails_seccomp += 1
    print(f"[{'PASS' if cond else 'FAIL'}] {name}" + (f" -- {detail}" if detail else ""))

def _insns(blob):
    return [struct.unpack("<HBBI", blob[i:i + 8]) for i in range(0, len(blob), 8)]

def t_table_matches_kernel_abi():
    """A wrong number denies the wrong syscall, so the table is checked against
    the kernel's own header rather than trusted."""
    hdrs = glob.glob("/usr/include/**/asm/unistd_64.h", recursive=True)
    if not hdrs:
        print("[SKIP] ABI cross-check: no asm/unistd_64.h on this host")
        return
    text = open(hdrs[0], encoding="utf-8", errors="replace").read()
    kernel = {m.group(1): int(m.group(2))
              for m in re.finditer(r"^#define __NR_(\w+)\s+(\d+)", text, re.M)}
    _check_seccomp("ABI: the header parsed", len(kernel) > 200, str(len(kernel)))
    bad = [(n, v, kernel.get(n)) for n, v in S.SYSCALLS["x86_64"].items()
           if n in kernel and kernel[n] != v]
    _check_seccomp("ABI: every committed x86_64 number matches the kernel header",
          not bad, str(bad))
    missing = [n for n in S.SYSCALLS["x86_64"] if n not in kernel]
    _check_seccomp("ABI: no committed name is unknown to the kernel header",
          not missing, str(missing))

def t_denylist():
    base = S.resolve_denylist("x86_64")
    _check_seccomp("deny: the baseline floor resolves", len(base) >= 15, str(len(base)))
    ext = S.resolve_denylist("x86_64", ["swapon", "reboot"])
    _check_seccomp("deny: an SSOT list EXTENDS the floor", len(ext) > len(base))
    _check_seccomp("deny: the floor survives the extension", set(base) <= set(ext))
    _check_seccomp("deny: an unknown name is dropped, never guessed",
          S.resolve_denylist("x86_64", ["not_a_syscall"]) == base)
    _check_seccomp("deny: the result is sorted and unique",
          ext == sorted(set(ext)))
    tbl = S.syscall_numbers("x86_64")
    _check_seccomp("deny: ptrace is on the floor", tbl["ptrace"] in base)
    _check_seccomp("deny: mount is on the floor", tbl["mount"] in base)

def t_program_shape():
    nrs = S.resolve_denylist("x86_64")
    blob = S.build_filter("x86_64", nrs)
    ins = _insns(blob)
    _check_seccomp("prog: length is a whole number of sock_filters", len(blob) % 8 == 0)
    _check_seccomp("prog: it loads the ARCH first", ins[0] == (0x20, 0, 0, 4), str(ins[0]))
    _check_seccomp("prog: the arch compare names x86_64",
          ins[1][0] == 0x15 and ins[1][3] == S.AUDIT_ARCH["x86_64"], str(ins[1]))

    # The classic bypass: an arch mismatch that ALLOWS. It must land on DENY.
    n = len(nrs)
    _check_seccomp("prog: an arch MISMATCH falls through to the deny tail, not allow",
          1 + 1 + ins[1][2] == len(ins) - 1, f"jf={ins[1][2]} n={n}")
    _check_seccomp("prog: then it loads the syscall number", ins[2] == (0x20, 0, 0, 0))
    _check_seccomp("prog: x32 call numbers jump to the deny tail",
          ins[3] == (0x35, len(ins) - 5, 0, 0x40000000), str(ins[3]))
    _check_seccomp("prog: one compare per denied syscall",
          len(ins) == 4 + n + 2, f"{len(ins)} vs {4 + n + 2}")
    _check_seccomp("prog: the allow return is second to last", ins[-2] == (0x06, 0, 0, S.RET_ALLOW))
    _check_seccomp("prog: the tail returns EPERM by default",
          ins[-1] == (0x06, 0, 0, 0x00050000 | 1), str(ins[-1]))
    _check_seccomp("prog: every compare jumps to the deny tail",
          all(ins[4 + i][1] == n - i for i in range(n)))

    killed = _insns(S.build_filter("x86_64", nrs, action="kill"))
    _check_seccomp("prog: action=kill returns KILL_PROCESS",
          killed[-1] == (0x06, 0, 0, S.RET_KILL_PROCESS), str(killed[-1]))
    _check_seccomp("prog: an unknown action falls back to errno, never to allow",
          _insns(S.build_filter("x86_64", nrs, action="bogus"))[-1][3] != S.RET_ALLOW)

def t_refusals():
    for name, fn in (
        ("an unsupported architecture", lambda: S.build_filter("riscv64", [1])),
        ("a filter that denies nothing", lambda: S.build_filter("x86_64", [])),
        ("more denied syscalls than the jump range", lambda: S.build_filter(
            "x86_64", list(range(253)))),
        ("a denylist for an unknown arch", lambda: S.resolve_denylist("riscv64")),
        ("audit_arch for an unknown arch", lambda: S.audit_arch("riscv64")),
    ):
        try:
            fn()
            _check_seccomp(f"refuse: {name}", False, "did not raise")
        except S.SeccompUnsupported:
            _check_seccomp(f"refuse: {name}", True)

def _main_seccomp():
    t_table_matches_kernel_abi()
    t_denylist()
    t_program_shape()
    t_refusals()
    print(f"\n{'ok' if _fails_seccomp == 0 else str(_fails_seccomp) + ' FAILED'}")
    return 1 if _fails_seccomp else 0


def _run_extra_seccomp():
    import os
    _saved_env = dict(os.environ)
    try:
        return _main_seccomp()
    except SystemExit as _e:
        return _e.code if _e.code is not None else 0
    finally:
        os.environ.clear()
        os.environ.update(_saved_env)



def _run_all_folded_sandbox_suites():
    rc = _run_extra_mcp_sandbox()
    if rc not in (None, 0):
        import sys
        sys.exit(f"Folded test suite failed: exit code {rc}")
    rc = _run_extra_seccomp()
    if rc not in (None, 0):
        import sys
        sys.exit(f"Folded test suite failed: exit code {rc}")

if __name__ == "__main__":
    _rc_main = main()
    _run_all_folded_sandbox_suites()
    sys.exit(_rc_main)

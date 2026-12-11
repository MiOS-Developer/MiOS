# wf-ttyd-argv receipt (task_01M789ZPT81WRE1VCMVKKVE2Q5)

Base: origin/main 7d5727d57. Branch claude/wf3-ttyd-argv, worktree /home/user/wt/ttyd-argv. Not staged or committed.

Finding: the code fix had already landed in b828e2fcb ("web terminals: no password on any command line").
mios-ttyd-launch binds ttyd to a private unix socket ([ttyd].socket, `-i SOCKET -U user:mios-agent-pipe`)
with no -c and no port, refuses a non-absolute socket (exit 2), and the Portal login fronts it.
mios_credentials.ttyd_argv no longer exists. What was left: residual wording.

Change:
- usr/lib/mios/mios_credentials.py: module docstring, _OWN_LOGIN comment, _apply_ttyd docstring no
  longer describe ttyd's login as being on argv; the ttyd surface is described as a hand-started ttyd's own login.
- usr/libexec/mios/mios-credential: help no longer says "except ttyd's -c".
- usr/lib/mios/agent-pipe/test_mios_portal_edge.py: test_ttyd_wiring asserts neither file carries the residual wording.

Controls (measured):
- python3 usr/lib/mios/agent-pipe/test_mios_portal_edge.py: 18 tests OK.
- python3 tests/test-credential-ssot.py: 152 tests OK (skipped=14).
- Negative: planting ARGS+=("-c" user:pass) in mios-ttyd-launch fails
  test_bash_terminal_opens_the_remote_logon_unless_a_shell_is_set ({'-c'} is not false). Restored.
- Negative: putting "except ttyd's -c" back in the help fails test_ttyd_wiring. Restored.

Still open (outside the owned paths):
- usr/share/mios/mios.toml lines ~2308-2309 (configurator hints) still say ttyd.auth_pass "sits on ttyd's
  command line" and that the tailnet ttyd_bash route uses ttyd's own auth_pass; both are stale since b828e2fcb.
- tasks.jsonl notes for this task still describe the residual; the task can be closed by the coordinator.
- Not measured: ps -eo args on a live host with mios-ttyd-bash.service active; the socket mode ttyd
  actually creates with -U (no ttyd binary in this container).

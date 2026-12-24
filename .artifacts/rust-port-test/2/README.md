# Rust test bundle 2: the MCP server (Dec 22, 01:55 UTC)

For testing beside the Python on the machines. Nothing here installs or replaces anything.

- `mios-agent-relay`: static x86-64 Linux build with the MCP server, the `mios` command and the workspace dispatcher inside. Source: branch `claude/project-thread-jo501i`, commit `6b392ee32`.
- `mcp-beside.py`: starts the installed Python server and the Rust one as its own children, asks both the same 11 read-only questions, and prints which answers differ, plus first-answer time, memory and CPU.

## Run it
    mkdir -p /var/tmp/mios-rust-test-2 && cd /var/tmp/mios-rust-test-2
    cp <this folder>/mcp-beside.py .
    # in a separate checkout of commit 6b392ee32, Rust 1.100.1, about 9 minutes on 4 cores:
    #   cd tools/native && cargo build --release --locked --target x86_64-unknown-linux-musl -p mios-agent-relay
    cp <that checkout>/tools/native/target/x86_64-unknown-linux-musl/release/mios-agent-relay .
    python3 mcp-beside.py > report.txt 2>&1

Run it as the desktop user that runs the agents, so the agent relay's state is the real one. It takes under a minute. If the installed Python server lives elsewhere, pass `--python "INTERPRETER PATH"`.
If fapolicyd or SELinux refuses to run `mios-agent-relay`, stop and report it. Do not switch either off or add a trust rule for this test.

Then, if the report is clean, try it with one real agent CLI in a test session of its own: a private config that names `/var/tmp/mios-rust-test-2/mios-agent-relay` with the arguments `run mios-mcp-server`. Ask it for something read-only (list windows, system status, agent list). Don't touch the config of a running agent.

## Do not
- Copy it over `/usr/libexec/mios/mios-agent-relay` or `/usr/libexec/mios/mios-mcp-server`: about 15 callers still start that path with Python.
- Call tools that change something (services, windows, files, packages, reboot) in this round.
- Stop or restart a running MCP server, relay or agent.

## Expected differences
- Wording of system errors (`[Errno 2] ...` against `... (os error 2)`), time stamps and process ids.
- An installed Python from before main 771149c95 can list different tools.

## Measured in a cloud container
First answer 0.3 s against 2.4 s, memory 10 MB against 92 MB, CPU 0.2 s against 2.0 s; 10 of 11 answers the same, and the eleventh differs only in the wording of a missing-file error.
Not tested: a machine with MiOS running, a real agent CLI, a second machine as federation member.

## Send back
`report.txt`, both `mcp-NN-*.json` files of anything marked DIFFERS that the list above does not explain, the two `mcp-stderr-*.txt` files, the machine, the account and the installed commit, to the thread "Port MiOS Python to Rust".

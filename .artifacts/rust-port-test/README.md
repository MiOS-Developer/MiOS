# Rust test bundle 1 (Dec 22, 00:50 UTC)

For testing beside the Python on the machines. Nothing here installs or replaces anything.

- `miosd`: static x86-64 Linux build with 130 ported tools inside; each runs as `miosd run TOOL ARGS`.
- Source: branch `claude/project-thread-jo501i`, commit `5134f824c6b683171a214b5ecd7fa4d2bc4b58ce`.
- `tools.tsv`: every tool, the Python file it replaces, its unit, and whether `safe.txt` runs it.
- `beside.py`, `safe.txt`, `run-safe.py`: run both versions with the same arguments and compare them.

## Run it
    mkdir -p /var/tmp/mios-rust-test && cd /var/tmp/mios-rust-test
    cp <this folder>/* . && sha256sum -c SHA256SUMS && chmod 755 miosd
    BESIDE_DIR=/var/tmp/mios-rust-test nice python3 run-safe.py 60 > report.txt 2>&1

Run it as the account that normally runs the tool (root for thermald, powerd, power-sampler, container_gc, cdi-gen, pstore; mios-ai for the arbiter and cron director; the desktop user for gamemode-watch). It takes about 8 minutes; pass 15 instead of 60 for a quick pass. One tool: `python3 beside.py mios-thermald status --json`.
If fapolicyd or SELinux refuses to run `miosd`, stop and report it. Do not switch either off or add a trust rule for this test.

To build it instead (Rust 1.100.1): in a separate checkout of that commit, `cd src/mios-rs && cargo build --release --locked --target x86_64-unknown-linux-musl -p miosd`. It took 6 minutes on 4 cores.

## What counts as a match
- Same exit code and same stdout. These differ by design: timestamps, process ids, load and memory figures (`mios-system-status`, `mios-sys-env`, `powerd.py --status`), and task numbers missing from help text.
- stderr wording may differ (`Errno 111` against `os error 111`); report it only when the meaning differs.
- For a service, also compare CPU and own memory. The Python's start-up is in its CPU figure, so use 60 seconds or more.

## Do not run in this round
- **Any tool that safe.txt does not name.** Many change services, disks, the firewall, accounts or the database.
- These start real work even with `--help`: mios-daemon, mios-model-router, mios-policy-arbiter, mios-cron-director, mios-launcher-daemon, mios-gamemode-watch, mios-adguard-firstboot, mios-bound-images-firstboot, mios-models-firstboot, mios-sigpolicy-firstboot, mios-cursor-apply, seed-db-config.py, materialize-build-ctx.py.
- Never copy `miosd` over `/usr/bin/miosd`, and never run it as `miosd daemon` here: only `miosd run TOOL`.

## Known gaps
- Not in this bundle: agent-pipe and its gateways, the MCP server, worker launcher and agent panes, the Xbox tools, the repo checks, Hermes and Open WebUI. The Python that uses the most memory is therefore not replaced yet.
- Slower than the Python: `mios-app-search` and `mios-tool-search`, because they read the whole of mios.toml several times. Being fixed.
- `mios-daemon` needs the `sqlite3` command, which no image installs yet.
- Tested only in a cloud container with no MiOS running: no real sensors, services, database or desktop.
- The Python on a machine must be from main 7e335260e or close to it. An older copy can differ because the Python changed.

## Send back
`report.txt`, the two output files of anything marked DIFFERS that the list above does not explain, and the machine, account and installed commit. Send them to the thread "Port MiOS Python to Rust".

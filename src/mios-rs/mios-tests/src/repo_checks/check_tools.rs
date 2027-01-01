// AI-hint: Tests of the Python check programs still run by the gate, of the residual-placeholder check, the monitor's collectors and two promises of the hand-written docs.
// AI-related: src/mios-rs/mios-tests/src/repo_checks.rs, src/mios-rs/mios-tests/src/support.rs, tools/drift-checks.py, tools/check-docs.py, tools/check-runtime.py, tools/check-testhygiene.py, usr/libexec/mios/mios-mon.py, automation/98-drift-checks.sh
use crate::support::*;
use serde_json::{json, Value};
use std::{fs, os::unix::fs::symlink, path::Path};

const DRIFT: &str = "tools/drift-checks.py";
const HYGIENE: &str = "tools/check-testhygiene.py";

fn check(program: &str, name: &str, root: &Path) -> Run {
    run("python3")
        .args([program, name])
        .env("MIOS_DRIFT_ROOT", root)
        .limit(300)
}

/// A git checkout holding these files, all tracked.
fn checkout(files: &[(&str, &str)]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    files
        .iter()
        .for_each(|(path, body)| write(&dir.path().join(path), body));
    let git = run("sh").args(["-c", "git init -q && git add -A"]);
    git.dir(dir.path()).ok().unwrap();
    dir
}

/// What `code` prints as JSON, with FILE loaded as the module `m`.
fn module(file: &str, code: &str) -> Result<Value, Box<dyn std::error::Error>> {
    // Without pip the monitor cannot start an install of its missing display packages.
    let load = "import importlib.util as u, json, os, sys\nsys.modules['pip'] = None\n\
                s = u.spec_from_file_location('m', sys.argv[1]); m = u.module_from_spec(s); s.loader.exec_module(m)\n";
    let program = run("python3").args(["-c", &format!("{load}{code}"), file]);
    Ok(serde_json::from_str(
        &program.env("MIOS_RESOLVER_NATIVE", "0").ok()?,
    )?)
}

fn an_unknown_check_is_a_usage_error() -> Check {
    for program in [
        DRIFT,
        HYGIENE,
        "tools/check-docs.py",
        "tools/check-runtime.py",
    ] {
        for args in [&[program][..], &[program, "no-such-check"]] {
            let done = run("python3").args(args).done()?;
            assert_eq!(done.code, 2, "{args:?}");
            has(&done.err, &["usage: "])?;
        }
    }
    Ok(())
}

/// A check may report a violation or a missing tool here, but not crash or fail without a word.
fn every_drift_check_reports_on_the_shipped_tree() -> Check {
    let names = module(DRIFT, "print(json.dumps(list(m.SUBCOMMANDS)))")?;
    assert!(!names.as_array().unwrap().is_empty());
    for name in names.as_array().unwrap() {
        let done = check(DRIFT, name.as_str().unwrap(), repo()).done()?;
        let said = done.out + &done.err;
        lacks(&said, &["Traceback"])?;
        assert!(
            done.code == 0 || !said.trim().is_empty(),
            "{name} failed silently"
        );
    }
    Ok(())
}

/// The gate starts each check of the program from the function of the same name.
fn the_gate_runs_every_drift_check() -> Check {
    let gate: String = text("automation/98-drift-checks.sh")
        .lines()
        .filter(|line| !line.trim_start().starts_with('#'))
        .flat_map(|line| [line, "\n"])
        .collect();
    lacks(&gate, &["if false"])?;
    let names = module(DRIFT, "print(json.dumps(list(m.SUBCOMMANDS)))")?;
    for name in names.as_array().unwrap() {
        let name = name.as_str().unwrap();
        let function = format!("check_{}", name.replace('-', "_"));
        has(&gate, &[&format!("\n    _run_check {function}\n")])?;
        let body = gate.split_once(&format!("\n{function}() {{\n"));
        let body = body.and_then(|(_, rest)| rest.split_once("\n}\n"));
        let (body, _) = body.ok_or_else(|| format!("{function} is not defined"))?;
        has(body, &[&format!("{DRIFT} {name}")])?;
    }
    Ok(())
}

fn a_broken_configured_resolver_is_refused() -> Check {
    let name = "resolver-differential-parity";
    let bin = tempfile::tempdir()?;
    let at = bin.path().join("mios-resolver");
    let refused = |why| {
        check(DRIFT, name, repo())
            .env("MIOS_NATIVE_BIN_DIR", bin.path())
            .refused(why)
    };
    lacks(&refused("configured resolver is missing")?, &["Traceback"])?;
    stand_in(bin.path(), "mios-resolver", "invalid executable\n");
    let said = refused("execution failed")?;
    has(&said, &[at.to_str().unwrap()])?;
    lacks(&said, &["Traceback"])
}

fn a_dropped_or_broken_subject_is_never_a_pass() -> Check {
    const SURFACE: &str = "usr/lib/mios/agent-pipe/mios_surface.py";
    const SERVER: &str = "usr/lib/mios/agent-pipe/server.py";
    const GOLDEN: &str = "usr/share/mios/ai/v1/surface.generated.json";
    const TEST: &str = "tests/test_a.py";
    let project =
        "def project_package(path):\n    return {}\ndef diff_surface(new, old):\n    return []\n";
    let surface = &[(SURFACE, project), (SERVER, ""), (GOLDEN, "{}")][..];
    let (parity, clean) = ("surface-parity", "test-hermeticity");
    let (two, three) = (
        [surface[1], surface[0], surface[2]],
        [surface[2], surface[0], surface[1]],
    );
    let (one, pipe) = (
        [(TEST, "")],
        [(TEST, ""), ("usr/lib/mios/agent-pipe/a.py", "")],
    );
    // The check, its files, what happens to the first of them, and the refusal.
    for (name, files, break_it, why) in [
        (parity, surface, "rm $F", "is tracked but missing"),
        (parity, &two, "rm $F", "is tracked but missing"),
        (parity, &three, "rm $F", "golden unreadable"),
        (
            parity,
            surface,
            "echo import no_such > $F",
            "did not import",
        ),
        (clean, &pipe, "rm -r tests", "tests is tracked but missing"),
        (clean, &one, "ln -sf gone $F", "cannot be read"),
        // What even root cannot list: no folder at all.
        (clean, &one, "rm -r tests; touch tests", "cannot be listed"),
    ] {
        let dir = checkout(files);
        check(DRIFT, name, dir.path()).ok()?;
        run("sh")
            .args(["-c", break_it])
            .env("F", files[0].0)
            .dir(dir.path())
            .ok()?;
        let done = check(DRIFT, name, dir.path()).done()?;
        assert_eq!(done.code, 1, "{name}: {break_it}");
        has(&done.err, &[why])?;
    }
    // A checkout that never had the file, and a folder that is no checkout, have nothing to check.
    check(DRIFT, "surface-parity", checkout(&[]).path()).ok()?;
    check(DRIFT, "surface-parity", tempfile::tempdir()?.path()).ok()?;
    Ok(())
}

fn untracked_tests_are_scanned_but_not_caches() -> Check {
    let live = "import psycopg\nconn = psycopg.connect('dbname=x')\n";
    let dir = checkout(&[("tests/test_ok.py", "import unittest\n")]);
    let plant = |folder: &str| {
        write(
            &dir.path().join("tests").join(folder).join("test_live.py"),
            live,
        )
    };
    let skipped = [
        "vendored/tool",
        ".cargo/registry/src/crate",
        "target/debug",
        ".devloop/scratch",
        ".any",
        "nested",
    ];
    skipped.iter().for_each(|folder| plant(folder));
    fs::create_dir(dir.path().join("tests/nested/.git"))?;
    check(DRIFT, "test-hermeticity", dir.path()).ok()?;
    plant("active");
    let done = check(DRIFT, "test-hermeticity", dir.path()).done()?;
    assert_eq!(
        (done.code, done.err.lines().count()),
        (1, 1),
        "{}",
        done.err
    );
    has(&done.err, &["tests/active/test_live.py:2 "])
}

/// The two comment lexers, compared over a tree of one shell script.
fn the_comment_lexers_must_agree() -> Check {
    let dir = checkout(&[("tools/a.sh", "#!/bin/sh\n# One comment.\ntrue\n")]);
    let lex = |lexer: &Path| {
        check("tools/check-docs.py", "comment-lex", dir.path()).env("MIOS_COMMENT_LEX_BIN", lexer)
    };
    has(&lex(Path::new("")).ok()?, &["SKIPPED: mios-comment-lex"])?;
    lex(Path::new(""))
        .env("MIOS_DRIFT_REQUIRE_TOOLS", "1")
        .refused("were never compared")?;
    let bin = tempfile::tempdir()?;
    lex(&stand_in(bin.path(), "nothing", "#!/bin/sh\necho []\n"))
        .refused("1 files lex differently")?;
    lex(&stand_in(bin.path(), "broken", "#!/bin/sh\nexit 3\n"))
        .refused("native lexer execution failed")?;
    if native("mios-comment-lex").done()?.code == 127 {
        return skip("mios-comment-lex is not built");
    }
    let find = format!(
        "#!/bin/sh\nexec '{}/tools/lib/native.sh' mios-comment-lex \"$@\"\n",
        repo().display()
    );
    let built = stand_in(bin.path(), "built", &find);
    has(
        &lex(&built).ok()?,
        &["Tested 1 non-python source files", "SUCCESS"],
    )?;
    let empty = checkout(&[]);
    lex(&built)
        .env("MIOS_DRIFT_ROOT", empty.path())
        .refused("no source file was compared")?;
    Ok(())
}

/// Each old setting path with its older names, all without their MIOS_ prefix.
fn every_step_of_the_alias_table_is_used() -> Check {
    let rows = [
        ("identity.username", "USER DEFAULT_USER"),
        ("ai.vllm.v1_engine", "VLLM_USE_V1"),
        ("ai.vllm.gpu-memory.util", "VLLM_GPU_MEMORY_UTIL"),
        ("ai.endpoint", "AI_ENDPOINT ENDPOINT"),
        ("ai.opencode_model", "OPENCODE_MODEL"),
        ("ai.temperature", ""),
        ("image.sidecars.forge", "FORGE_IMAGE FORGE_VERSION"),
        ("image.sidecars.k3s_version", "K3S_VERSION"),
        ("ports.guacamole_web", "PORT_GUACAMOLE GUACAMOLE_PORT"),
        ("ports.forge_http", "PORT_FORGE_HTTP FORGE_HTTP_PORT"),
        ("ports.ssh", ""),
        ("ports.categories.ai.base", ""),
        ("routing.launch_timeout", "LAUNCH_TIMEOUT"),
        ("routing.domains.code", "ROUTING_DOMAINS_CODE"),
        ("services.webtools.cdp_url", "CRAWL_CDP_URL"),
        ("services.webtools.other", ""),
        ("services.forge.image", ""),
        ("services.forge.http_port", "FORGE_HTTP_PORT"),
        ("services.open-webui.port", "OPEN_WEBUI_PORT"),
        ("services.orphan", ""),
        ("offline.backup_dir", "PG_BACKUP_DIR OFFLINE_BACKUP_DIR"),
        ("offline.backup.dir", "PG_BACKUP_DIR OFFLINE_BACKUP_DIR"),
        ("offline.backups", ""),
        ("paths.mios_toml", "TOML"),
        ("paths.mios-toml", "MIOS_TOML"),
        (
            "units.var-lib-nfs-rpc_pipefs.mount",
            "UNIT_VAR_LIB_NFS_RPC_PIPEFS_MOUNT",
        ),
        ("no.such.section", ""),
    ];
    let code = format!(
        "print(json.dumps([m.get_aliases(p) for p, _ in {}]))",
        json!(rows)
    );
    let got = module("usr/lib/mios/mios_toml.py", &code)?;
    for ((path, want), got) in rows.iter().zip(got.as_array().unwrap()) {
        let want: Vec<String> = want
            .split_whitespace()
            .map(|name| format!("MIOS_{name}"))
            .collect();
        assert_eq!(got, &json!(want), "{path}");
    }
    Ok(())
}

fn a_malformed_alias_table_is_refused() -> Check {
    // One rule list each, and what is wrong with it.
    let rules = [
        ("SHIPPED", ""),
        ("SHIPPED + (dict(prefix=('converge.',), default=()),)", "is unreachable"),
        // An earlier rule's `unless` or `need` leaves the later one open.
        ("(dict(prefix=('a.',), unless=('a.b.',), default=()), dict(prefix=('a.b.',), default=()), \
           dict(prefix=('c',), need='_.', default=()), dict(prefix=('cd.',), default=()))", ""),
        ("(dict(prefix=('x.',), default=(), keys={'lower': (P + 'X',)}),)", "never matches"),
        ("(dict(prefix=('x.',), default=(), keys={'A.B': (P + 'X',)}),)", "never matches"),
        ("(dict(prefix=('x.',), default=(), keys={'A-B': (P + 'X',)}),)", "never matches"),
        ("(dict(prefix=('x.',), fold='', default=(), keys={'A.B': (P + 'X',)}),)", ""),
        ("(dict(prefix=('x.',), default=('X_{}',)),)", "is not a MIOS_* identifier template"),
        ("(dict(prefix=('x.',), default=(P + '{group}_{}',)),)", "uses {group} outside"),
        ("(dict(prefix=('x.',), default=P + 'X'),)", "names must be a tuple"),
        ("(dict(prefix=('x.',), default=(), typo=1),)", "unknown field(s) typo"),
        ("(dict(prefix=('x.',)),)", "a default"),
        ("(), {'a.b': ('mios_lower',)}", "is not a MIOS_* identifier template"),
    ];
    let tables: String = rules
        .iter()
        .map(|(rule, _)| format!("table({rule}),"))
        .collect();
    let code = format!(
        "sys.path.insert(0, 'usr/lib/mios'); import mios_toml\nfrom types import SimpleNamespace\n\
         SHIPPED, P = mios_toml.COMPAT_ALIAS, 'MIOS' + '_'\n\
         def table(rules, exact=mios_toml.COMPAT_ALIAS_EXACT):\n    \
         return m.ca_table_errors(SimpleNamespace(COMPAT_ALIAS=rules, COMPAT_ALIAS_EXACT=exact))\n\
         print(json.dumps([{tables}]))"
    );
    let got = module("tools/check-runtime.py", &code)?;
    for ((rule, want), got) in rules.iter().zip(got.as_array().unwrap()) {
        let errors = got.as_array().unwrap();
        assert_eq!(
            errors.len(),
            usize::from(!want.is_empty()),
            "{rule}: {errors:?}"
        );
        errors
            .iter()
            .try_for_each(|error| has(error.as_str().unwrap(), &[want]))?;
    }
    Ok(())
}

/// Python test files, `;` for a line end, and the lines whose directory nothing removes.
const TEMPORARY: &[(&str, &str, &[u32])] = &[
    ("masked by another", "class T:;  def setUp(self):;    self.tmp = tempfile.mkdtemp();    self.addCleanup(shutil.rmtree, self.tmp, True);  def test_x(self):;    out = tempfile.mkdtemp();    print(out)", &[6]),
    ("both removed", "class T:;  def setUp(self):;    self.tmp = tempfile.mkdtemp();    self.addCleanup(shutil.rmtree, self.tmp, True);  def test_x(self):;    out = tempfile.mkdtemp();    self.addCleanup(shutil.rmtree, out, True)", &[]),
    ("a TemporaryDirectory elsewhere", "a = tempfile.TemporaryDirectory();b = tempfile.mkdtemp()", &[2]),
    ("addCleanup", "def t(self):;  d = tempfile.mkdtemp();  self.addCleanup(shutil.rmtree, d, True)", &[]),
    ("opt-in atexit", "OUT = Path(os.environ.get('X') or tempfile.mkdtemp());if not os.environ.get('X'):;  atexit.register(shutil.rmtree, OUT, True)", &[]),
    ("tearDown attribute", "class T:;  def setUp(self):;    self.tmp = Path(tempfile.mkdtemp()).resolve();  def tearDown(self):;    shutil.rmtree(self.tmp)", &[]),
    ("class cleanup", "class T:;  @classmethod;  def setUpClass(cls):;    cls.out = tempfile.mkdtemp();    cls.addClassCleanup(shutil.rmtree, cls.out, True)", &[]),
    ("finally", "def run():;  home = tempfile.mkdtemp();  try:;    pass;  finally:;    shutil.rmtree(home, ignore_errors=True)", &[]),
    ("inside a removed one", "class T:;  def setUp(self):;    self.tmp = tempfile.mkdtemp();    self.addCleanup(shutil.rmtree, self.tmp);  def test(self):;    d = tempfile.mkdtemp(dir=self.tmp)", &[]),
    ("parent of a joined path", "def t(self):;  hang = os.path.join(tempfile.mkdtemp(), 'qs');  self.addCleanup(shutil.rmtree, os.path.dirname(hang), True)", &[]),
    ("helper", "def _rm(path):;  shutil.rmtree(path, ignore_errors=True);def t(self):;  d = tempfile.mkdtemp();  self.addCleanup(_rm, d)", &[]),
    ("rmdir", "def t(self):;  d = tempfile.mkdtemp();  self.addCleanup(lambda: os.rmdir(d))", &[]),
    ("removed by the caller", "def _new():;  return tempfile.mkdtemp();def t(self):;  d = _new();  self.addCleanup(shutil.rmtree, d)", &[]),
    ("container", "_DIRS = [];def _clean():;  for d in _DIRS:;    shutil.rmtree(d, True);atexit.register(_clean);def t():;  d = tempfile.mkdtemp();  _DIRS.append(d)", &[]),
    ("wrapper", "_orig = tempfile.mkdtemp;def _cleaned(*a, **kw):;  d = _orig(*a, **kw);  atexit.register(shutil.rmtree, d, True);  return d;tempfile.mkdtemp = _cleaned;def t():;  d = tempfile.mkdtemp()", &[]),
    ("other function", "def a():;  d = tempfile.mkdtemp();  shutil.rmtree(d);def b():;  d = tempfile.mkdtemp()", &[5]),
    ("kept parent", "class T:;  def setUp(self):;    self.tmp = tempfile.mkdtemp();    self.addCleanup(shutil.rmtree, self.tmp);  def test(self):;    d = tempfile.mkdtemp(dir=self.keep)", &[6]),
    ("the caller keeps it", "def _new():;  return tempfile.mkdtemp();def t(self):;  d = _new();  shutil.rmtree(tempfile.gettempdir() + '/x')", &[2]),
    ("never bound", "def t(run):;  shutil.rmtree('/nonexistent', True);  run(env={'XDG_RUNTIME_DIR': tempfile.mkdtemp()})", &[3]),
    ("empty wrapper", "_orig = tempfile.mkdtemp;def _cleaned(*a, **kw):;  return _orig(*a, **kw);tempfile.mkdtemp = _cleaned;def t():;  d = tempfile.mkdtemp();  shutil.rmtree('/nonexistent', True)", &[6]),
];
fn every_temporary_directory_must_be_removed() -> Check {
    for bad in [false, true] {
        let rows = TEMPORARY.iter().filter(|row| row.2.is_empty() != bad);
        let (mut files, mut want) = (Vec::new(), Vec::new());
        for (name, source, lines) in rows {
            let path = format!("tests/test-{name}.py");
            want.extend(lines.iter().map(|line| format!("{path}:{line}")));
            files.push((path, source.replace(';', "\n")));
        }
        let files: Vec<_> = files
            .iter()
            .map(|(path, body)| (&**path, &**body))
            .collect();
        let done = check(HYGIENE, "temp-fixture-cleanup", checkout(&files).path()).done()?;
        let why = " makes a temporary directory nothing removes";
        let found = done.out.lines().filter(|line| !line.is_empty());
        let mut got: Vec<_> = found.map(|line| line.split(why).next().unwrap()).collect();
        got.sort_unstable();
        want.sort_unstable();
        assert_eq!(
            (done.code, got),
            (i32::from(bad), want.iter().map(|w| &**w).collect())
        );
    }
    Ok(())
}

fn a_unit_may_not_keep_a_placeholder() -> Check {
    let gate = |root: &Path, deployed: bool| {
        run("bash")
            .args([
                "automation/98-drift-checks.sh",
                "check_no_residual_placeholders",
            ])
            .env("MIOS_DRIFT_ROOT", root)
            .env("MIOS_DRIFT_CHECK_ROOT", root)
            .env("MIOS_DEPLOYED_UNITS", if deployed { "1" } else { "" })
    };
    has(
        &gate(repo(), false).ok()?,
        &["no residual un-allowlisted ${MIOS_*} placeholders"],
    )?;
    let generated = "# DO NOT EDIT -- regenerate via miosd\n[Container]\n";
    let known = "${MIOS_PORTS_AGENT_PIPE:-8700}";
    // A unit, why a source tree refuses it and why a deployed one does; "" is a pass.
    for (name, unit, source, deployed) in [
        ("a.service", "[Service]\nEnvironment=PORT=${MIOS_PORT_FOO}\n", "MIOS_PORT_FOO", "MIOS_PORT_FOO"),
        ("b.service", "[Service]\nEnvironmentFile=-/run/x\nExecStart=/bin/true ${MIOS_PORT_FOO:-8643}\n", "MIOS_PORT_FOO", "MIOS_PORT_FOO"),
        ("c.container", &format!("[Container]\nPublishPort=127.0.0.1:{known}:8700\n"), "c.container", "c.container"),
        // Phase 34 still renders these two in a source tree.
        ("d.container", &format!("{generated}PublishPort={known}:8700\n"), "", "deployed unit tree"),
        ("e.service", &format!("[Service]\nEnvironment=P={known}\n"), "", "deployed unit tree"),
        ("f.container", &format!("{generated}PublishPort=${{MIOS_PORT_FOO:-1}}:1\n"), "f.container", "f.container"),
        // systemd or the shell fills these in when the service starts.
        ("g.service", "# ${MIOS_PORT_FOO}\n[Service]\nEnvironmentFile=-/run/x\nExecStart=/bin/sh -c 'echo $${MIOS_PORT_FOO}' ${MIOS_RUNTIME_ONLY}\n", "", ""),
    ] {
        let dir = tree(&["usr/share/mios/mios.toml"]);
        fs::create_dir(dir.path().join("usr/lib"))?;
        symlink(repo().join("usr/lib/mios"), dir.path().join("usr/lib/mios"))?;
        let folder = if name.ends_with(".service") { "usr/lib/systemd/system" } else { "usr/share/containers/systemd" };
        write(&dir.path().join(folder).join(name), unit);
        for (why, deployed) in [(source, false), (deployed, true)] {
            let run = gate(dir.path(), deployed);
            if why.is_empty() { run.ok()? } else { run.refused(why)? };
        }
    }
    Ok(())
}

/// The monitor's collectors: a name, Python run in its module, and the JSON it prints. D is an empty folder and the
/// whole PATH, `program` puts a shell script in it, `config` replaces the settings.
const MONITOR: &[(&str, &str, &str)] = &[
    (
        "ports follow the layers and the stack offset",
        r#"
import mios_toml
layers = '[ports]\nstack_id = 1\nllm_light = 1\nadguard_dns = 53\n[ports.categories.ai]\nbase = 32000\nstride = 10\nmembers = ["llm_light"]', '[ports.categories.ai]\nbase = 33000', '[ports.categories.ai]\nbase = 34000'
config(mios_toml.load_merged(layers=[save(str(i), text) for i, text in enumerate(layers)]))
m.listening_tcp_ports = lambda: {44000}
show([s for s in m.get_services() if s[0] != 'wsl-engine'])"#,
        r#"[["llm_light", 44000, true], ["adguard_dns", 53, false], ["podman-machine", 0, false]]"#,
    ),
    (
        "nothing is healthy without ports or a Windows host",
        "m.IS_WINDOWS = True; config({}); show(m.get_services())",
        r#"[["wsl-engine", 0, false], ["podman-machine", 0, false]]"#,
    ),
    (
        "only a successful WSL listing counts",
        r#"
def listed(body): program('wsl.exe', body); return sorted(m.running_wsl_distros())
show([listed(r"printf 'M\000i\000O\000S\000\n\000'"), listed('echo MiOS'), listed('echo ERROR: listing failed; exit 1')])"#,
        r#"[["MiOS"], ["MiOS"], []]"#,
    ),
    // Each layer is read, then removed, from the strongest down.
    (
        "on Windows user beats host beats vendor, and fragments beat their file",
        r#"
names = 'usr/share/mios/mios.toml', 'usr/lib/mios/mios.d/10-theme.toml', 'etc/mios/mios.toml', 'etc/mios/mios.d/10-theme.toml', 'user/mios.toml', 'user/mios.d/10-theme.toml'
files = [save(name, f"[colors]\nbg = '#{i:06x}'") for i, name in enumerate(names)]
m.IS_WINDOWS = True; m.__file__ = D + '/usr/libexec/mios/mios-mon.py'
m.layer_paths = lambda: [files[0], '/etc/mios/mios.toml', files[4]]
def strongest(file): bg = m.monitor_config()['colors']['bg']; os.remove(file); return int(bg[1:])
show([strongest(file) for file in reversed(files)])"#,
        "[5, 4, 3, 2, 1, 0]",
    ),
    (
        "the engine is online only after a good host answer",
        r#"
def online(body): program('podman', body); return m.engine_online(force=True)
good = """echo '{"host":{"arch":"amd64"}}'"""
show([m.engine_online(force=True)] + [online(b) for b in (good, good + '; exit 1', 'echo {}', 'echo []', 'echo invalid', 'exec /bin/sleep 9')])"#,
        "[false, true, false, false, false, false, false]",
    ),
    (
        "a disabled or invalid port is not even tried",
        r#"
tried = []
def closed(*a, **k): tried.append(a); raise OSError('closed')
m.socket.create_connection = closed
opened = lambda *ports: [any(m.check_port('127.0.0.1', p) for p in ports), len(tried)]
show(opened(None, 0, -1, True, '42', 65536) + opened(44000))"#,
        "[false, 0, false, 2]",
    ),
    // The function is only defined where the display packages are installed, so it is read from the source.
    (
        "colours and transparency follow the settings on every platform",
        r#"
import ast
node = [n for n in ast.walk(ast.parse(open(m.__file__).read())) if getattr(n, 'name', '') == 'load_ssot_colors']
exec(compile(ast.Module(node, []), 'm', 'exec'), m.__dict__)
def clear(windows, **theme):
    m.IS_WINDOWS = windows; config({'colors': {'bg': '#102030', 'surface': '#203040'}, 'theme': theme})
    colours, clear = m.load_ssot_colors(); return clear, colours['bg'], colours['surface']
got = [clear(True, acrylic=True, opacity=75), clear(False, acrylic=True, opacity=75), clear(False, acrylic=False, opacity=75), clear(False, acrylic=True, opacity=100), clear(False)]
show([[g[0] for g in got], sorted({g[1:] for g in got})])"#,
        r##"[[true, true, false, false, false], [["#102030", "#203040"]]]"##,
    ),
];
fn the_monitor_reports_what_is_there() -> Check {
    const HELP: &str = "D = os.environ['PATH'] = os.environ['D']
def save(name, text):
    path = f'{D}/{name}'; os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, 'w') as f: f.write(text)
    return path
def program(name, body): os.chmod(save(name, '#!/bin/sh\\n' + body), 0o755)
def config(data): m.monitor_config = lambda: data
def show(value): print(json.dumps(value))
";
    for (name, code, want) in MONITOR {
        let dir = tempfile::tempdir()?;
        let folder = dir.path().display();
        let code = format!("os.environ['D'] = '{folder}'\n{HELP}{code}");
        let got = module("usr/libexec/mios/mios-mon.py", &code)?;
        assert_eq!(got, serde_json::from_str::<Value>(want)?, "{name}");
    }
    Ok(())
}

fn the_docs_use_the_name_mios_field() -> Check {
    // Left out: pages distilled from source comments, and the record of the rename with its title.
    let distilled = regex::Regex::new(r"/manual/(root\.md|deploy\.md|installation\.md|_harvest/)")?;
    let named = |path: &str, text: &str| {
        let body = match text.split("\n---\n").collect::<Vec<_>>()[..] {
            [head, _, ref rest @ ..] if path.contains("/adr/0008-") => {
                format!("{head}\n{}", rest.join("\n"))
            }
            _ => text.to_owned(),
        };
        let told = |line: &&str| {
            !(path.contains("/adr/0008-") && line.starts_with("> MiOS-Cat was renamed"))
        };
        body.lines()
            .filter(told)
            .any(|line| line.contains("MiOS-Cat"))
    };
    let docs = files(r"^(installation/README\.md|usr/share/doc/mios/.*\.(md|html))$");
    let mut docs = docs
        .into_iter()
        .filter(|path| !distilled.is_match(path))
        .peekable();
    assert!(docs.peek().is_some());
    let record = "hint\n---\ntitle: MiOS-Cat\n---\n> MiOS-Cat was renamed\n";
    let adr = "/adr/0008-a.md";
    assert!(!named(adr, record) && named(adr, &format!("{record}MiOS-Cat")));
    assert!(named("a.md", "> MiOS-Cat was renamed") && named("a.md", "\n---\nMiOS-Cat\n---\n"));
    let old: Vec<&str> = docs.filter(|path| named(path, text(path))).collect();
    assert!(old.is_empty(), "{old:?}");
    Ok(())
}

fn the_guide_names_both_workspaces_and_the_tools() -> Check {
    let guide = text("CONTRIBUTING.md");
    has(
        guide,
        &["rustup toolchain install", "MinGW binutils", "dlltool.exe"],
    )?;
    for folder in ["src/mios-rs", "tools/native"] {
        has(
            guide,
            &[&format!("(cd {folder} && cargo test --workspace)")],
        )?;
        has(text(&format!("{folder}/Cargo.toml")), &["[workspace]"])?;
    }
    has(
        text("rust-toolchain.toml"),
        &["clippy", "rustfmt", "llvm-tools-preview"],
    )
}

pub const CASES: &[Case] = &[
    (
        "an unknown check name is a usage error",
        an_unknown_check_is_a_usage_error,
    ),
    (
        "drift checks report on the shipped tree",
        every_drift_check_reports_on_the_shipped_tree,
    ),
    (
        "the gate runs every drift check",
        the_gate_runs_every_drift_check,
    ),
    (
        "a broken configured resolver is refused",
        a_broken_configured_resolver_is_refused,
    ),
    (
        "a check without its subject fails",
        a_dropped_or_broken_subject_is_never_a_pass,
    ),
    (
        "untracked tests are scanned, caches not",
        untracked_tests_are_scanned_but_not_caches,
    ),
    (
        "the comment lexers must agree",
        the_comment_lexers_must_agree,
    ),
    (
        "the alias table gives every old name",
        every_step_of_the_alias_table_is_used,
    ),
    (
        "a malformed alias table is refused",
        a_malformed_alias_table_is_refused,
    ),
    (
        "tests remove their temporary directories",
        every_temporary_directory_must_be_removed,
    ),
    (
        "a unit may not keep a placeholder",
        a_unit_may_not_keep_a_placeholder,
    ),
    (
        "the monitor reports what is there",
        the_monitor_reports_what_is_there,
    ),
    (
        "docs: MiOS-Cat is called MiOS-Field",
        the_docs_use_the_name_mios_field,
    ),
    (
        "docs: the guide sets up both workspaces",
        the_guide_names_both_workspaces_and_the_tools,
    ),
];

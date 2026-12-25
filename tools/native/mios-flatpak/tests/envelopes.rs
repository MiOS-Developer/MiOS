// AI-hint: The program and the shell script it replaces answer the same bytes and exit code, with a stand-in flatpak.
// AI-related: tools/native/mios-flatpak/src/main.rs, usr/libexec/mios/mios-flatpak
use std::{env, fs, os::unix::fs::PermissionsExt, path::Path, process::Command};

const FLATPAK: &str = r#"#!/bin/bash
case "$1" in
  search)
    case "$*" in
      *spotify*) printf 'com.spotify.Client\tSpotify\tMusic "quoted" \xc3\xa9\t1.2\tstable\tflathub\nApplication\tx\tx\tx\tx\tx\n' ;;
      *) printf 'org.a.One\tFoo\td\t1\tstable\tflathub\norg.b.Two\tFoo Bar\td\t2\tstable\tflathub\n' ;;
    esac ;;
  remote-info) [ "$3" = com.spotify.Client ] ;;
  *) echo "ran $*"; echo "err \"x\"\\ $1" >&2; [[ "$*" != *fail* ]] || exit 3 ;;
esac
"#;

#[test]
fn the_program_answers_as_the_script_does() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("flatpak-stand-in");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("flatpak"), FLATPAK).unwrap();
    fs::set_permissions(dir.join("flatpak"), fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!("{}:{}", dir.display(), env::var("PATH").unwrap());
    let native = env!("CARGO_BIN_EXE_mios-flatpak");
    let script = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../usr/libexec/mios/mios-flatpak"
    );
    let answer = |program: &str, before: &[&str], args: &[&str], path: &str| {
        let mut run = Command::new(program);
        run.args(before)
            .args(args)
            .env("PATH", path)
            .env("MIOS_FLATPAK_DEFAULT_SCOPE", "user");
        run.env("MIOS_FLATPAK_NATIVE", "/nonexistent")
            .env("MIOS_FLATPAK_SSOT", "/nonexistent");
        let done = run.output().unwrap();
        (
            done.status.code().unwrap(),
            String::from_utf8(done.stdout).unwrap(),
        )
    };
    for (line, code, part) in [
        (
            "search spotify -n 3",
            0,
            r#""count": 1, "results": [{"Application": "com.spotify.Client""#,
        ),
        ("list", 0, r#""stdout": "ran list "#),
        (
            "show com.spotify.Client",
            0,
            r#""stderr": "err \"x\"\\ info""#,
        ),
        ("remotes", 0, "ran remotes"),
        ("install com.spotify.Client user", 0, "ran install --user"),
        ("install spotify --user", 0, r#""id": "com.spotify.Client""#),
        (
            "install foo_bar --user",
            1,
            r#""did_you_mean": [{"id": "org.a.One""#,
        ),
        ("upgrade com.spotify.Client --user", 0, "ran update --user"),
        ("uninstall fail --user", 0, r#""ok": false"#),
        ("search", 2, "query required"),
        ("install", 2, "id required"),
        ("bogus", 64, "unknown subcommand"),
    ] {
        // `foo_bar` stands for the two words a person types.
        let args: Vec<String> = line.split(' ').map(|word| word.replace('_', " ")).collect();
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let got = answer(native, &[], &args, &path);
        assert_eq!(got, answer("bash", &[script], &args, &path), "{line}");
        assert!(got.0 == code && got.1.contains(part), "{line}: {got:?}");
    }
    let none = (
        1,
        "{\"ok\":false,\"verb\":\"list\",\"error\":\"flatpak not on PATH\"}\n".to_owned(),
    );
    assert_eq!(answer(native, &[], &["list"], "/nonexistent"), none);

    // A machine with the program installed answers with it, not with the script.
    let mut run = Command::new("bash");
    run.args([script, "list"])
        .env("PATH", &path)
        .env("MIOS_FLATPAK_NATIVE", dir.join("flatpak"));
    assert_eq!(run.output().unwrap().stdout, b"ran list\n");
}

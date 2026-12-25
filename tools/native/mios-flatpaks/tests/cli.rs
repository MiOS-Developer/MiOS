// AI-hint: Runs mios-flatpaks with a stand-in flatpak: the arguments it passes on, the exit code it returns and the requests it refuses.
// AI-related: src/main.rs, usr/libexec/mios/flatpaks-manage.sh
use std::{env, fs, os::unix::fs::PermissionsExt, path::Path, process::Command};

#[test]
fn list_and_search_pass_arguments_and_the_exit_code_on() {
    let bin = Path::new(env!("CARGO_TARGET_TMPDIR")).join("mios-flatpaks-bin");
    fs::create_dir_all(&bin).unwrap();
    let flatpak = bin.join("flatpak");
    fs::write(
        &flatpak,
        "#!/bin/sh\nprintf '%s|' \"$@\"\nexit ${FAIL:-0}\n",
    )
    .unwrap();
    fs::set_permissions(&flatpak, fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!("{}:{}", bin.display(), env::var("PATH").unwrap());
    let run = |args: &[&str], fail: &str| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_mios-flatpaks"));
        let out = command
            .args(args)
            .env("PATH", &path)
            .env("FAIL", fail)
            .output()
            .unwrap();
        (
            out.status.code().unwrap(),
            String::from_utf8(out.stdout).unwrap(),
        )
    };
    let list = "list|--system|--app|--columns=application,version,branch,origin|";
    assert_eq!(run(&[], "0"), (0, list.into()));
    assert_eq!(run(&["ls", "--user"], "0"), (0, format!("{list}--user|")));
    assert_eq!(run(&["list"], "3"), (3, list.into()));
    assert_eq!(
        run(&["search", "firefox", "x y"], "0"),
        (0, "search|firefox|x y|".into())
    );
    for refused in ["add", "remove", "search", "bogus"] {
        assert_eq!(run(&[refused], "0"), (2, String::new()), "{refused}");
    }
}

#[test]
fn every_root_verb_and_its_other_names_reach_flatpak() {
    let bin = Path::new(env!("CARGO_TARGET_TMPDIR")).join("mios-flatpaks-root-bin");
    fs::create_dir_all(&bin).unwrap();
    let flatpak = bin.join("flatpak");
    let script = "#!/bin/sh\n[ $1 = remotes ] && echo extra && exit\necho \"$*\"\n";
    fs::write(&flatpak, script).unwrap();
    fs::set_permissions(&flatpak, fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!("{}:{}", bin.display(), env::var("PATH").unwrap());
    for (asked, passed) in [
        ("add extra a.b c.d", "install NI extra a.b c.d"),
        ("install r:q", "install NI r q"),
        ("remove flathub:a.b c.d", "uninstall NI a.b c.d"),
        ("uninstall a.b", "uninstall NI a.b"),
        ("rm a.b", "uninstall NI a.b"),
        ("update", "update NI"),
        ("upgrade --appstream", "update NI --appstream"),
    ] {
        // Root in its own user namespace, as these verbs ask for sudo otherwise.
        let out = Command::new("unshare")
            .args(["-Ur", env!("CARGO_BIN_EXE_mios-flatpaks")])
            .args(asked.split(' '))
            .env("PATH", &path)
            .output()
            .unwrap();
        let passed = passed.replace("NI", "--system --noninteractive --assumeyes");
        let told = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{asked}: {told}");
        assert_eq!(String::from_utf8(out.stdout).unwrap(), passed + "\n");
    }
}

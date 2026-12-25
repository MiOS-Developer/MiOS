// AI-hint: Runs mios-flatpak with a stand-in flatpak: an app installs by its ID, its name or a guessed ID, and an unclear name installs nothing.
// AI-related: src/main.rs, usr/libexec/mios/mios-flatpak
use std::{env, fs, os::unix::fs::PermissionsExt, path::Path, process::Command};

const FLATPAK: &str = r#"#!/bin/sh
for last; do :; done
case "$1:$last" in
    remote-info:com.spotify.Client) ;;
    remote-info:*) exit 1 ;;
    search:*[Ss]potify*) printf 'com.spotify.Client\tSpotify\ncom.example.Skin\tSpotify Skin\n' ;;
    search:*notes*) printf 'a.b.One\tNotes\na.b.Two\tNotes\n' ;;
    install:*) echo "Installing $last" ;;
esac
"#;

#[test]
fn a_clear_name_installs_one_app_and_an_unclear_one_nothing() {
    let bin = Path::new(env!("CARGO_TARGET_TMPDIR")).join("mios-flatpak-bin");
    fs::create_dir_all(&bin).unwrap();
    let flatpak = bin.join("flatpak");
    fs::write(&flatpak, FLATPAK).unwrap();
    fs::set_permissions(&flatpak, fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!("{}:{}", bin.display(), env::var("PATH").unwrap());
    for (name, offers) in [
        ("com.spotify.Client", None),
        ("Spotify", None),
        ("org.spotify.flatpak", None),
        ("notes", Some(2)),
        ("org.nothing.Here", Some(0)),
    ] {
        let mut command = Command::new(env!("CARGO_BIN_EXE_mios-flatpak"));
        let out = command
            .args(["install", name, "--user"])
            .env("PATH", &path)
            .output()
            .unwrap();
        let out = String::from_utf8(out.stdout).unwrap();
        assert_eq!(
            out.contains("Installing com.spotify.Client"),
            offers.is_none(),
            "{out}"
        );
        assert_eq!(
            out.contains("nothing was installed"),
            offers.is_some(),
            "{out}"
        );
        assert_eq!(
            out.matches("\"name\"").count(),
            offers.unwrap_or(0),
            "{out}"
        );
    }
    // The adapter keeps its pipes only if told to, and this program needs what the app prints.
    let adapter = bin.join("adapter");
    fs::write(&adapter, "#!/bin/sh\necho \"$1 $MIOS_KEEP_STDIO\"\n").unwrap();
    fs::set_permissions(&adapter, fs::Permissions::from_mode(0o755)).unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_mios-flatpak"));
    command
        .args(["run", "org.x.Y"])
        .env("PATH", &path)
        .env("MIOS_FLATPAK_RUN_BIN", &adapter);
    let out = String::from_utf8(command.output().unwrap().stdout).unwrap();
    assert!(out.contains("org.x.Y 1"), "{out}");
}

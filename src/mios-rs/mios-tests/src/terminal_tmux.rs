// AI-hint: Tests of the terminal and Tmux OS, as one table of cases.
// AI-related: src/mios-rs/mios-tests/src/support.rs, usr/libexec/mios/mios-ttyd-launch, usr/share/mios/mios.toml
use crate::support::*;

const CASES: &[Case] = &[(
    "a person's web terminal takes that person's socket and shell, never the owner's",
    || {
        let launcher = "usr/libexec/mios/mios-ttyd-launch";
        let dir = tree(&[launcher]);
        let bin = dir.path().join("usr/libexec/mios");
        stand_in(&bin, "ttyd", "#!/bin/sh\nprintf '%s\\n' \"$@\"\n");
        let of = |what: &str| {
            let out = run("id").args([what]).ok()?;
            Ok::<_, Box<dyn std::error::Error>>(out.trim().to_string())
        };
        let (user, group) = (of("-un")?, of("-gn")?);
        let person = |key| {
            let value = setting(&["desktop", "portal", "person", key]);
            value.as_str().unwrap()
        };
        let open = |socket: &str, shell: &str| {
            // The settings hold an owner's socket too; a person's terminal must not fall back to it.
            let answers = format!(
                "#!/bin/sh\ncase \"$1 $2\" in\n\
                 'desktop.portal.person terminal_socket') echo '{socket}' ;;\n\
                 'desktop.portal.person shell') echo '{shell}' ;;\n\
                 'ttyd socket') echo /run/owner.sock ;;\nesac\n"
            );
            stand_in(&bin, "mios-toml-get", &answers);
            let start = run("bash").args([bin.join(launcher.rsplit('/').next().unwrap())]);
            start
                .args(["bash"])
                .path_first(&bin)
                .env("MIOS_TTYD_PERSON", "1")
                .env("MIOS_TTYD_SOCKET", "/run/owner.sock")
                .env("MIOS_TTYD_BASH_SHELL", "/bin/owner-shell")
        };
        let shipped = person("terminal_socket");
        for (shell, wanted) in [
            (person("shell"), person("shell")),
            ("/bin/zsh -i", "/bin/zsh -i"),
            ("", "/bin/bash -l"),
        ] {
            let said = open(shipped, shell).ok()?;
            let words: Vec<&str> = said.lines().collect();
            let socket = shipped
                .replace("{user}", &user)
                .replace("{variant}", "bash");
            let owner = format!("{user}:{group}");
            assert_eq!(words[..4], ["-i", &socket, "-U", &owner], "{said}");
            assert!(words.join(" ").ends_with(&format!(" {wanted}")), "{said}");
            lacks(&said, &["owner.sock", "owner-shell"])?;
        }
        for socket in ["", "run/{user}/{variant}.sock"] {
            let done = open(socket, "/bin/bash").done()?;
            assert_eq!((done.code, done.out.as_str()), (2, ""), "{socket}");
            has(
                &done.err,
                &["absolute [desktop.portal.person].terminal_socket"],
            )?;
        }
        Ok(())
    },
)];
#[test]
fn terminal_tmux() {
    table(CASES);
}

// AI-hint: Runs the Lua mios-inputd sends to Hyprland (who owns the pad, capture, release, VM escape) in a real Lua against a mock window.
// AI-related: tools/native/mios-inputd/src/runtime.rs, tools/native/mios-inputd/src/vm.rs, usr/share/mios/hyprland/hyprland.lua
use crate::{lacks, Host};
use serde_json::Value;
use std::{
    io::{Read, Write},
    os::unix::net::UnixListener,
    process::{Command, Stdio},
    thread,
};

const LUA: &str = "/usr/bin/lua";
const REFRESH: &str = "{refresh=function() table.insert(D,'refresh keyboard') end}";

fn lua(script: &str) -> String {
    let mut child = Command::new(LUA)
        .arg("-")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut to = child.stdin.take().unwrap();
    to.write_all(script.as_bytes()).unwrap();
    drop(to);
    let out = child.wait_with_output().unwrap();
    String::from_utf8([out.stdout, out.stderr].concat()).unwrap()
}

/// Runs the body with this active window: its answer, then what it dispatched.
fn ask(body: &str, window: &str, policy: &str) -> (String, Vec<String>) {
    let shown = lua(&format!(
        "D={{}}
local W={{address='0xabc',pid=4,{window}}}
hl={{get_active_window=function() return W end,get_windows=function() return {{W}} end,
 dispatch=function(x) table.insert(D,x) end,
 dsp={{window={{tag=function(t) return 'tag '..t.tag end,fullscreen=function(t) return 'fullscreen '..t.action end}}}}}}
MIOS_INPUT_POLICY={policy}
local ok,msg=pcall(function()
{body}
end)
print(msg)
for _,d in ipairs(D) do print('did '..d) end"
    ));
    let answer = shown
        .lines()
        .find(|l| !l.starts_with("MIOS_INPUT_WINDOW_PID"));
    let did = shown.lines().filter_map(|l| l.strip_prefix("did "));
    (answer.unwrap().into(), did.map(str::to_owned).collect())
}

#[test]
fn capture_and_release_tag_the_window_and_undo_only_their_own_fullscreen() {
    if lacks(LUA) {
        return;
    }
    let host = Host::shipped();
    let transaction = |mode: &str| {
        let argv = host.argv(&format!("input:window {mode}"));
        argv[2].as_str().unwrap().to_owned()
    };
    let ours =
        "class='steam_app_570',fullscreen=2,tags={'mios-input-captured','mios-input-fullscreen'}";
    let theirs = "class='org.any.Flatpak',fullscreen=2,tags={'mios-input-captured'}";
    let windowed = "class='looking-glass-client',fullscreen=0,tags={'mios-input-released'}";
    #[rustfmt::skip]
    let rows: [(&str, &str, &[&str]); 5] = [
        ("off", ours, &["tag -mios-input-captured", "tag +mios-input-released", "tag -mios-input-fullscreen", "fullscreen unset"]),
        ("off", theirs, &["tag -mios-input-captured", "tag +mios-input-released"]),
        ("fullscreen", windowed, &["tag -mios-input-released", "tag +mios-input-captured", "tag +mios-input-fullscreen", "fullscreen set"]),
        ("fullscreen", theirs, &[]),
        ("on", windowed, &["tag -mios-input-released", "tag +mios-input-captured"]),
    ];
    for (mode, window, wanted) in rows {
        let (said, did) = ask(&transaction(mode), window, "nil");
        assert!(said.starts_with("MIOS_INPUT_WINDOW_OK:0xabc "), "{said}");
        assert_eq!(did, wanted, "{mode} {window}");
    }
    // The answer names the window's class, which the notice shows.
    let (said, _) = ask(&transaction("off"), ours, "nil");
    assert_eq!(said, "MIOS_INPUT_WINDOW_OK:0xabc steam_app_570");
    // Host Super chords follow the new owner at once.
    for (mode, window) in [("on", windowed), ("off", theirs)] {
        let (_, did) = ask(&transaction(mode), window, REFRESH);
        assert_eq!(did.last().unwrap(), "refresh keyboard");
    }
    // The focus moved in between: nothing changes.
    let moved = transaction("on").replace("local EXPECT=\"\"", "local EXPECT=\"0xdef\"");
    assert_ne!(moved, transaction("on"));
    let (said, did) = ask(&moved, windowed, REFRESH);
    assert!(said.contains("MIOS_INPUT_WINDOW_FAIL"), "{said}");
    assert!(did.is_empty(), "{did:?}");
}

#[test]
fn a_window_owns_the_pad_only_when_told_to() {
    if lacks(LUA) {
        return;
    }
    let query = |layer: &str| {
        let answer = Host::with(layer).json(&["context", "--lua"]);
        answer["lua"].as_str().unwrap().to_owned()
    };
    let (shipped, opted) = (
        query(""),
        query("[keybindings.global.controller]\ncapture_fullscreen = true\n"),
    );
    let room =
        format!("hl.plugin={{hypr3d={{input_owner=function() return 0xabc end}}}}\n{shipped}");
    let state = |body: &str, window: &str, policy: &str| {
        let (said, _) = ask(body, window, policy);
        let state = said.split_once("MIOS_INPUT_CONTEXT:").unwrap().1;
        let state: Value = serde_json::from_str(state).unwrap();
        (state["captured"] == true, state["released"] == true)
    };
    for class in [
        "steam_app_570",
        "looking-glass-client",
        "org.any.Flatpak",
        "Alacritty",
    ] {
        // Tags, then (captured, released) as shipped, and captured with capture_fullscreen on.
        for (tags, wanted, with_fullscreen) in [
            ("", (false, false), true),
            ("'mios-input-captured*'", (true, false), true),
            (
                "'mios-input-captured*','mios-input-released*'",
                (false, true),
                false,
            ),
            ("'mios-input-released*'", (false, true), false),
        ] {
            let window = format!("class='{class}',fullscreen=2,tags={{{tags}}}");
            assert_eq!(state(&shipped, &window, "nil"), wanted, "{window}");
            assert_eq!(state(&opted, &window, "nil").0, with_fullscreen, "{window}");
        }
    }
    // The room's own window owns the pad until it is released.
    assert!(state(&room, "class='x',fullscreen=2,tags={}", "nil").0);
    assert!(
        !state(
            &room,
            "class='x',fullscreen=2,tags={'mios-input-released*'}",
            "nil"
        )
        .0
    );
    // Hyprland's generated policy has the last word.
    let policy = "{captured=function(w) return true end}";
    assert!(state(&shipped, "class='x',fullscreen=0,tags={}", policy).0);
}

#[test]
fn the_vm_escape_goes_only_to_the_vm_that_still_has_the_focus() {
    if lacks(LUA) {
        return;
    }
    for (focused, reaches) in [("0xabc", true), ("0xdef", false)] {
        let host = Host::shipped().env("HYPRLAND_INSTANCE_SIGNATURE", "vm");
        let folder = host.run_dir().join("hypr/vm");
        std::fs::create_dir_all(&folder).unwrap();
        let listener = UnixListener::bind(folder.join(".socket.sock")).unwrap();
        thread::spawn(move || {
            for turn in 0..2 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut asked = [0; 65536];
                let n = stream.read(&mut asked).unwrap();
                let asked = String::from_utf8_lossy(&asked[..n]).into_owned();
                let answer = if turn == 0 {
                    assert_eq!(asked, "j/activewindow");
                    r#"{"address":"0xabc","pid":42,"class":"looking-glass-client"}"#.into()
                } else {
                    lua(&format!(
                        "hl={{get_active_window=function() return {{address='{focused}',pid=42,class='looking-glass-client'}} end,
dsp={{send_shortcut=function(t) assert(t.key=='Scroll_Lock' and t.window=='address:0xabc'); return t end}},
dispatch=function(t) io.write('DISPATCHED\\n') end}}
{}",
                        asked.strip_prefix("/eval ").unwrap()
                    ))
                };
                stream.write_all(answer.as_bytes()).unwrap();
            }
        });
        let out = host.run(&["vm-action", "vm-capture-toggle"], "");
        let said = String::from_utf8([out.stdout, out.stderr].concat()).unwrap();
        assert_eq!(out.status.success(), reaches, "{said}");
        if reaches {
            let sent: Value = serde_json::from_str(&said).unwrap();
            assert_eq!(sent["native_command_sent"], true);
            assert_eq!(sent["client_capture_state"], "unknown");
        } else {
            assert!(said.contains("VM focus changed; no input sent"), "{said}");
            assert!(!said.contains("DISPATCHED"), "{said}");
        }
    }
}

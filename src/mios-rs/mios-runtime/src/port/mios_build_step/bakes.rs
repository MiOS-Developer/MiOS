// AI-hint: Build steps for Hyprland, Portal, wayvnc, models, the kernel image, removing the compilers.
// AI-related: src/mios-rs/mios-runtime/src/port/mios_build_step.rs, automation/65-bake-hyprland.sh, automation/70-bake-wayvnc-upstream.sh
use super::Step;
use crate::support::{write_changed, Json, Outcome};
use std::{
    collections::BTreeMap,
    fs::{self, File, Permissions},
    io::Read,
    os::unix::fs::PermissionsExt,
    path::Path,
};

pub const STEPS: &[Step] = &[
    ("write-files", |args| {
        ended("write-files", write_files(args))
    }),
    ("write-json", |args| ended("write-json", write_json(args))),
    ("native-executable", |args| {
        ended("native-executable", native_executable(args))
    }),
];

fn ended(step: &str, result: Outcome<()>) -> i32 {
    match result {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("{step}: {e}");
            1
        }
    }
}

/// `write-files ROOT`: writes the files a JSON object of path and text on stdin holds, none when one is not text.
fn write_files(args: &[String]) -> Outcome<()> {
    let [root] = args else {
        return Err("usage: write-files ROOT < JSON".into());
    };
    let files: BTreeMap<String, String> = serde_json::from_reader(std::io::stdin())?;
    for (name, text) in files {
        let path = Path::new(root).join(name);
        let folder = path.parent().ok_or("a file needs a name")?;
        fs::create_dir_all(folder)
            .and_then(|()| fs::write(&path, text))
            .map_err(|e| format!("{}: {e}", path.display()))?;
    }
    Ok(())
}

/// `write-json FILE KEY=TEXT...`: an object with these texts, `a.b=` inside a table a. A reader sees all of it or none.
fn write_json(args: &[String]) -> Outcome<()> {
    let (file, pairs) = args
        .split_first()
        .ok_or("usage: write-json FILE KEY=TEXT...")?;
    let mut object = serde_json::json!({});
    for pair in pairs {
        let (key, value) = pair
            .split_once('=')
            .ok_or_else(|| format!("{pair}: not KEY=TEXT"))?;
        let mut table = &mut object;
        for part in key.split('.') {
            if !table.is_object() && !table.is_null() {
                return Err(format!("{key}: a text already stands above it").into());
            }
            table = &mut table[part];
        }
        *table = value.into();
    }
    let text = serde_json::from_value::<Json>(object)?.pretty(2, false, true) + "\n";
    write_changed(file.as_ref(), &text)?;
    Ok(fs::set_permissions(file, Permissions::from_mode(0o644))?)
}

/// `native-executable FILE`: fails unless FILE is an ELF program of this program's word size, byte order and machine.
fn native_executable(args: &[String]) -> Outcome<()> {
    let [file] = args else {
        return Err("usage: native-executable FILE".into());
    };
    let kind = |path: &Path| -> Outcome<([u8; 2], [u8; 2])> {
        let mut head = [0; 64];
        File::open(path)?.read_exact(&mut head)?;
        let order = if head[5] == 1 {
            u16::from_le_bytes
        } else {
            u16::from_be_bytes
        };
        let program = matches!(order([head[16], head[17]]), 2 | 3);
        let elf = head.starts_with(b"\x7fELF") && head[6] == 1;
        if !elf || !program || ![1, 2].contains(&head[4]) || ![1, 2].contains(&head[5]) {
            return Err("not an ELF program".into());
        }
        Ok(([head[4], head[5]], [head[18], head[19]]))
    };
    let wanted = kind(&std::env::current_exe()?)?;
    match kind(file.as_ref()) {
        Ok(found) if found == wanted => Ok(()),
        Ok(_) => Err(format!("{file}: built for another machine").into()),
        Err(e) => Err(format!("{file}: {e}").into()),
    }
}

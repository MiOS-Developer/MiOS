// AI-hint: The one WSL exporter: turns an exported root file system tar into mios.wsl (a gzip tar) with /etc/wsl-distribution.conf made from [wsl2.distribution], and checks an archive (no kernel, no resolv.conf, [oobe] present).
// AI-related: usr/share/mios/mios.toml [wsl2.distribution], usr/libexec/mios/wsl-setup
use crate::support::{at, config, Outcome};
use flate2::{read::MultiGzDecoder, write::GzEncoder, Compression};
use regex::Regex;
use std::{
    fs::{self, File},
    io::{self, BufReader, BufWriter, Read},
};
use tar::{Archive, Builder, EntryType, Header};

pub const TOOLS: &[crate::Tool] = &[("mios-wsl-export", main)];

const USAGE: &str =
    "usage: mios-wsl-export export ROOTFS.tar OUT.wsl [--toml F] | gate ARCHIVE [--toml F]";
const CONF: &str = "etc/wsl-distribution.conf";

/// [wsl2.distribution]: the text of its settings file, and the names an archive must not hold.
struct Contract {
    conf: String,
    forbidden: Regex,
}

fn contract(settings: &toml::Value) -> Outcome<Contract> {
    let get = |key: &str| {
        let key = format!("wsl2.distribution.{key}");
        at(settings, &key).ok_or(format!("mios.toml has no {key}"))
    };
    let mut conf =
        "# Rendered from [wsl2.distribution] in mios.toml by mios-wsl-export.\n".to_owned();
    for (table, keys) in [
        (
            "oobe",
            &[
                ("command", "command"),
                ("defaultUid", "defaultUid"),
                ("defaultName", "defaultName"),
            ][..],
        ),
        ("shortcut", &[("enabled", "enabled"), ("icon", "icon")]),
        (
            "windowsterminal",
            &[
                ("enabled", "enabled"),
                ("ProfileTemplate", "profileTemplate"),
            ],
        ),
    ] {
        conf += &format!("[{table}]\n");
        for (name, key) in keys {
            let value = get(&format!("{table}.{key}"))?;
            let value = value
                .as_str()
                .map_or(value.to_string(), |text| format!("\"{text}\""));
            conf += &format!("{name} = {value}\n");
        }
        conf += "\n";
    }
    conf.pop();
    let globs = get("forbidden_paths")?
        .as_array()
        .ok_or("forbidden_paths is no list")?;
    let globs: Option<Vec<_>> = globs.iter().map(|glob| glob.as_str()).collect();
    let globs = globs
        .filter(|globs| !globs.is_empty())
        .ok_or("forbidden_paths names nothing")?;
    let globs = globs
        .iter()
        .map(|glob| regex::escape(glob).replace(r"\*", ".*").replace(r"\?", "."));
    let forbidden = Regex::new(&format!(
        "(?s)^(?:{})$",
        globs.collect::<Vec<_>>().join("|")
    ))?;
    Ok(Contract { conf, forbidden })
}

fn plain(name: &str) -> &str {
    let mut name = name.trim_end_matches('/');
    while let Some(rest) = name.strip_prefix("./").or(name.strip_prefix('/')) {
        name = rest;
    }
    name
}

/// The path one extended header gives the entry after it.
fn long_path(kind: EntryType, data: &[u8]) -> Outcome<Option<String>> {
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
    if kind.is_gnu_longname() {
        let end = data
            .iter()
            .position(|&byte| byte == 0)
            .unwrap_or(data.len());
        return Ok(Some(text(&data[..end])));
    }
    let mut found = None;
    if kind.is_pax_local_extensions() {
        for row in tar::PaxExtensions::new(data) {
            let row = row?;
            if row.key_bytes() == b"path" {
                found = Some(text(row.value_bytes()));
            }
        }
    }
    Ok(found)
}

/// Copies every entry byte for byte, with the file rights and security labels in its extended headers.
fn export(from: impl Read, to: impl io::Write, contract: &Contract) -> Outcome<()> {
    let mut new = Builder::new(GzEncoder::new(to, Compression::best()));
    let mut old = Archive::new(from);
    let (mut waiting, mut name) = (Vec::new(), None);
    for entry in old.entries()?.raw(true) {
        let mut entry = entry?;
        let (header, kind) = (entry.header().clone(), entry.header().entry_type());
        if kind.is_gnu_longname() || kind.is_gnu_longlink() || kind.is_pax_local_extensions() {
            let mut data = Vec::new();
            entry.read_to_end(&mut data)?;
            name = long_path(kind, &data)?.or(name);
            waiting.push((header, data));
            continue;
        }
        if kind.is_gnu_sparse() {
            return Err("the tar holds a sparse file; export it without them".into());
        }
        let path = name
            .take()
            .unwrap_or(String::from_utf8_lossy(&header.path_bytes()).into_owned());
        let (path, waiting) = (plain(&path), std::mem::take(&mut waiting));
        if path == CONF || contract.forbidden.is_match(path) {
            continue;
        }
        for (header, data) in waiting {
            new.append(&header, &data[..])?;
        }
        new.append(&header, &mut entry)?;
    }
    let mut header = Header::new_ustar();
    header.set_size(contract.conf.len() as u64);
    header.set_mode(0o644);
    new.append_data(&mut header, CONF, contract.conf.as_bytes())?;
    io::Write::flush(&mut new.into_inner()?.finish()?)?;
    Ok(())
}

/// What is wrong with an archive.
fn problems(mut archive: impl Read, contract: &Contract) -> Outcome<Vec<String>> {
    let mut magic = Vec::new();
    archive.by_ref().take(2).read_to_end(&mut magic)?;
    if magic != b"\x1f\x8b" {
        return Ok(vec!["not a gzip tar".into()]);
    }
    let mut wrong = Vec::new();
    let mut conf = None;
    let mut tar = Archive::new(MultiGzDecoder::new(io::Cursor::new(magic).chain(archive)));
    for entry in tar.entries()? {
        let mut entry = entry?;
        let path = String::from_utf8_lossy(&entry.path_bytes()).into_owned();
        let path = plain(&path);
        if contract.forbidden.is_match(path) {
            wrong.push(format!(
                "forbidden path in archive: {path} (kernel or resolv.conf)"
            ));
        }
        if path == CONF {
            let mut text = String::new();
            entry.read_to_string(&mut text)?;
            conf = Some(text);
        }
    }
    match conf {
        None => wrong.push(format!("missing {CONF} (no [oobe])")),
        Some(text) if !text.contains("[oobe]") => wrong.push(format!("{CONF} lacks [oobe]")),
        Some(_) => {}
    }
    Ok(wrong)
}

fn work(args: &[String]) -> Outcome<i32> {
    let mut args: Vec<&str> = args.iter().map(String::as_str).collect();
    let mut file = None;
    if let Some(index) = args.iter().position(|arg| *arg == "--toml") {
        file = Some(*args.get(index + 1).ok_or("--toml needs a file")?);
        args.drain(index..index + 2);
    }
    let contract = || match file {
        Some(path) => contract(&fs::read_to_string(path)?.parse::<toml::Table>()?.into()),
        None => contract(&config()?),
    };
    match args[..] {
        ["export", rootfs, out] => {
            let (contract, from) = (contract()?, BufReader::new(File::open(rootfs)?));
            let to = BufWriter::new(File::create(out)?);
            // Half an archive looks like a whole one to whoever finds it.
            export(from, to, &contract).inspect_err(|_| drop(fs::remove_file(out)))?;
            Ok(0)
        }
        ["gate", archive] => {
            let contract = contract()?;
            let wrong = problems(BufReader::new(File::open(archive)?), &contract)?;
            for problem in &wrong {
                eprintln!("FAIL {problem}");
            }
            println!("{}", if wrong.is_empty() { "PASS" } else { "FAILED" });
            Ok(i32::from(!wrong.is_empty()))
        }
        ["-h" | "--help"] => {
            println!("{USAGE}");
            Ok(0)
        }
        _ => {
            eprintln!("{USAGE}");
            Ok(2)
        }
    }
}

fn main(args: &[String]) -> i32 {
    work(args).unwrap_or_else(|error| {
        eprintln!("mios-wsl-export: {error}");
        1
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shipped() -> Contract {
        let file = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../usr/share/mios/mios.toml"
        );
        let settings: toml::Table = fs::read_to_string(file).unwrap().parse().unwrap();
        let archive = &settings["wsl2"]["distribution"]["archive"];
        assert_eq!(archive.as_str(), Some("mios.wsl"));
        contract(&settings.into()).unwrap()
    }
    fn tarred(files: &[(&str, &str)]) -> Vec<u8> {
        let mut tar = Builder::new(Vec::new());
        for (name, text) in files {
            let mut header = Header::new_gnu();
            header.set_size(text.len() as u64);
            header.set_mode(0o4755);
            let label = [("SCHILY.xattr.security.selinux", text.as_bytes())];
            tar.append_pax_extensions(label).unwrap();
            tar.append_data(&mut header, name, text.as_bytes()).unwrap();
        }
        tar.into_inner().unwrap()
    }
    fn zipped(tar: &[u8]) -> Vec<u8> {
        let mut zip = GzEncoder::new(Vec::new(), Compression::fast());
        io::Write::write_all(&mut zip, tar).unwrap();
        zip.finish().unwrap()
    }

    #[test]
    fn an_export_loses_only_what_wsl_must_not_have() {
        let contract = shipped();
        let deep = format!("usr/{}/kept", "long/".repeat(40));
        let modules = format!("usr/lib/modules/{}/vmlinuz", "6".repeat(150));
        let rootfs = tarred(&[
            ("etc/os-release", "x"),
            (&modules, "kernel"),
            (&deep, "deep"),
            ("./etc/resolv.conf", "n"),
            ("boot/vmlinuz-6.1", "k"),
            ("etc/wsl-distribution.conf", "old"),
            (".hidden", "h"),
        ]);
        let mut out = Vec::new();
        export(&rootfs[..], &mut out, &contract).unwrap();
        assert_eq!(problems(&out[..], &contract).unwrap(), [""; 0]);
        let mut found = Vec::new();
        for entry in Archive::new(MultiGzDecoder::new(&out[..]))
            .entries()
            .unwrap()
        {
            let mut entry = entry.unwrap();
            let name = entry.path().unwrap().display().to_string();
            let mode = entry.header().mode().unwrap();
            let label = entry.pax_extensions().unwrap().and_then(|rows| {
                let rows = rows.map(Result::unwrap);
                let mut labels = rows.filter(|row| row.key_bytes().ends_with(b"selinux"));
                labels.next().map(|row| row.value().unwrap().to_owned())
            });
            let mut text = String::new();
            entry.read_to_string(&mut text).unwrap();
            found.push((name, mode, label, text));
        }
        let kept = |name: &str, text: &str| {
            (
                name.to_owned(),
                0o4755,
                Some(text.to_owned()),
                text.to_owned(),
            )
        };
        assert_eq!(
            found,
            [
                kept("etc/os-release", "x"),
                kept(&deep, "deep"),
                kept(".hidden", "h"),
                (CONF.into(), 0o644, None, contract.conf.clone())
            ]
        );
        let setup = "[oobe]\ncommand = \"/usr/libexec/mios/wsl-setup\"\ndefaultUid = 1000\ndefaultName = \"MiOS\"\n\n[shortcut]\nenabled = true\n";
        assert!(contract.conf.contains(setup), "{}", contract.conf);
        assert!(contract
            .conf
            .ends_with("\nProfileTemplate = \"/usr/share/mios/wsl/terminal-profile.json\"\n"));
    }

    #[test]
    fn the_gate_refuses_a_bad_archive() {
        let contract = shipped();
        let fine = (CONF, "[oobe]\n");
        for (files, problem) in [
            (&[fine][..], None),
            (&[fine, ("etc/resolv.conf", "n")], Some("etc/resolv.conf")),
            (
                &[fine, ("./boot/vmlinuz-6.1", "k")],
                Some("boot/vmlinuz-6.1"),
            ),
            (
                &[fine, ("usr/lib/modules/6.1/vmlinuz", "k")],
                Some("modules/6.1"),
            ),
            (&[(CONF, "[shortcut]\n")], Some("lacks [oobe]")),
            (&[("etc/os-release", "x")], Some("no [oobe]")),
        ] {
            let found = problems(&zipped(&tarred(files))[..], &contract).unwrap();
            assert_eq!(found.len(), usize::from(problem.is_some()), "{found:?}");
            assert!(
                problem.is_none_or(|text| found[0].contains(text)),
                "{found:?}"
            );
        }
        let plain = problems(&tarred(&[fine])[..], &contract).unwrap();
        assert_eq!(plain, ["not a gzip tar"]);
    }
}

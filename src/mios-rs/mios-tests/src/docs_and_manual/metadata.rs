// AI-hint: Tests of the AI header catalog (its Python and Rust readers must agree), the decision records, the roadmap's unit count and the produced manual.
// AI-related: usr/libexec/mios/mios-ai-metadata.py, tools/native/mios-gen/src/ai_metadata.rs, usr/lib/mios/mios_comments.py, usr/share/doc/mios/adr/, ROADMAP.md
use crate::support::*;
use regex::Regex;
use serde_json::{json, Value};
use std::{fs, os::unix::fs::symlink, path::Path};

const PYTHON: &str = "usr/libexec/mios/mios-ai-metadata.py";
const COMMENTS: &str = "usr/lib/mios/mios_comments.py";
const CATALOG: &str = "usr/share/mios/ai/v1/metadata.json";
type Reader = fn() -> Run;
const READERS: [Reader; 2] = [
    || script(&repo().join(PYTHON)),
    || native("mios-gen").args(["ai-metadata"]),
];
type Text = Result<String, Box<dyn std::error::Error>>;

fn script(path: &Path) -> Run {
    run("python3")
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .args([path])
}

fn export(reader: Run, root: &Path) -> Text {
    let out = tempfile::tempdir()?;
    let file = out.path().join("catalog.json");
    let reader = reader.args([Path::new("--root"), root]);
    reader.args([Path::new("--export"), &file]).ok()?;
    Ok(fs::read_to_string(file)?)
}

/// The catalog both readers write, which must be the same to the byte.
fn both(root: &Path) -> Text {
    let [python, rust] = READERS.map(|reader| export(reader(), root));
    let (python, rust) = (python?, rust?);
    let differs = python.lines().zip(rust.lines()).find(|(a, b)| a != b);
    assert!(python == rust, "first difference: {differs:?}");
    Ok(rust)
}

fn paths(catalog: &str) -> Vec<String> {
    let catalog: Value = serde_json::from_str(catalog).unwrap();
    let entries = catalog["entries"].as_array().unwrap();
    let path = |entry: &Value| entry["path"].as_str().unwrap().to_owned();
    entries.iter().map(path).collect()
}

fn git(root: &Path, words: &str, input: &str) -> Text {
    let git = run("git").dir(root).args(words.split(' ')).input(input);
    Ok(git.ok()?.trim().to_owned())
}

/// A checkout of one source and one link, which is on disk as a plain file.
fn indexed() -> Result<(tempfile::TempDir, String), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    git(root, "init -q", "")?;
    write(&root.join("real.conf"), "# AI-hint: Source.\n");
    write(&root.join("alias.conf"), "# AI-hint: Not indexed.\n");
    git(root, "add real.conf", "")?;
    let id = git(root, "hash-object -w --stdin", "real.conf")?;
    let link = format!("update-index --add --cacheinfo 120000,{id},alias.conf");
    git(root, &link, "")?;
    Ok((dir, id))
}

/// Files without a Git index that hold every reading rule.
fn edge_cases() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let late = "\n".repeat(59) + "# AI-hint: on line 60\n# AI-related: line 61\n";
    let cut = "x".repeat(8180) + "\n# AI-hint: cut by the 8192-character limit\n";
    let files: &[(&str, &[u8])] = &[
        (
            "crlf.sh",
            b"#!/bin/sh\r\n# AI-hint: crlf header \r\n# AI-related: a,b\r\n",
        ),
        (
            "lonecr.py",
            b"# AI-hint: lone cr\r# AI-functions: f, g ,, h\r",
        ),
        ("bom.md", "\u{feff}<!-- AI-hint: bom first -->\n".as_bytes()),
        (
            "unicode.rs",
            "// AI-hint: café \u{1F600} \u{7f} tab\there\n// AI-doc: döc.md\n".as_bytes(),
        ),
        (
            "sep.ini",
            "; AI-hint: before \u{2028}; AI-related: after sep\n\x1c; AI-doc: fs-sep \x1c\n"
                .as_bytes(),
        ),
        ("late.sh", late.as_bytes()),
        ("cut.cfg", cut.as_bytes()),
        (
            "bad-utf8.sql",
            b"-- AI-hint: invalid \xff\xfe bytes \xe2\x82 here\n",
        ),
        (".hidden.md", b"<!-- AI-hint: dotfile ext -->\n"),
        ("UPPER.QML", b"// ai-hint: case folded tag\n"),
        (
            "arrow.html",
            b"<!-- AI-hint: trailing arrow   -->   \n<!-- AI-related: x -->\n",
        ),
        ("target/skipped.rs", b"// AI-hint: in a skipped dir\n"),
        (".dotdir/skipped.rs", b"// AI-hint: in a dot dir\n"),
        (
            "first-wins.sh",
            b"# AI-hint: first\n# AI-hint: second\n# AI-related: \n# AI-related: r2\n",
        ),
    ];
    for (path, bytes) in files {
        let path = dir.path().join(path);
        write(&path, "");
        fs::write(path, bytes).unwrap();
    }
    for (link, to) in [
        ("link.sh", "crlf.sh"),
        ("dangling.sh", "nowhere.sh"),
        ("dirlink", "target"),
    ] {
        symlink(to, dir.path().join(link)).unwrap();
    }
    dir
}

const HEADERS: &[Case] = &[
    ("both readers agree on this checkout", || {
        assert!(paths(&both(repo())?).len() > 1000);
        Ok(())
    }),
    ("both readers agree on every reading rule", || {
        let dir = edge_cases();
        let catalog = both(dir.path())?;
        has(&catalog, &[r#""path": "late.sh""#])?;
        lacks(
            &catalog,
            &["line 61", "8192-character", "skipped dir", "dot dir"],
        )?;

        // A reader that goes one line too far must not pass for the same.
        let copy = tree(&[PYTHON, COMMENTS]);
        let path = copy.path().join(PYTHON);
        assert_eq!(text(PYTHON).matches("[:60]").count(), 1);
        write(&path, &text(PYTHON).replace("[:60]", "[:61]"));
        let further = export(script(&path), dir.path())?;
        has(&further, &["line 61"])?;
        assert_ne!(further, catalog);
        Ok(())
    }),
    ("a header becomes an entry of the published schema", || {
        let files = [
            (
                "usr/lib/test.py",
                "#!/usr/bin/env python3\n# AI-hint: Test purpose.\n# AI-related: /etc/mios/foo.conf, mios-service\n# AI-functions: foo, Baz\n# AI-doc: manual/tests.md\n\ndef foo(): pass\n",
                json!({"path": "usr/lib/test.py", "hint": "Test purpose.", "related": ["/etc/mios/foo.conf", "mios-service"], "functions": ["foo", "Baz"], "doc": "manual/tests.md", "comment_style": "hash", "has_shebang": true}),
            ),
            (
                "docs/guide.md",
                "<!-- AI-hint: Guide for operators. -->\n<!-- AI-related: /usr/share/a.md -->\n# Title\n",
                json!({"path": "docs/guide.md", "hint": "Guide for operators.", "related": ["/usr/share/a.md"], "functions": [], "doc": null, "comment_style": "xml", "has_shebang": false}),
            ),
            (
                "src/schema.ts",
                "// AI-hint: Service schema.\n// AI-related: schema.ts\n// AI-functions: build, validate\n\nexport function build() {}\n",
                json!({"path": "src/schema.ts", "hint": "Service schema.", "related": ["schema.ts"], "functions": ["build", "validate"], "doc": null, "comment_style": "slash", "has_shebang": false}),
            ),
        ];
        let schema: Value =
            serde_json::from_str(text("usr/lib/mios/schemas/ai_metadata.schema.json"))?;
        let mut required: Vec<String> =
            serde_json::from_value(schema["schema"]["required"].clone())?;
        required.sort_unstable();
        for (path, content, entry) in &files {
            let dir = tempfile::tempdir()?;
            write(&dir.path().join(path), content);
            let catalog: Value = serde_json::from_str(&both(dir.path())?)?;
            assert_eq!(catalog["entries"], json!([entry]));
            let mut keys: Vec<_> = catalog["entries"][0].as_object().unwrap().keys().collect();
            keys.sort_unstable();
            assert!(keys.into_iter().eq(&required));
            for reader in READERS {
                // A GIT_DIR of the caller must not matter.
                let reader = reader().env("GIT_DIR", dir.path().join("none"));
                assert_eq!(paths(&export(reader, dir.path())?), [*path]);
            }
            let check = READERS[0]().args([Path::new("--check"), Path::new("--root"), dir.path()]);
            has(
                &check.ok()?,
                &["PASS: 1 entries verified against strict schema"],
            )?;
        }
        Ok(())
    }),
    ("only tracked sources count, and a link never does", || {
        let (dir, _) = indexed()?;
        let root = dir.path();
        let sources = || {
            let list = "import sys; sys.path.insert(0, 'usr/lib/mios'); import mios_comments as c; print(*(p for p, _ in c.iter_source_files(sys.argv[1])))";
            let python = run("python3").env("PYTHONDONTWRITEBYTECODE", "1");
            python.args([Path::new("-c"), Path::new(list), root]).ok()
        };
        let before = both(root)?;
        has(&before, &[r#""total_files_scanned": 2,"#])?;
        assert_eq!(paths(&before), ["real.conf"]);
        assert_eq!(sources()?.trim(), "real.conf");
        write(&root.join("untracked.conf"), "# AI-hint: Private.\n");
        assert_eq!(both(root)?, before);
        // A checkout with real links gives the same catalog.
        fs::remove_file(root.join("alias.conf"))?;
        symlink("real.conf", root.join("alias.conf"))?;
        assert_eq!(both(root)?, before);
        assert_eq!(sources()?.trim(), "real.conf");
        Ok(())
    }),
    ("an index that cannot be read is refused", || {
        let (dir, id) = indexed()?;
        let root = dir.path();
        // PATH without git; the interpreter and the launcher stay.
        let bin = tempfile::tempdir()?;
        for program in ["python3", "bash", "dirname"] {
            let found = run("sh")
                .args(["-c", &format!("command -v {program}")])
                .ok()?;
            symlink(found.trim(), bin.path().join(program))?;
        }
        let file = bin.path().join("catalog.json");
        for reader in READERS {
            let reader =
                || reader().args([Path::new("--root"), root, Path::new("--export"), &file]);
            reader().ok()?;
            fs::remove_file(&file)?;
            let without = reader().env("PATH", bin.path());
            without.refused("cannot read the tracked source index")?;
            assert!(!file.exists());
        }
        let zero = "0".repeat(40);
        let unmerged = format!("0 {zero}\talias.conf\0120000 {id} 1\talias.conf\0");
        git(root, "update-index -z --index-info", &unmerged)?;
        for reader in READERS {
            let reader = reader().args([Path::new("--root"), root, Path::new("--export"), &file]);
            reader.refused("unmerged source index entry: alias.conf")?;
            assert!(!file.exists());
        }
        Ok(())
    }),
    ("a stale catalog is refused and names what moved", || {
        for reader in READERS {
            let dir = tempfile::tempdir()?;
            let root = dir.path();
            let (source, catalog) = (root.join("usr/lib/a.sh"), root.join(CATALOG));
            git(root, "init -q", "")?;
            write(&source, "# AI-hint: old\n");
            git(root, "add usr/lib/a.sh", "")?;
            let fresh = export(reader(), root)?;
            write(&catalog, &fresh);
            let check = || reader().args([Path::new("--root"), root, Path::new("--check-fresh")]);
            has(&check().ok()?, &["PASS"])?;
            write(&catalog, &format!("{fresh}\n"));
            check().refused("formatting drift")?;
            write(&catalog, &fresh);
            write(&source, "# AI-hint: new\n");
            check().refused("entry usr/lib/a.sh: differs in hint")?;
            assert_eq!(fs::read_to_string(&catalog)?, fresh);
            git(root, "mv usr/lib/a.sh usr/lib/b.sh", "")?;
            let moved = check().refused(
                "entry usr/lib/b.sh: has an AI header but is missing from the tracked file",
            )?;
            has(&moved, &["entry usr/lib/a.sh: in the tracked file"])?;
        }
        Ok(())
    }),
];

/// Faithful and shipped units in the roadmap's metrics table.
fn unit_row(roadmap: &str) -> Option<(usize, usize)> {
    let row = Regex::new(r"Units reproducing from SSOT \| (\d+) faithful of (\d+) \|").unwrap();
    let row = row.captures(roadmap)?;
    Some((row[1].parse().unwrap(), row[2].parse().unwrap()))
}

const RECORDS: &[Case] = &[
    (
        "decisions about the resolver and drive M: stay on record",
        || {
            let resolver = "0032-compiled-resolver-continuation-and-rollback-contract.md";
            let record = text(&format!("usr/share/doc/mios/adr/{resolver}"));
            assert!(record.lines().any(|line| line == "status: accepted"));
            let parts = "alias-derivation.tsv figment proptest [migration] golden insta trycmd byte-identical";
            has(record, &parts.split(' ').collect::<Vec<_>>())?;
            has(text("ADR.md"), &[resolver])?;
            native("mios-gen").args(["adr-index", "--check"]).ok()?;
            for surface in ["shell", "powershell", "python", "install_env"] {
                let switch = format!("use_rust_resolver_{surface}");
                assert!(setting(&["migration", &switch]).is_bool(), "{switch}");
            }
            has(
                text("usr/share/mios/mios.toml"),
                &["Rollback contract (ADR-0032)"],
            )?;

            let drive = text("usr/share/doc/mios/adr/0005-sovereign-run-off-m-drive.md");
            assert!(Regex::new(r"M:\s+stays\s+NTFS")?.is_match(drive));
            has(drive, &["ReFS", "metadata"])?;
            lacks(drive, &["forgoes ReFS"])
        },
    ),
    ("the roadmap's unit count is the generator's", || {
        let mut counted = [0; 3];
        for scope in [&["--check"][..], &["--check", "--user"]] {
            let report = native("mios-unit-gen").args(scope).done()?.out;
            for (sum, kind) in counted
                .iter_mut()
                .zip(["faithful", "drifted", "undeclared"])
            {
                let count = Regex::new(&format!(r"(\d+)\s+{kind}"))?.captures(&report);
                *sum += count.ok_or(format!("no {kind} count: {report}"))?[1].parse::<usize>()?;
            }
        }
        let roadmap = text("ROADMAP.md");
        assert_eq!(unit_row(roadmap), Some((counted[0], counted.iter().sum())));
        let generated =
            Regex::new(r"(?s)<!-- ROADMAP_[A-Z]+_START -->.*?<!-- ROADMAP_[A-Z]+_END -->")?;
        let prose = generated.replace_all(roadmap, "");
        assert!(prose.len() < roadmap.len());
        let by_hand = Regex::new(r"\b\d+ of \d+ units\b")?.find(&prose);
        assert!(by_hand.is_none(), "{by_hand:?}");
        Ok(())
    }),
    ("a unit count typed into the roadmap is refused", || {
        let dir = tree(&files(
            r"^(ROADMAP\.md|usr/share/mios/mios\.toml|usr/share/doc/mios/adr/.*|usr/lib/systemd/.*)$",
        ));
        let root = dir.path();
        git(root, "init -q", "")?;
        git(root, "add -A", "")?;
        let index =
            || native("mios-gen").args([Path::new("roadmap-index"), Path::new("--root"), root]);
        index().ok()?;
        index().args(["--check"]).ok()?;
        let path = root.join("ROADMAP.md");
        let roadmap = fs::read_to_string(&path)?;
        let (faithful, shipped) = unit_row(&roadmap).ok_or("no unit row")?;
        assert!(faithful > 0 && faithful != 27);
        let (real, typed) = (
            format!("| {faithful} faithful of {shipped} |"),
            "| 27 faithful of 66 |",
        );
        write(&path, &roadmap.replace(&real, typed));
        index()
            .args(["--check"])
            .refused("ROADMAP.md index is stale")?;
        Ok(())
    }),
    (
        "the manual, its ledger and the derived sections are not empty",
        || {
            assert!(!files(r"^usr/share/doc/mios/manual/.*\.md$").is_empty());
            let ledger = text("usr/share/mios/reference/manual-corpus.tsv")
                .lines()
                .skip(1);
            let landed =
                ledger.filter(|row| row.split('\t').nth(10).is_some_and(|doc| !doc.is_empty()));
            assert!(landed.count() > 0);
            let units = text("usr/share/doc/mios/reference/units.md");
            let section = Regex::new(r"(?s)<!-- MIOS-GEN:units -->(.*?)<!-- /MIOS-GEN:units -->")?;
            let section = section.captures(units).ok_or("no derived unit table")?;
            has(&section[1], &["| `mios-"])?;
            // Whether they are also fresh is what the drift gates ask.
            for command in [&["landing", "--check"][..], &["coverage"]] {
                miosd("mios-manual").args(command).ok()?;
            }
            Ok(())
        },
    ),
];

#[test]
fn headers() {
    table(HEADERS);
}

#[test]
fn records() {
    table(RECORDS);
}

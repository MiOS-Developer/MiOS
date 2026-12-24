// AI-hint: Golden parity fixture for the retired generate-bake-plan.py oracle and native mios-bake-plan.
// AI-related: tools/native/mios-bake-plan/src/main.rs, usr/share/mios/mios.toml [build.bake]

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

fn python_golden() -> BTreeMap<String, Vec<u8>> {
    [
        (
            "01-sys.list".to_string(),
            include_bytes!("golden/01-sys.list").to_vec(),
        ),
        (
            "02-cuda.list".to_string(),
            include_bytes!("golden/02-cuda.list").to_vec(),
        ),
        (
            "03-heavy.list".to_string(),
            include_bytes!("golden/03-heavy.list").to_vec(),
        ),
        (
            "04-extra.list".to_string(),
            include_bytes!("golden/04-extra.list").to_vec(),
        ),
        (
            "firstboot.list".to_string(),
            include_bytes!("golden/firstboot.list").to_vec(),
        ),
    ]
    .into_iter()
    .collect()
}

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let root = loop {
            let candidate = std::env::temp_dir().join(format!(
                "mios-bake-parity-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            match fs::create_dir(&candidate) {
                Ok(()) => break candidate,
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => panic!("create bake-plan parity fixture: {error}"),
            }
        };

        let ssot = root.join("usr/share/mios/mios.toml");
        fs::create_dir_all(ssot.parent().expect("SSOT has a parent"))
            .expect("create fixture SSOT directory");
        let repo = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..");
        fs::copy(repo.join("usr/share/mios/mios.toml"), &ssot).expect("copy committed mios.toml");
        let config: toml::Value = fs::read_to_string(&ssot)
            .expect("read fixture SSOT")
            .parse()
            .expect("parse fixture SSOT");
        let core = config["build"]["bake"]["core"]
            .as_array()
            .expect("committed [build.bake].core is a list");
        let quadlets = root.join("usr/share/containers/systemd");
        fs::create_dir_all(&quadlets).expect("create fixture Quadlet directory");
        for (index, image) in core.iter().filter_map(toml::Value::as_str).enumerate() {
            if image.starts_with("localhost/") {
                continue;
            }
            fs::write(
                quadlets.join(format!("parity-{index:03}.container")),
                format!("[Container]\nImage={image}\n"),
            )
            .expect("write fixture Quadlet for core image");
        }
        Self(root)
    }

    fn root(&self) -> &Path {
        &self.0
    }

    fn plan_dir(&self) -> PathBuf {
        self.root().join("plan.d")
    }

    fn remove_firstboot_tokens(&self) {
        let path = self.root().join("usr/share/mios/mios.toml");
        let mut config: toml::Value = fs::read_to_string(&path)
            .expect("read fixture SSOT")
            .parse()
            .expect("parse fixture SSOT");
        config["build"]["bake"]["firstboot_tokens"] = toml::Value::Array(Vec::new());
        fs::write(
            path,
            toml::to_string(&config).expect("serialize changed SSOT"),
        )
        .expect("write one-sided SSOT drift");
    }

    fn run_rust(&self) -> BTreeMap<String, Vec<u8>> {
        let plan_dir = self.plan_dir();
        let output = Command::new(env!("CARGO_BIN_EXE_mios-bake-plan"))
            .env("MIOS_ROOT", self.root())
            .env("MIOS_TOML", self.root().join("usr/share/mios/mios.toml"))
            .env("MIOS_PLAN_OUT", &plan_dir)
            .env("MIOS_SBOM_DIR", self.root().join("sbom"))
            .output()
            .expect("run native bake planner");
        assert!(
            output.status.success(),
            "native planner failed: {}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        plan_lists(&plan_dir)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).expect("remove bake-plan parity fixture");
    }
}

fn plan_lists(dir: &Path) -> BTreeMap<String, Vec<u8>> {
    fs::read_dir(dir)
        .expect("read generated plan directory")
        .map(|entry| {
            let path = entry.expect("read generated plan entry").path();
            (
                path.file_name()
                    .expect("plan entry has a name")
                    .to_string_lossy()
                    .into_owned(),
                fs::read(path).expect("read generated plan file"),
            )
        })
        .collect()
}

fn compare_to_python_golden(actual: &BTreeMap<String, Vec<u8>>) -> Result<(), String> {
    let expected = python_golden();
    if actual == &expected {
        return Ok(());
    }
    let names: Vec<_> = expected
        .keys()
        .chain(actual.keys())
        .filter(|name| expected.get(*name) != actual.get(*name))
        .cloned()
        .collect();
    Err(format!("bake-plan differs from Python golden: {names:?}"))
}

#[test]
fn rust_plan_matches_python_output_for_committed_build_bake() {
    let fixture = Fixture::new();
    let actual = fixture.run_rust();
    assert_eq!(
        compare_to_python_golden(&actual),
        Ok(()),
        "native plan must match generate-bake-plan.py's pinned output"
    );
}

#[test]
fn one_sided_build_bake_drift_fails_parity() {
    let fixture = Fixture::new();
    let baseline = fixture.run_rust();
    assert_eq!(compare_to_python_golden(&baseline), Ok(()));

    // The Python output remains the golden while only the Rust input changes.
    // Clearing the committed tokens moves firstboot images into group lists.
    fixture.remove_firstboot_tokens();
    let drifted = fixture.run_rust();
    assert_ne!(
        drifted, baseline,
        "the planted SSOT change must affect Rust"
    );
    assert!(
        compare_to_python_golden(&drifted)
            .unwrap_err()
            .contains("firstboot.list"),
        "a [build.bake] change on only the Rust side must fail golden parity"
    );
}

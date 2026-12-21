// AI-hint: Golden parity test harness for mios-bake-plan (task_2170 / task_000000023S1FPGWA9N9ARF7RX0). Pins byte/JSON output against a committed golden master and the real usr/share/mios/mios.toml [build.bake] contract, with two-sided negative controls for planted [build.bake] divergences.
// AI-related: tools/native/mios-bake-plan/src/main.rs, tools/native/mios-bake-plan/tests/golden/bake-plan-golden.json, usr/share/mios/mios.toml, automation/85-bake-plan.sh, automation/98-drift-checks.sh

use serde_json::{json, Value as Json};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};
use toml::Value;

const GOLDEN_JSON: &str = include_str!("golden/bake-plan-golden.json");

const FIXTURE_TOML: &str = r#"[versions]
ceph = "v21"

[ai.engine_policy]
primary = "llamacpp"

[build.quadlet_render]
max_depth = 2

[build.bake]
core = [
    "localhost/mios-sys",
    "localhost/mios-cuda",
    "localhost/mios-forge:latest",
    "localhost/mios-coderun-sandbox:latest",
    "ghcr.io/mostlygeek/llama-swap:cuda",
    "ghcr.io/mostlygeek/llama-swap:vulkan",
    "ghcr.io/open-webui/open-webui:main",
    "quay.io/ceph/ceph:v21",
    "docker.io/pgvector/pgvector:pg18",
    "docker.io/library/registry:3.1.2",
    "ghcr.io/mios-dev/mios-micro:latest",
]
groups = ["sys", "cuda", "heavy", "extra"]
firstboot_tokens = ["mios-micro", "coderun-sandbox"]

[build.bake.group_members]
sys = ["sys", "mios-forge"]
cuda = ["cuda"]
heavy = ["open-webui", "ceph"]
extra = []

[quadlets.enable]
mios-selkies = false
mios-pgvector = true

[image.sidecars]
pgvector = "docker.io/pgvector/pgvector:pg18"
llm_light = "ghcr.io/mostlygeek/llama-swap:cuda"
llm_light_vulkan = "ghcr.io/mostlygeek/llama-swap:vulkan"

[containers.mios-llm-heavy.engine]
select = "ai.heavy_engine"

[containers.mios-llm-heavy.engine.llamacpp.Container]
Image = "${MIOS_LLM_LIGHT_IMAGE}"

[containers.mios-llm-heavy.engine.llamacpp-vulkan.Container]
Image = "${MIOS_LLM_LIGHT_VULKAN_IMAGE}"

[containers.mios-llm-heavy.engine.vllm.Container]
Image = "docker.io/vllm/vllm-openai:latest"

[containers.mios-llm-heavy.engine.sglang.Container]
Image = "docker.io/lmsysorg/sglang:latest"
"#;

const SEEDED_SBOM: &str = "image\tdigest\tgroup\tsize_gb\n\
ghcr.io/mios-dev/mios-micro:latest\tsha256:1111111111111111111111111111111111111111111111111111111111111111\textra\t1.5\n";

struct ScratchRoot {
    dir: PathBuf,
}

impl ScratchRoot {
    fn new(label: &str) -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "mios-bake-parity-{label}-{}-{n}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create scratch root");
        Self { dir }
    }

    fn path(&self) -> &Path {
        &self.dir
    }

    fn plan_dir(&self) -> PathBuf {
        self.dir.join("plan.d")
    }

    fn sbom_dir(&self) -> PathBuf {
        self.dir.join("sbom")
    }

    fn write_rel(&self, rel: &str, body: &str) {
        let target = self.dir.join(rel);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).expect("create parent directories");
        }
        fs::write(&target, body).expect("write scratch file");
    }

    fn run_bake_plan(&self, args: &[&str]) -> Output {
        let path_env = std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".to_string());
        let toml_path = self.dir.join("usr/share/mios/mios.toml");
        Command::new(env!("CARGO_BIN_EXE_mios-bake-plan"))
            .args(args)
            .env_clear()
            .env("PATH", path_env)
            .env("HOME", &self.dir)
            .env("MIOS_ROOT", &self.dir)
            .env("MIOS_TOML", &toml_path)
            .env("MIOS_VENDOR_TOML", &toml_path)
            .env("MIOS_HOST_TOML", self.dir.join("etc/mios/mios.toml"))
            .env("MIOS_USER_TOML", self.dir.join("user/mios.toml"))
            .env("MIOS_PLAN_OUT", self.plan_dir())
            .env("MIOS_SBOM_DIR", self.sbom_dir())
            .output()
            .expect("execute mios-bake-plan")
    }
}

impl Drop for ScratchRoot {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn repo_root() -> PathBuf {
    std::env::var_os("MIOS_TEST_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .ancestors()
                .nth(3)
                .expect("mios-bake-plan sits three levels below repo root")
                .to_path_buf()
        })
}

fn populate_golden_fixture(scratch: &ScratchRoot, toml_body: &str) {
    scratch.write_rel("usr/share/mios/mios.toml", toml_body);
    scratch.write_rel(
        "usr/share/containers/systemd/mios-llm-light.container",
        "[Container]\nImage=${MIOS_LLM_LIGHT_IMAGE:-ghcr.io/mostlygeek/llama-swap:fallback}\n",
    );
    scratch.write_rel(
        "usr/share/containers/systemd/mios-open-webui.container",
        "[Container]\nImage=ghcr.io/open-webui/open-webui:main\n",
    );
    scratch.write_rel(
        "usr/share/containers/systemd/mios-pgvector.container",
        "[Container]\nImage=${MIOS_PGVECTOR_IMAGE}\n",
    );
    scratch.write_rel(
        "usr/share/containers/systemd/mios-radosgw.container",
        "[Container]\nImage=quay.io/ceph/ceph:${MIOS_VERSIONS_CEPH}\n",
    );
    scratch.write_rel(
        "usr/share/containers/systemd/mios-selkies.container",
        "[Container]\nImage=ghcr.io/selkies-project/nvidia-egl-desktop:latest\n",
    );
    scratch.write_rel(
        "usr/share/containers/systemd/mios-micro.image",
        "[Image]\nImage=ghcr.io/mios-dev/mios-micro:latest\n",
    );
    scratch.write_rel(
        "usr/share/containers/systemd/users/mios-coderun-sandbox@.container",
        "[Container]\nImage=localhost/mios-coderun-sandbox:latest\n",
    );
    scratch.write_rel(
        "usr/share/containers/systemd/users/nested/too-deep.container",
        "[Container]\nImage=docker.io/example/ignored-depth:1\n",
    );
    scratch.write_rel(
        "usr/lib/systemd/system/mios-registry.service",
        "[Service]\n\
         ExecStartPre=-/usr/bin/podman rm -f mios-registry\n\
         ExecStart=/usr/bin/podman run --name mios-registry --rm \\\n\
             -p 127.0.0.1:5000:5000 \\\n\
             docker.io/library/registry:3.1.2\n",
    );
    scratch.write_rel("sbom/bound-images.tsv", SEEDED_SBOM);
}

fn read_plan_snapshot(scratch: &ScratchRoot) -> (BTreeMap<String, String>, String, Json) {
    let mut raw_lists = BTreeMap::new();
    let mut json_lists = serde_json::Map::new();
    let mut names: Vec<String> = fs::read_dir(scratch.plan_dir())
        .expect("read plan.d")
        .filter_map(Result::ok)
        .filter(|e| e.path().extension().is_some_and(|ext| ext == "list"))
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    for name in names {
        let body = fs::read_to_string(scratch.plan_dir().join(&name)).expect("read list file");
        let lines: Vec<Json> = body.lines().map(|l| Json::String(l.to_string())).collect();
        raw_lists.insert(name.clone(), body);
        json_lists.insert(name, Json::Array(lines));
    }
    let sbom_raw =
        fs::read_to_string(scratch.sbom_dir().join("bound-images.tsv")).expect("read sbom");
    let sbom_lines: Vec<Json> = sbom_raw
        .lines()
        .map(|l| Json::String(l.to_string()))
        .collect();
    let snapshot = json!({
        "plan_lists": Json::Object(json_lists),
        "bound_images_tsv": Json::Array(sbom_lines),
    });
    (raw_lists, sbom_raw, snapshot)
}

fn golden_expected() -> (BTreeMap<String, String>, String, Json) {
    let parsed: Json = serde_json::from_str(GOLDEN_JSON).expect("parse golden json");
    let plan_obj = parsed
        .get("plan_lists")
        .and_then(Json::as_object)
        .expect("golden plan_lists object");
    let mut raw_lists = BTreeMap::new();
    for (name, arr) in plan_obj {
        let mut body = String::new();
        for item in arr.as_array().expect("golden list array") {
            body.push_str(item.as_str().expect("golden image string"));
            body.push('\n');
        }
        raw_lists.insert(name.clone(), body);
    }
    let sbom_arr = parsed
        .get("bound_images_tsv")
        .and_then(Json::as_array)
        .expect("golden bound_images_tsv array");
    let mut sbom_raw = String::new();
    for item in sbom_arr {
        sbom_raw.push_str(item.as_str().expect("golden tsv row"));
        sbom_raw.push('\n');
    }
    let snapshot = json!({
        "plan_lists": parsed["plan_lists"],
        "bound_images_tsv": parsed["bound_images_tsv"],
    });
    (raw_lists, sbom_raw, snapshot)
}

fn copy_dir_files(src: &Path, dst: &Path) {
    if !src.is_dir() {
        return;
    }
    fs::create_dir_all(dst).expect("create destination directory");
    for entry in fs::read_dir(src).expect("read source directory").flatten() {
        let path = entry.path();
        if path.is_file() {
            fs::copy(&path, dst.join(entry.file_name())).expect("copy file");
        }
    }
}

/// Materializes an isolated scratch root using the real `usr/share/mios/mios.toml`,
/// rendering system Quadlets from `[containers.*]` and `[images.*]` alongside the
/// repo's user Quadlets and systemd service units.
fn materialize_real_ssot_root(scratch: &ScratchRoot, toml_override: Option<&str>) -> Value {
    let root = repo_root();
    let toml_text = match toml_override {
        Some(text) => text.to_string(),
        None => fs::read_to_string(root.join("usr/share/mios/mios.toml"))
            .expect("read repo usr/share/mios/mios.toml"),
    };
    scratch.write_rel("usr/share/mios/mios.toml", &toml_text);
    let parsed: Value = toml_text.parse().expect("parse mios.toml");

    copy_dir_files(
        &root.join("usr/share/containers/systemd/users"),
        &scratch.path().join("usr/share/containers/systemd/users"),
    );
    copy_dir_files(
        &root.join("usr/lib/systemd/system"),
        &scratch.path().join("usr/lib/systemd/system"),
    );

    let primary = parsed
        .get("ai")
        .and_then(|v| v.get("engine_policy"))
        .and_then(|v| v.get("primary"))
        .and_then(Value::as_str);

    for (kind, ext, section) in [
        ("containers", "container", "Container"),
        ("images", "image", "Image"),
    ] {
        let Some(table) = parsed.get(kind).and_then(Value::as_table) else {
            continue;
        };
        for (name, spec) in table {
            let mut image = spec
                .get(section)
                .and_then(Value::as_table)
                .and_then(|s| s.get("Image"))
                .and_then(Value::as_str)
                .map(str::to_string);
            if image.is_none() {
                if let Some(engines) = spec.get("engine").and_then(Value::as_table) {
                    for (eng_name, eng_val) in engines {
                        if name == "mios-llm-heavy"
                            && matches!(eng_name.as_str(), "vllm" | "sglang")
                            && primary == Some("llamacpp")
                        {
                            continue;
                        }
                        if let Some(img) = eng_val
                            .get(section)
                            .and_then(Value::as_table)
                            .and_then(|s| s.get("Image"))
                            .and_then(Value::as_str)
                        {
                            image = Some(img.to_string());
                            break;
                        }
                    }
                }
            }
            if let Some(img) = image {
                scratch.write_rel(
                    &format!("usr/share/containers/systemd/{name}.{ext}"),
                    &format!("[{section}]\nImage={img}\n"),
                );
            }
        }
    }

    parsed
}

fn str_list(v: Option<&Value>) -> Vec<String> {
    v.and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|item| item.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default()
}

/// Independent reference classifier implementing the `[build.bake]` SSOT contract:
/// verifies every `plan.d/*.list` and `firstboot.list` row obeys `groups`,
/// `group_members`, `firstboot_tokens`, and `core` partitioning with zero duplicates.
fn reference_classify(
    img: &str,
    groups: &[String],
    group_members: &BTreeMap<String, Vec<String>>,
) -> String {
    for group in groups {
        if let Some(tokens) = group_members.get(group) {
            if tokens
                .iter()
                .any(|tok| !tok.is_empty() && img.contains(tok))
            {
                return group.clone();
            }
        }
    }
    groups
        .last()
        .cloned()
        .unwrap_or_else(|| "extra".to_string())
}

#[test]
fn golden_fixture_matches_committed_byte_and_json_master() {
    let scratch = ScratchRoot::new("golden-positive");
    populate_golden_fixture(&scratch, FIXTURE_TOML);

    let gen = scratch.run_bake_plan(&[]);
    assert!(
        gen.status.success(),
        "mios-bake-plan failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&gen.stdout),
        String::from_utf8_lossy(&gen.stderr)
    );

    let (got_lists, got_sbom, got_json) = read_plan_snapshot(&scratch);
    let (want_lists, want_sbom, want_json) = golden_expected();

    assert_eq!(got_json, want_json, "JSON parity mismatch against golden");
    assert_eq!(
        got_lists, want_lists,
        "byte-for-byte plan.d/*.list mismatch against golden"
    );
    assert_eq!(
        got_sbom, want_sbom,
        "byte-for-byte bound-images.tsv mismatch against golden"
    );

    let chk = scratch.run_bake_plan(&["--check"]);
    assert!(
        chk.status.success(),
        "--check failed on freshly projected plan:\n{}",
        String::from_utf8_lossy(&chk.stderr)
    );
    let integrity = scratch.run_bake_plan(&["--check-integrity"]);
    assert!(
        integrity.status.success(),
        "--check-integrity failed:\n{}",
        String::from_utf8_lossy(&integrity.stderr)
    );
    assert!(
        String::from_utf8_lossy(&integrity.stdout)
            .contains("Bake-plan integrity verified against active Quadlets and SSOT"),
        "missing integrity banner: {}",
        String::from_utf8_lossy(&integrity.stdout)
    );
}

#[test]
fn real_ssot_build_bake_parity_and_integrity() {
    let scratch = ScratchRoot::new("real-ssot");
    let parsed = materialize_real_ssot_root(&scratch, None);

    let gen = scratch.run_bake_plan(&[]);
    assert!(
        gen.status.success(),
        "mios-bake-plan failed against real usr/share/mios/mios.toml:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&gen.stdout),
        String::from_utf8_lossy(&gen.stderr)
    );

    let bake = parsed
        .get("build")
        .and_then(|b| b.get("bake"))
        .expect("[build.bake] in mios.toml");
    let core: BTreeSet<String> = str_list(bake.get("core")).into_iter().collect();
    let groups = str_list(bake.get("groups"));
    let firstboot_tokens = str_list(bake.get("firstboot_tokens"));
    let mut group_members: BTreeMap<String, Vec<String>> = BTreeMap::new();
    if let Some(tbl) = bake.get("group_members").and_then(Value::as_table) {
        for (k, v) in tbl {
            group_members.insert(k.clone(), str_list(Some(v)));
        }
    }

    assert!(!core.is_empty(), "[build.bake].core must not be empty");
    assert!(!groups.is_empty(), "[build.bake].groups must not be empty");

    let (got_lists, got_sbom, _got_json) = read_plan_snapshot(&scratch);

    // Every declared group plus firstboot.list must exist, with no stray .list files.
    let mut expected_filenames: BTreeSet<String> = groups
        .iter()
        .enumerate()
        .map(|(i, g)| format!("{:02}-{g}.list", i + 1))
        .collect();
    expected_filenames.insert("firstboot.list".to_string());
    let actual_filenames: BTreeSet<String> = got_lists.keys().cloned().collect();
    assert_eq!(actual_filenames, expected_filenames);

    // Independent contract oracle: partition emitted images and prove every image
    // belongs to its exact [build.bake] bucket with zero duplicates and full coverage
    // of every discovered core image.
    let mut seen: BTreeSet<String> = BTreeSet::new();
    for (filename, content) in &got_lists {
        assert!(
            !content.contains('\r'),
            "{filename} must use LF line endings only"
        );
        for line in content.lines() {
            assert!(!line.trim().is_empty(), "blank line in {filename}");
            assert!(
                seen.insert(line.to_string()),
                "duplicate image {line} across plan.d lists"
            );
            let is_fb = firstboot_tokens
                .iter()
                .any(|tok| !tok.is_empty() && line.contains(tok));
            if filename == "firstboot.list" {
                assert!(
                    is_fb,
                    "non-firstboot image {line} routed into firstboot.list"
                );
            } else {
                assert!(
                    !is_fb,
                    "firstboot image {line} leaked into baked list {filename}"
                );
                let expected_group = reference_classify(line, &groups, &group_members);
                let idx = groups
                    .iter()
                    .position(|g| g == &expected_group)
                    .expect("classified group in groups");
                let expected_file = format!("{:02}-{expected_group}.list", idx + 1);
                assert_eq!(
                    filename, &expected_file,
                    "image {line} misclassified into {filename} (expected {expected_file})"
                );
            }
        }
    }

    // Every emitted image must be in [build.bake].core, and every localhost/* core entry
    // must appear in the emitted plan.
    for img in &seen {
        assert!(
            core.contains(img),
            "emitted image {img} is not in [build.bake].core"
        );
    }
    for core_img in &core {
        if core_img.starts_with("localhost/") {
            assert!(
                seen.contains(core_img),
                "core localhost image {core_img} missing from projected plan"
            );
        }
    }

    // bound-images.tsv must have exact 4-column TSV header, LF endings, base rows,
    // and one row per emitted image with matching group classification.
    assert!(!got_sbom.contains('\r'), "bound-images.tsv must use LF");
    let mut sbom_lines = got_sbom.lines();
    assert_eq!(
        sbom_lines.next(),
        Some("image\tdigest\tgroup\tsize_gb"),
        "unexpected bound-images.tsv header"
    );
    let mut sbom_images: BTreeMap<String, String> = BTreeMap::new();
    for row in sbom_lines {
        let cols: Vec<&str> = row.split('\t').collect();
        assert_eq!(cols.len(), 4, "malformed SBOM row: {row}");
        assert!(
            cols.iter().all(|c| !c.is_empty()),
            "empty field in SBOM row: {row}"
        );
        sbom_images.insert(cols[0].to_string(), cols[2].to_string());
    }
    assert_eq!(
        sbom_images
            .get("localhost/mios-sys:latest")
            .map(String::as_str),
        Some("sys")
    );
    assert_eq!(
        sbom_images
            .get("localhost/mios-cuda:latest")
            .map(String::as_str),
        Some("cuda")
    );
    for img in &seen {
        let expected_group = reference_classify(img, &groups, &group_members);
        assert_eq!(
            sbom_images.get(img),
            Some(&expected_group),
            "SBOM group mismatch for {img}"
        );
    }

    let chk = scratch.run_bake_plan(&["--check"]);
    assert!(
        chk.status.success(),
        "--check failed on real SSOT scratch root:\n{}",
        String::from_utf8_lossy(&chk.stderr)
    );
    let integrity = scratch.run_bake_plan(&["--check-integrity"]);
    assert!(
        integrity.status.success(),
        "--check-integrity failed on real SSOT scratch root:\n{}",
        String::from_utf8_lossy(&integrity.stderr)
    );
}

#[test]
fn negative_control_planted_group_members_divergence_fails_golden_parity_and_cleans_up() {
    let leaked_path;
    {
        let scratch = ScratchRoot::new("neg-group-members");
        leaked_path = scratch.path().to_path_buf();

        // First generate the golden plan.d so --check also proves drift detection.
        populate_golden_fixture(&scratch, FIXTURE_TOML);
        assert!(scratch.run_bake_plan(&[]).status.success());

        // Plant a divergence in [build.bake.group_members]: move mios-forge out of sys.
        let mutated = FIXTURE_TOML.replace("sys = [\"sys\", \"mios-forge\"]", "sys = [\"sys\"]");
        assert_ne!(mutated, FIXTURE_TOML);
        scratch.write_rel("usr/share/mios/mios.toml", &mutated);

        // --check against the golden plan.d must reject the diverged [build.bake].
        let chk = scratch.run_bake_plan(&["--check"]);
        assert_eq!(
            chk.status.code(),
            Some(1),
            "expected --check failure on diverged group_members"
        );

        // Re-generating under the mutated [build.bake] must diverge from the golden master.
        assert!(scratch.run_bake_plan(&[]).status.success());
        let (got_lists, _got_sbom, got_json) = read_plan_snapshot(&scratch);
        let (want_lists, _want_sbom, want_json) = golden_expected();
        assert_ne!(
            got_json, want_json,
            "planted group_members divergence must fail JSON golden parity"
        );
        assert_ne!(
            got_lists.get("01-sys.list"),
            want_lists.get("01-sys.list"),
            "01-sys.list must reflect the planted group_members change"
        );
        assert!(
            got_lists["04-extra.list"].contains("localhost/mios-forge:latest"),
            "mios-forge should have fallen through to 04-extra.list"
        );
    }
    assert!(
        !leaked_path.exists(),
        "scratch root was not cleaned up: {}",
        leaked_path.display()
    );
}

#[test]
fn negative_control_planted_core_divergence_in_real_ssot_fails_validation_and_cleans_up() {
    let real_toml = fs::read_to_string(repo_root().join("usr/share/mios/mios.toml"))
        .expect("read repo usr/share/mios/mios.toml");

    // Case A: add an unreferenced image to [build.bake].core.
    let path_a;
    {
        let scratch = ScratchRoot::new("neg-core-extra");
        path_a = scratch.path().to_path_buf();
        let needle = "\"docker.io/pgvector/pgvector:pg18\",";
        assert!(real_toml.contains(needle));
        let mutated = real_toml.replacen(
            needle,
            &format!("{needle}\n  \"docker.io/example/unreferenced-planted:1\","),
            1,
        );
        materialize_real_ssot_root(&scratch, Some(&mutated));
        let out = scratch.run_bake_plan(&[]);
        assert_eq!(
            out.status.code(),
            Some(2),
            "expected validation exit code 2 for unreferenced core image"
        );
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains("unreferenced-planted:1")
                && stderr.contains("is not referenced by any Quadlet"),
            "unexpected stderr: {stderr}"
        );
    }
    assert!(!path_a.exists(), "case A scratch dir was not cleaned up");

    // Case B: remove a referenced image from [build.bake].core.
    let path_b;
    {
        let scratch = ScratchRoot::new("neg-core-missing");
        path_b = scratch.path().to_path_buf();
        let needle = "\"docker.io/pgvector/pgvector:pg18\",";
        let mutated = real_toml.replacen(needle, "", 1);
        assert_ne!(mutated, real_toml);
        materialize_real_ssot_root(&scratch, Some(&mutated));
        let out = scratch.run_bake_plan(&[]);
        assert_eq!(
            out.status.code(),
            Some(2),
            "expected validation exit code 2 for missing core image"
        );
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains("docker.io/pgvector/pgvector:pg18")
                && stderr.contains("is missing from [build.bake].core"),
            "unexpected stderr: {stderr}"
        );
    }
    assert!(!path_b.exists(), "case B scratch dir was not cleaned up");
}

#[test]
fn negative_control_planted_firstboot_divergence_fails_validation_and_golden_parity() {
    // Case A: unmatched firstboot token in [build.bake].firstboot_tokens fails validation (rc 2).
    {
        let scratch = ScratchRoot::new("neg-firstboot-unmatched");
        let mutated = FIXTURE_TOML.replace(
            "firstboot_tokens = [\"mios-micro\", \"coderun-sandbox\"]",
            "firstboot_tokens = [\"mios-micro\", \"coderun-sandbox\", \"planted-unmatched\"]",
        );
        populate_golden_fixture(&scratch, &mutated);
        let out = scratch.run_bake_plan(&[]);
        assert_eq!(out.status.code(), Some(2));
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains("planted-unmatched")
                && stderr.contains("matches no image in core bake list"),
            "unexpected stderr: {stderr}"
        );
    }

    // Case B: dropping a firstboot token moves the image into a baked group list,
    // which must fail the golden parity assertion.
    {
        let scratch = ScratchRoot::new("neg-firstboot-dropped");
        let mutated = FIXTURE_TOML.replace(
            "firstboot_tokens = [\"mios-micro\", \"coderun-sandbox\"]",
            "firstboot_tokens = [\"coderun-sandbox\"]",
        );
        populate_golden_fixture(&scratch, &mutated);
        assert!(scratch.run_bake_plan(&[]).status.success());
        let (got_lists, _got_sbom, got_json) = read_plan_snapshot(&scratch);
        let (_want_lists, _want_sbom, want_json) = golden_expected();
        assert_ne!(
            got_json, want_json,
            "dropping a firstboot token must break golden parity"
        );
        assert!(
            !got_lists["firstboot.list"].contains("ghcr.io/mios-dev/mios-micro:latest")
                && got_lists["04-extra.list"].contains("ghcr.io/mios-dev/mios-micro:latest"),
            "expected mios-micro to shift from firstboot.list into 04-extra.list"
        );
    }
}

#[test]
fn negative_control_tampered_plan_list_fails_check_without_repairing_file() {
    let scratch = ScratchRoot::new("neg-tampered-list");
    populate_golden_fixture(&scratch, FIXTURE_TOML);
    assert!(scratch.run_bake_plan(&[]).status.success());

    let extra_path = scratch.plan_dir().join("04-extra.list");
    let tampered = format!(
        "{}docker.io/example/tampered:1\n",
        fs::read_to_string(&extra_path).expect("read 04-extra.list")
    );
    fs::write(&extra_path, &tampered).expect("write tampered 04-extra.list");

    let chk = scratch.run_bake_plan(&["--check"]);
    assert_eq!(
        chk.status.code(),
        Some(1),
        "--check must reject tampered list"
    );
    let integrity = scratch.run_bake_plan(&["--check-integrity"]);
    assert_eq!(
        integrity.status.code(),
        Some(1),
        "--check-integrity must reject tampered list"
    );
    assert_eq!(
        fs::read_to_string(&extra_path).expect("re-read 04-extra.list"),
        tampered,
        "--check modes must never silently rewrite a drifted plan file"
    );
}

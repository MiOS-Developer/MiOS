// AI-hint: Builds the private agent app image from packages that lie verified in a local directory; it downloads only the pinned base image.
// AI-doc: usr/share/doc/mios/guides/agent-apps.md
use super::{err, plan, python, sha256, storage, Temp};
use serde_json::{json, Value as Json};
use sha2::{Digest, Sha256, Sha512};
use std::{
    collections::HashMap,
    env,
    fs::{self, DirBuilder, File},
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
};
use toml::Value;

#[derive(clap::Args, Debug)]
pub struct BuildArgs {
    #[arg(long)]
    pub(super) config: PathBuf,
    #[arg(long, default_value = "all")]
    select: String,
    #[arg(long, default_value = ".")]
    artifacts: PathBuf,
    #[arg(long)]
    parent_image: Option<String>,
    #[arg(long)]
    parent_selection: Option<String>,
    /// Caller-owned isolated graph/run storage configuration.
    #[arg(long)]
    storage_config: Option<PathBuf>,
    /// Build exact admitted packages from local files.
    #[arg(long)]
    apply: bool,
}

fn text<'a>(row: &'a Json, key: &str) -> Result<&'a str, String> {
    row[key].as_str().ok_or_else(|| format!("missing {key}"))
}

fn rows<'a>(row: &'a Json, key: &str) -> Result<&'a Vec<Json>, String> {
    row[key].as_array().ok_or_else(|| format!("missing {key}"))
}

/// The checksum the settings give for a file, and the program that rechecks it inside the build.
fn checksum(asset: &Json) -> Result<(&str, &'static str), String> {
    match asset.get("sha512") {
        Some(_) => Ok((text(asset, "sha512")?, "sha512sum")),
        None => Ok((text(asset, "sha256")?, "sha256sum")),
    }
}

fn digest(path: &Path, tool: &str) -> Result<String, String> {
    fn of<D: Digest + std::io::Write>(path: &Path) -> Result<Vec<u8>, String> {
        let mut hash = D::new();
        std::io::copy(&mut File::open(path).map_err(err)?, &mut hash).map_err(err)?;
        Ok(hash.finalize().to_vec())
    }
    let bytes = match tool {
        "sha512sum" => of::<Sha512>(path)?,
        _ => of::<Sha256>(path)?,
    };
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

/// `posixpath.normpath`
fn normal(path: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/').filter(|p| !p.is_empty() && *p != ".") {
        match (part, parts.last()) {
            ("..", Some(&last)) if last != ".." => drop(parts.pop()),
            ("..", None) if path.starts_with('/') => {}
            _ => parts.push(part),
        }
    }
    let root = if path.starts_with('/') { "/" } else { "" };
    format!("{root}{}", parts.join("/"))
}

/// Refuses members outside `root`, devices, and links that leave the archive, miss their target or form a circle.
fn validate_tar(path: &Path, root: &str) -> Result<(), String> {
    let mut entries: HashMap<String, (bool, Option<String>)> = HashMap::new();
    let file = File::open(path).map_err(err)?;
    let mut archive = tar::Archive::new(flate2::read::MultiGzDecoder::new(file));
    for member in archive.entries().map_err(err)? {
        let member = member.map_err(err)?;
        let whole = String::from_utf8_lossy(&member.path_bytes()).into_owned();
        let name = whole.trim_end_matches('/');
        let kind = member.header().entry_type();
        let link = kind.is_symlink() || kind.is_hard_link();
        let plain = kind.is_file() || kind.is_contiguous() || kind.is_gnu_sparse();
        if name.split('/').next() != Some(root)
            || name.split('/').any(|x| matches!(x, "" | "." | ".."))
            || entries.contains_key(name)
            || !(plain || kind.is_dir() || link)
        {
            return Err("unsafe vendor archive member".into());
        }
        let target = match member.link_name_bytes().filter(|_| link) {
            Some(to) => {
                let to = String::from_utf8_lossy(&to);
                let folder = name.rsplit_once('/').map_or("", |x| x.0);
                let to = match kind.is_symlink() && !to.starts_with('/') {
                    true => normal(&format!("{folder}/{to}")),
                    false => normal(&to),
                };
                if to != root && !to.starts_with(&format!("{root}/")) {
                    return Err("vendor archive link escapes root".into());
                }
                Some(to)
            }
            None if link => return Err("vendor archive link target missing or cyclic".into()),
            None => None,
        };
        entries.insert(name.into(), (kind.is_dir(), target));
    }
    for (name, (_, target)) in &entries {
        let mut parent = name.as_str();
        while let Some((folder, _)) = parent.rsplit_once('/') {
            if entries.get(folder).is_some_and(|entry| !entry.0) {
                return Err("vendor archive member crosses non-directory parent".into());
            }
            parent = folder;
        }
        let (mut seen, mut target) = (vec![name], target.as_ref());
        while let Some(to) = target {
            let next = entries.get(to).filter(|_| !seen.contains(&to));
            target = next
                .ok_or("vendor archive link target missing or cyclic")?
                .1
                .as_ref();
            seen.push(to);
        }
    }
    if !entries.get(root).is_some_and(|entry| entry.0) {
        return Err("vendor archive root missing".into());
    }
    Ok(())
}

fn package_ok(name: &str) -> bool {
    name.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"+.-".contains(&b))
}

/// Debian packages the settings add for the selected apps.
fn policy_packages(cfg: &Value, plan: &Json) -> Result<Vec<String>, String> {
    let extra = super::config(cfg)?.get("compatibility_packages");
    let mut packages = Vec::new();
    for app in rows(plan, "apps")? {
        let Some(extra) = extra.filter(|x| x.get(text(app, "id").unwrap_or_default()).is_some())
        else {
            continue;
        };
        for name in super::array(extra, text(app, "id")?)? {
            if !package_ok(name) {
                return Err("invalid compatibility dependency".into());
            }
            add(&mut packages, name);
        }
    }
    Ok(packages)
}

fn add(packages: &mut Vec<String>, name: &str) {
    if !packages.iter().any(|x| x == name) {
        packages.push(name.into());
    }
}

/// Names the build by its plan. `legacy` gives the name an image had before the builder's own version counted.
fn recipe_hash(cfg: &Value, plan: &Json, legacy: bool) -> Result<String, String> {
    let material = match legacy {
        true => plan.clone(),
        false => json!({"plan":plan,"builder_adapter":2,
            "compatibility_packages":policy_packages(cfg, plan)?}),
    };
    Ok(sha256(python(&material)?.compact(true, true).as_bytes()))
}

/// The build steps: check every package again, install them all at once, unpack archives, drop to the app user.
fn containerfile(
    base: &str,
    parent: bool,
    apps: &[&Json],
    mut packages: Vec<String>,
) -> Result<String, String> {
    let (mut checks, mut extracts) = (Vec::new(), Vec::new());
    for app in apps {
        let (sum, tool) = checksum(&app["asset"])?;
        let path = format!("/tmp/mios-agent-apps/{}", text(&app["asset"], "filename")?);
        let check = format!("echo '{sum}  {path}' | {tool} -c -");
        let format = text(app, "format")?;
        if format == "deb" {
            let (package, version) = (text(app, "package")?, text(app, "version")?);
            let plain = |b: u8| b.is_ascii_alphanumeric() || b".+:~_-".contains(&b);
            if !package_ok(package) || version.is_empty() || !version.bytes().all(plain) {
                return Err("invalid package identity".into());
            }
            let arch = text(app, "architecture")?;
            let is = |field: &str, want: &str| {
                format!(" && test \"$(dpkg-deb -f {path} {field})\" = '{want}'")
            };
            checks.push(
                check
                    + &is("Package", package)
                    + &is("Version", version)
                    + &is("Architecture", arch),
            );
            packages.push(path);
            continue;
        }
        checks.push(check);
        for dep in rows(app, "debian_dependencies")? {
            let dep = dep.as_str().filter(|x| package_ok(x));
            add(&mut packages, dep.ok_or("invalid Debian dependency")?);
        }
        let id = text(app, "id")?;
        if format == "tar" {
            if id != "antigravity-ide" || app["archive_root"] != "Antigravity IDE" {
                return Err("unsupported vendor tar adapter".into());
            }
            extracts.push(format!("mkdir -p /opt/mios-agent-apps/antigravity-ide \
                && tar --extract --gzip --file {path} --directory /opt/mios-agent-apps/antigravity-ide --no-same-owner --no-same-permissions \
                && test -d '/opt/mios-agent-apps/antigravity-ide/Antigravity IDE' \
                && chmod -R go-w /opt/mios-agent-apps/antigravity-ide"));
        } else {
            if id != "hermes"
                || app["entrypoint"] != "/opt/mios-agent-apps/hermes/squashfs-root/AppRun"
            {
                return Err("unsupported AppImage extraction adapter".into());
            }
            // The standard AppImage extract-only entry never launches its app or mounts FUSE.
            extracts.push(format!(
                "mkdir -p /opt/mios-agent-apps/hermes \
                && install -m 0555 {path} /tmp/hermes.AppImage \
                && cd /opt/mios-agent-apps/hermes \
                && /tmp/hermes.AppImage --appimage-extract \
                && rm /tmp/hermes.AppImage \
                && test -x /opt/mios-agent-apps/hermes/squashfs-root/AppRun \
                && chmod -R go-w /opt/mios-agent-apps/hermes"
            ));
        }
    }
    let user = if parent { "USER 0:0\n" } else { "" };
    let extracts: String = extracts.iter().map(|x| format!(" && {x}")).collect();
    Ok(format!(
        "FROM {base}\n{user}\
        RUN --mount=type=bind,source=packages,target=/tmp/mios-agent-apps,ro {} \
        && printf '#!/bin/sh\\nexit 101\\n' > /usr/sbin/policy-rc.d && chmod 0755 /usr/sbin/policy-rc.d \
        && apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends {}{extracts} \
        && rm -rf /var/lib/apt/lists/*\n\
        RUN getent group app >/dev/null || groupadd --gid 1000 app\n\
        RUN getent passwd app >/dev/null || useradd --uid 1000 --gid 1000 --create-home --shell /usr/sbin/nologin app\n\
        RUN test \"$(id -u app):$(id -g app)\" = 1000:1000\n\
        USER 1000:1000\n\
        ENV HOME=/home/app\n\
        CMD [\"/usr/bin/false\"]\n",
        checks.join(" && "),
        packages.join(" "),
    ))
}

/// The local engine, without the caller's remote connection, tokens or other environment.
struct Podman<'a> {
    program: &'a str,
    store: Option<PathBuf>,
}
impl Podman<'_> {
    fn command(&self, args: &[&str]) -> Command {
        let kept = [
            "HOME",
            "PATH",
            "USER",
            "LOGNAME",
            "XDG_RUNTIME_DIR",
            "LANG",
            "LC_ALL",
        ];
        let mut command = Command::new(self.program);
        command
            .env_clear()
            .envs(kept.iter().filter_map(|key| Some((key, env::var_os(key)?))))
            .envs(self.store.iter().map(|x| ("CONTAINERS_STORAGE_CONF", x)))
            .arg("--remote=false")
            .args(args);
        command
    }
    fn has(&self, image: &str) -> Result<bool, String> {
        let status = self.command(&["image", "exists", image]).status();
        Ok(status.map_err(err)?.success())
    }
    fn run(&self, args: &[&str], out: Stdio) -> Result<String, String> {
        let child = self.command(args).stdout(out).spawn().map_err(err)?;
        let Output { status, stdout, .. } = child.wait_with_output().map_err(err)?;
        if !status.success() {
            return Err(format!("podman {} failed: {status}", args.join(" ")));
        }
        Ok(String::from_utf8_lossy(&stdout).trim().into())
    }
    fn read(&self, args: &[&str]) -> Result<String, String> {
        self.run(args, Stdio::piped())
    }
}

/// Proves that `image` is this tool's own build of `selection` and that `plan` only adds apps to it; returns the apps it holds.
fn admit_parent(
    cfg: &Value,
    plan: &Json,
    [image, selection, arch]: [&str; 3],
    podman: &Podman,
) -> Result<Vec<String>, String> {
    if !super::image_ok(image) {
        return Err("immutable parent image ID required".into());
    }
    let prior = super::plan(cfg, selection, arch)?;
    if prior["selected"] != true || !rows(&prior, "blocked")?.is_empty() {
        return Err("parent plan is not admitted".into());
    }
    let label = r#"{{index .Labels "io.mios.agent-apps.recipe"}}"#;
    let recipe = podman.read(&["image", "inspect", image, "--format", label])?;
    if recipe != recipe_hash(cfg, &prior, false)? && recipe != recipe_hash(cfg, &prior, true)? {
        return Err("parent image recipe label mismatch".into());
    }
    let (held, wanted) = (rows(&prior, "apps")?, rows(plan, "apps")?);
    if held.iter().any(|app| !wanted.contains(app)) {
        return Err("parent is not an exact package subset of requested candidate".into());
    }
    let mut members = Vec::new();
    for app in held {
        if app["format"] != "deb" {
            return Err("incremental parent AppImage validation not implemented".into());
        }
        let installed = podman.read(&[
            "run",
            "--rm",
            "--pull=never",
            "--network=none",
            "--read-only",
            "--cap-drop=all",
            "--security-opt=no-new-privileges",
            image,
            "dpkg-query",
            "-W",
            "-f=${Version}:${Architecture}",
            text(app, "package")?,
        ])?;
        let id = text(app, "id")?;
        if installed != format!("{}:{}", text(app, "version")?, text(app, "architecture")?) {
            return Err(format!("parent installed {id} version/arch mismatch"));
        }
        members.push(id.into());
    }
    Ok(members)
}

/// Links the app's package into the build once its bytes are proven. Nothing is fetched.
fn stage(app: &Json, artifacts: &Path, packages: &Path) -> Result<(), String> {
    let (id, asset) = (text(app, "id")?, &app["asset"]);
    let name = text(asset, "filename")?;
    let (sum, tool) = checksum(asset)?;
    let local = artifacts.join(name);
    let whole = fs::symlink_metadata(&local).is_ok_and(|st| {
        st.is_file()
            && asset["size"]
                .as_u64()
                .is_none_or(|n| n == 0 || n == st.len())
    });
    if !whole || digest(&local, tool)? != sum {
        return Err(format!("{id}: local package missing or checksum mismatch"));
    }
    let staged = packages.join(name);
    if staged.exists() {
        return Err("duplicate package filename".into());
    }
    // A hard link saves a second copy of about 1 GB; the build rechecks the bytes through a read-only bind.
    fs::hard_link(&local, &staged).map_err(err)?;
    if digest(&staged, tool)? != sum {
        return Err(format!("{id}: package changed during staging"));
    }
    if app["format"] == "tar" {
        validate_tar(&staged, text(app, "archive_root")?)?;
    }
    Ok(())
}

pub(super) fn build(cfg: &Value, args: &BuildArgs, uid: u32, podman: &str) -> Result<Json, String> {
    if uid == 0 {
        return Err("agent-apps builds must be rootless".into());
    }
    let arch = env::consts::ARCH;
    let plan = plan(cfg, &args.select, arch)?;
    if plan["selected"] != true {
        return Ok(json!({"built":false,"reason":"no app extra selected"}));
    }
    let blocked: Vec<&str> = rows(&plan, "blocked")?
        .iter()
        .filter_map(Json::as_str)
        .collect();
    if !blocked.is_empty() {
        return Err(blocked.join("; "));
    }
    let recipe = recipe_hash(cfg, &plan, false)?;
    let tag = format!(
        "{}:{}-{}",
        text(&plan, "image")?,
        text(&plan, "architecture")?,
        &recipe[..16]
    );
    if !args.apply {
        return Ok(json!({"built":false,"candidate":tag,"plan":plan}));
    }
    let store = match &args.storage_config {
        Some(path) => Some(storage::admit(path, true, &storage::Host::real())?.path),
        None => None,
    };
    let podman = Podman {
        program: podman,
        store,
    };
    if podman.read(&["info", "--format", "{{.Host.Security.Rootless}}"])? != "true" {
        return Err("selected Podman engine is not rootless".into());
    }
    if podman.has(&tag)? {
        return Err(format!("candidate tag already exists: {tag}; no overwrite"));
    }
    let apps = rows(&plan, "apps")?;
    let (base, held) = match (&args.parent_image, &args.parent_selection) {
        (None, None) => (text(&plan, "base")?, Vec::new()),
        (Some(image), Some(selection)) => (
            image.as_str(),
            admit_parent(cfg, &plan, [image, selection, arch], &podman)?,
        ),
        _ => {
            return Err("parent image and exact parent selection must be supplied together".into())
        }
    };
    let new: Vec<&Json> = apps
        .iter()
        .filter(|app| !held.iter().any(|id| app["id"] == **id))
        .collect();
    if new.is_empty() {
        return Err("requested expansion has no new apps".into());
    }
    let artifacts = args.artifacts.canonicalize().map_err(err)?;
    let context = Temp::new(artifacts.parent().unwrap_or(&artifacts), "mios-agent-apps-")?;
    let packages = context.0.join("packages");
    DirBuilder::new()
        .mode(0o700)
        .create(&packages)
        .map_err(err)?;
    for app in &new {
        stage(app, &artifacts, &packages)?;
    }
    let parent = args.parent_image.is_some();
    let recipe_file = context.0.join("Containerfile");
    fs::write(
        &recipe_file,
        containerfile(base, parent, &new, policy_packages(cfg, &plan)?)?,
    )
    .map_err(err)?;
    // Fetches only the exact admitted platform digest, and only when it is not here yet.
    if !parent && !podman.has(base)? {
        podman.run(&["pull", base], Stdio::inherit())?;
    }
    let members: Vec<&str> = apps.iter().filter_map(|app| app["id"].as_str()).collect();
    let show = |path: &Path| path.to_string_lossy().into_owned();
    podman.run(
        &[
            "build",
            "--pull=never",
            "--memory=1g",
            "--cpu-quota=100000",
            "--label",
            "io.mios.agent-apps.distribution=local-private-only",
            "--label",
            &format!("io.mios.agent-apps.recipe={recipe}"),
            "--label",
            &format!("io.mios.agent-apps.members={}", members.join(",")),
            "-t",
            &tag,
            "-f",
            &show(&recipe_file),
            &show(&context.0),
        ],
        Stdio::inherit(),
    )?;
    let image = podman.read(&["image", "inspect", &tag, "--format", "{{.Id}}"])?;
    Ok(
        json!({"built":true,"candidate":tag,"image_id":image,"recipe":recipe,
        "activation":"not started; mediated graphics admission required"}),
    )
}

#[cfg(test)]
mod tests {
    use super::super::tests::{changed, real, ADMITTED};
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    /// A gzipped archive of (name, link target or None for a file); a name that ends in `/` is a directory.
    fn archive(path: &Path, members: &[(&str, Option<&str>)]) {
        let gzip = flate2::write::GzEncoder::new(File::create(path).unwrap(), Default::default());
        let mut out = tar::Builder::new(gzip);
        for (name, link) in members {
            let mut head = tar::Header::new_gnu();
            // Written straight into the header: the builder itself refuses unsafe names.
            head.as_old_mut().name[..name.len()].copy_from_slice(name.as_bytes());
            head.set_mode(0o755);
            let data: &[u8] = match link {
                Some(_) => b"",
                None if name.ends_with('/') => b"",
                None => b"abc",
            };
            head.set_entry_type(match link {
                Some(to) if to.starts_with('=') => tar::EntryType::Link,
                Some(_) => tar::EntryType::Symlink,
                None if name.ends_with('/') => tar::EntryType::Directory,
                None => tar::EntryType::Regular,
            });
            if let Some(to) = link {
                head.set_link_name_literal(to.trim_start_matches('='))
                    .unwrap();
            }
            head.set_size(data.len() as u64);
            head.set_cksum();
            out.append(&head, data).unwrap();
        }
        out.into_inner().unwrap().finish().unwrap();
    }

    #[test]
    fn a_vendor_archive_stays_inside_its_folder() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("x.tar.gz");
        let (unsafe_, escapes) = ("unsafe vendor archive member", "link escapes root");
        let (missing, crosses) = ("missing or cyclic", "crosses non-directory parent");
        let root = ("IDE/", None);
        for (members, why) in [
            (
                vec![
                    root,
                    ("IDE/program", None),
                    ("IDE/link", Some("program")),
                    ("IDE/hard", Some("=IDE/program")),
                ],
                "",
            ),
            (
                vec![
                    root,
                    ("IDE/bin/", None),
                    ("IDE/a", None),
                    ("IDE/bin/up", Some("../a")),
                ],
                "",
            ),
            (vec![root, ("IDE/link", Some("../../outside"))], escapes),
            (vec![root, ("IDE/link", Some("/etc/passwd"))], escapes),
            (vec![root, ("IDE/link", Some("=IDE2/x"))], escapes),
            (vec![root, ("IDE/link", Some("gone"))], missing),
            (
                vec![root, ("IDE/a", Some("b")), ("IDE/b", Some("a"))],
                missing,
            ),
            (vec![root, ("IDE/../x", None)], unsafe_),
            (vec![root, ("/IDE/x", None)], unsafe_),
            (vec![root, ("other", None)], unsafe_),
            (vec![root, ("IDE/a", None), ("IDE/a", None)], unsafe_),
            (
                vec![
                    root,
                    ("IDE/dir/", None),
                    ("IDE/a", Some("dir")),
                    ("IDE/a/b", None),
                ],
                crosses,
            ),
            (vec![("IDE/a", None)], "root missing"),
            (vec![("IDE", None)], "root missing"),
        ] {
            archive(&path, &members);
            let got = validate_tar(&path, "IDE").err().unwrap_or_default();
            assert!(
                got.contains(why) && got.is_empty() == why.is_empty(),
                "{members:?}: {got:?}"
            );
        }
        for (path, want) in [
            ("a/./b//c/../d", "a/b/d"),
            ("a/../../b", "../b"),
            ("/../a", "/a"),
            ("../..", "../.."),
        ] {
            assert_eq!(normal(path), want);
        }
    }

    #[test]
    fn a_recipe_names_the_plan_and_an_old_image_keeps_its_name() {
        let cfg = real();
        let parent = plan(&cfg, "claude,chatgpt,antigravity-app,cursor", "amd64").unwrap();
        let old = recipe_hash(&cfg, &parent, true).unwrap();
        assert_eq!(
            old,
            "8f9745fe3590602269a61c3b9d0ddd9fb76c47e69af01b7e40b79dc07b2de859"
        );
        assert_ne!(recipe_hash(&cfg, &parent, false).unwrap(), old);

        let all = plan(&cfg, &ADMITTED.join(","), "amd64").unwrap();
        assert_eq!(policy_packages(&cfg, &all).unwrap(), ["qt6-wayland"]);
        let none = plan(&cfg, "opencode", "amd64").unwrap();
        assert!(policy_packages(&cfg, &none).unwrap().is_empty());
        let bad: Value = toml::from_str("chatgpt = [\"x; reboot\"]").unwrap();
        let bad = changed(&["compatibility_packages"], Some(bad));
        assert!(policy_packages(&bad, &all).is_err());

        let rows: Vec<&Json> = rows(&all, "apps").unwrap().iter().collect();
        let text =
            containerfile("base@sha256:0", false, &rows, vec!["qt6-wayland".into()]).unwrap();
        assert_eq!(text.lines().count(), 8, "{text}");
        assert!(text.starts_with("FROM base@sha256:0\nRUN --mount=type=bind,source=packages,"));
        assert!(text.ends_with("USER 1000:1000\nENV HOME=/home/app\nCMD [\"/usr/bin/false\"]\n"));
        assert_eq!(text.matches(" | sha256sum -c -").count(), 8);
        assert_eq!(text.matches(" | sha512sum -c -").count(), 1);
        assert!(text.contains("/tmp/hermes.AppImage --appimage-extract && rm "));
        assert!(text.contains(" --no-install-recommends qt6-wayland /tmp/mios-agent-apps/chatgpt_"));
        let mut hostile = rows[0].clone();
        hostile["version"] = json!("1' && reboot '");
        assert!(containerfile("b", true, &[&hostile], Vec::new()).is_err());
    }

    #[test]
    fn a_build_takes_only_proven_local_packages_and_never_overwrites() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let (artifacts, log) = (dir.join("artifacts"), dir.join("log"));
        fs::create_dir(&artifacts).unwrap();
        fs::write(artifacts.join("opencode.deb"), "package").unwrap();
        // The image `held` exists; the build itself keeps what it was given.
        let script = format!(
            "#!/bin/sh\necho \"$*\" >> {0}/log\nenv >> {0}/env\ncase \"$*\" in\n\
            *'image exists '*) test -e {0}/held ;;\n*Rootless*) cat {0}/rootless ;;\n\
            *' build '*) for last; do :; done; cp -r \"$last\" {0}/context ;;\n\
            *recipe*) cat {0}/recipe ;;\n*dpkg-query*) cat {0}/installed ;;\n\
            *'{{{{.Id}}}}'*) echo sha256:new ;;\nesac\n",
            dir.display()
        );
        let podman = dir.join("podman");
        fs::write(&podman, script).unwrap();
        fs::set_permissions(&podman, fs::Permissions::from_mode(0o755)).unwrap();
        let podman = podman.to_str().unwrap();
        fs::write(dir.join("rootless"), "true\n").unwrap();

        let arch = super::super::arch_name(env::consts::ARCH).unwrap();
        let mut cfg = real();
        let apps = &mut cfg["agent_cli"]["desktop_apps"]["apps"];
        let asset = apps["opencode"]["assets"][arch].as_table_mut().unwrap();
        asset.insert("filename".into(), "opencode.deb".into());
        asset.insert("sha256".into(), sha256(b"package").into());
        asset.remove("size");
        let args = |select: &str, apply| BuildArgs {
            config: PathBuf::new(),
            select: select.into(),
            artifacts: artifacts.clone(),
            parent_image: None,
            parent_selection: None,
            storage_config: Some("/nonexistent/storage.conf".into()),
            apply,
        };
        let go = |args: &BuildArgs, uid| build(&cfg, args, uid, podman);

        assert!(go(&args("opencode", true), 0)
            .unwrap_err()
            .contains("rootless"));
        assert_eq!(go(&args("none", true), 1000).unwrap()["built"], false);
        assert!(go(&args("all", true), 1000).unwrap_err().contains("vibe: "));
        // Naming a build touches neither the store nor the engine.
        let named = go(&args("opencode", false), 1000).unwrap();
        assert_eq!(named["built"], false);
        assert!(!log.exists());
        assert!(
            go(&args("opencode", true), 1000).is_err(),
            "a store that is not there"
        );
        assert!(!log.exists());

        let local = || BuildArgs {
            storage_config: None,
            ..args("opencode", true)
        };
        let refused = |args: &BuildArgs, why: &str| {
            let got = go(args, 1000).unwrap_err();
            assert!(got.contains(why), "{why}: {got}");
            assert!(!dir.join("context").exists(), "built in spite of: {why}");
        };
        fs::write(dir.join("rootless"), "false\n").unwrap();
        refused(&local(), "not rootless");
        fs::write(dir.join("rootless"), "true\n").unwrap();
        fs::write(dir.join("held"), "").unwrap();
        refused(&local(), "already exists");
        fs::remove_file(dir.join("held")).unwrap();
        fs::write(artifacts.join("opencode.deb"), "other").unwrap();
        refused(
            &local(),
            "opencode: local package missing or checksum mismatch",
        );
        fs::rename(artifacts.join("opencode.deb"), artifacts.join("real")).unwrap();
        fs::write(artifacts.join("real"), "package").unwrap();
        std::os::unix::fs::symlink("real", artifacts.join("opencode.deb")).unwrap();
        refused(&local(), "checksum mismatch");
        fs::rename(artifacts.join("real"), artifacts.join("opencode.deb")).unwrap();
        let lone = BuildArgs {
            parent_image: Some("x".into()),
            ..local()
        };
        refused(&lone, "supplied together");

        let done = go(&local(), 1000).unwrap();
        assert_eq!(
            (&done["built"], &done["image_id"]),
            (&json!(true), &json!("sha256:new"))
        );
        assert_eq!(done["candidate"], named["candidate"]);
        let context = dir.join("context");
        assert_eq!(
            fs::read(context.join("packages/opencode.deb")).unwrap(),
            b"package"
        );
        let steps = fs::read_to_string(context.join("Containerfile")).unwrap();
        assert!(
            steps.starts_with("FROM docker.io/library/debian@sha256:"),
            "{steps}"
        );
        let calls = fs::read_to_string(&log).unwrap();
        assert!(calls.contains("--remote=false pull docker.io/library/debian@sha256:"));
        assert!(calls.contains("io.mios.agent-apps.members=opencode -t localhost/mios-agent-apps:"));
        assert!(
            calls
                .lines()
                .all(|call| call.starts_with("--remote=false ")),
            "{calls}"
        );
        let given = fs::read_to_string(dir.join("env")).unwrap();
        assert!(
            !given.contains("CARGO"),
            "the engine got the caller's environment"
        );
        assert_eq!(
            fs::read_dir(dir)
                .unwrap()
                .filter(|x| {
                    x.as_ref()
                        .unwrap()
                        .file_name()
                        .to_string_lossy()
                        .starts_with("mios-agent-apps-")
                })
                .count(),
            0,
            "the build directory was left"
        );

        // Growing an image: only from an exact build of a part of the selection.
        fs::remove_dir_all(&context).unwrap();
        let prior = plan(&cfg, "copilot", arch).unwrap();
        let version = prior["apps"][0]["version"].as_str().unwrap();
        fs::write(dir.join("recipe"), recipe_hash(&cfg, &prior, true).unwrap()).unwrap();
        fs::write(dir.join("installed"), format!("{version}:{arch}")).unwrap();
        let image = format!("sha256:{}", "e".repeat(64));
        let grown = |select: &str, image: &str, from: &str| BuildArgs {
            parent_image: Some(image.into()),
            parent_selection: Some(from.into()),
            storage_config: None,
            ..args(select, true)
        };
        refused(
            &grown("copilot,opencode", "latest", "copilot"),
            "immutable parent image ID",
        );
        refused(
            &grown("copilot,opencode", &image, "vibe"),
            "parent plan is not admitted",
        );
        refused(
            &grown("copilot,opencode", &image, "claude"),
            "recipe label mismatch",
        );
        refused(
            &grown("opencode", &image, "copilot"),
            "not an exact package subset",
        );
        refused(&grown("copilot", &image, "copilot"), "no new apps");
        fs::write(dir.join("installed"), "0:amd64").unwrap();
        refused(
            &grown("copilot,opencode", &image, "copilot"),
            "version/arch mismatch",
        );
        fs::write(dir.join("installed"), format!("{version}:{arch}")).unwrap();
        go(&grown("copilot,opencode", &image, "copilot"), 1000).unwrap();
        let steps = fs::read_to_string(context.join("Containerfile")).unwrap();
        assert!(
            steps.starts_with(&format!("FROM {image}\nUSER 0:0\nRUN ")),
            "{steps}"
        );
        assert_eq!(fs::read_dir(context.join("packages")).unwrap().count(), 1);
    }
}

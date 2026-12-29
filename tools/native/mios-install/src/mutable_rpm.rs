// AI-hint: Prepare exact MiOS RPM transactions against a private target RPM database; never execute a live RPM transaction.
// AI-related: mutable.rs, usr/share/doc/mios/concepts/deploy-model.md
// AI-functions: plan, prepare, check_transaction
use crate::mutable::{self as m, Result};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
const DNF_STATE_FILES: &[&str] = &[
    "system.toml",
    "groups.toml",
    "modules.toml",
    "environments.toml",
    "packages.toml",
    "nevras.toml",
];
/// Public package/group reason state only; never copy transaction history.
pub fn dnf_state(root: &Path) -> Result<Value> {
    let mut state = BTreeMap::new();
    for name in DNF_STATE_FILES {
        let path = m::leaf(root, &format!("usr/lib/sysimage/libdnf5/{name}"))?;
        match fs::symlink_metadata(&path) {
            Ok(meta) if meta.is_file() => {
                state.insert(*name, Some(m::sha(&path)?));
            }
            Ok(_) => return Err("DNF state must contain regular files".into()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                state.insert(*name, None);
            }
            Err(error) => return Err(error.into()),
        }
    }
    Ok(json!(state))
}

fn token(v: &str) -> Result<&str> {
    // RPM versions use `~` (pre-release) and `^` (snapshot); neither is a
    // shell or dnf glob character, and arguments never pass through a shell.
    if v.is_empty()
        || v.starts_with('-')
        || !v
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._+:-~^".contains(&b))
    {
        return Err("invalid RPM identity token".into());
    }
    Ok(v)
}
pub fn nevra(p: &Value) -> Result<String> {
    Ok(format!(
        "{}-{}.{}",
        token(m::s(p, "name")?)?,
        token(m::s(p, "evr")?)?,
        token(m::s(p, "arch")?)?
    ))
}
fn normalized_nevra(v: &str) -> String {
    v.replacen("-0:", "-", 1)
}
fn tree_hash(path: &Path) -> Result<Value> {
    if !path.is_dir() || path.is_symlink() {
        return Err("input must be real directory".into());
    }
    let mut out = BTreeMap::new();
    let mut allowed_keys = BTreeSet::new();
    let declaration = path.join("trusted-keys.json");
    if declaration.exists() {
        let data = m::doc(&declaration)?;
        for key in m::array(&data["keys"])? {
            let name = m::relative(m::s(key, "file")?)?;
            if name.contains('/') {
                return Err("trusted key must be sibling file".into());
            }
            allowed_keys.insert(name.to_owned());
        }
    }
    for entry in fs::read_dir(path)? {
        let p = entry?.path();
        let meta = fs::symlink_metadata(&p)?;
        if !meta.is_file() {
            return Err("repository inputs must be regular files only".into());
        }
        let name = p.file_name().ok_or("name")?.to_str().ok_or("UTF8 name")?;
        m::relative(name)?;
        if !name.ends_with(".repo") && name != "trusted-keys.json" && !allowed_keys.contains(name) {
            return Err("repository directory contains unreviewed non-repository input".into());
        }
        if name.ends_with(".repo") {
            for line in fs::read_to_string(&p)?.lines() {
                if let Some((key, value)) = line.split_once('=') {
                    let key = key.trim().to_ascii_lowercase();
                    if [
                        "username",
                        "password",
                        "proxy_username",
                        "proxy_password",
                        "sslclientkey",
                        "proxy_sslclientkey",
                    ]
                    .contains(&key.as_str())
                        && !value.trim().is_empty()
                    {
                        return Err("repository credentials must not enter release inputs".into());
                    }
                    if let Some((_, tail)) = value.split_once("://") {
                        if tail.split('/').next().unwrap_or("").contains('@') {
                            return Err("repository URL contains credentials".into());
                        }
                    }
                }
            }
        }
        out.insert(name.to_owned(), m::sha(&p)?);
    }
    if out.is_empty() {
        return Err("empty repository inputs".into());
    }
    Ok(json!(out))
}
fn workspace_path(p: &Path) -> Result<PathBuf> {
    if !p.is_absolute() || p == Path::new("/") || p.components().count() < 3 || p.exists() {
        return Err("workspace must be new absolute private directory".into());
    }
    let parent = p.parent().ok_or("workspace parent")?.canonicalize()?;
    Ok(parent.join(p.file_name().ok_or("workspace name")?))
}
pub fn plan(
    manifest: &Value,
    live: &Value,
    workspace: &Path,
    repos: &Path,
    snapshot: &Path,
) -> Result<Value> {
    if manifest["scope"] != "full-image-owned-files-and-rpm" || live["bootc"] == true {
        return Err("RPM preparation requires full artifact and mutable host".into());
    }
    let desired = m::array(&manifest["packages"])?;
    if m::enforcement_change(desired, m::array(&live["packages"])?) {
        return Err(m::ENFORCEMENT_HOLD.into());
    }
    if desired.is_empty() {
        return Err("empty desired package set".into());
    }
    let target = m::s(&manifest["abi"], "release")?.parse::<u32>()?;
    let current = m::s(&live["abi"], "release")?.parse::<u32>()?;
    if target < current || target > current + 2 {
        return Err("unsupported Fedora major-release direction/distance".into());
    }
    let workspace = workspace_path(workspace)?;
    let repos = repos.canonicalize()?;
    let snapshot = snapshot.canonicalize()?;
    let receipt = m::doc(&snapshot.join("inventory.json"))?;
    if receipt["packages"] != live["packages"]
        || receipt["hardware_package_owners"] != live["hardware_package_owners"]
        || receipt["host_id"] != live["host_id"]
        || receipt["abi"] != live["abi"]
        || receipt["dnf_state"] != live["dnf_state"]
        || receipt["dnf_state"] != dnf_state(&snapshot.join("rootfs"))?
    {
        return Err("RPM snapshot does not match target inventory".into());
    }
    let db = snapshot.join("rootfs/usr/lib/sysimage/rpm/rpmdb.sqlite");
    if db.is_symlink() || !db.is_file() {
        return Err("snapshot needs standalone SQLite RPM database".into());
    }
    // Any rpm query leaves an empty WAL beside the database; only a WAL that
    // still holds frames means the database file alone is incomplete.
    if let Ok(wal) = fs::symlink_metadata(db.with_file_name("rpmdb.sqlite-wal")) {
        if !wal.is_file() || wal.len() != 0 {
            return Err("snapshot must be SQLite backup, not live WAL copy".into());
        }
    }
    if m::rpm_inventory(&snapshot.join("rootfs"))? != live["packages"] {
        return Err("snapshot RPM query differs from inventory".into());
    }
    let mut protected: BTreeSet<String> = m::array(&live["packages"])?
        .iter()
        .filter_map(|p| p["name"].as_str())
        .filter(|n| m::protected_package(n) || n.starts_with("ps5-"))
        .map(str::to_owned)
        .collect();
    // A read-only inventory may additionally identify custom hardware owners by
    // rpm -qf of /boot, modules, firmware and /usr/local helpers.
    if let Some(owners) = live["hardware_package_owners"].as_array() {
        for p in owners {
            protected.insert(token(p.as_str().ok_or("hardware owner")?)?.to_owned());
        }
    }
    for p in desired {
        if m::protected_package(m::s(p, "name")?) {
            protected.insert(m::s(p, "name")?.to_owned());
        }
    }
    // Exclude unchanged cohort members even from incidental solver changes.
    protected.extend(m::ENFORCEMENT_RPMS.map(str::to_owned));
    let required: Vec<Value> = desired
        .iter()
        .filter(|p| !protected.contains(p["name"].as_str().unwrap_or("")))
        .cloned()
        .collect();
    let stage = workspace.join("installroot");
    let mut common = vec![
        "dnf5".to_owned(),
        "--no-plugins".into(),
        "--assumeyes".into(),
        format!("--installroot={}", stage.display()),
        format!("--releasever={target}"),
        format!("--config={}", workspace.join("dnf.conf").display()),
        format!("--setopt=reposdir={}", workspace.join("repos").display()),
        format!("--setopt=varsdir={}", workspace.join("vars").display()),
        format!("--setopt=cachedir={}", workspace.join("cache").display()),
        format!(
            "--setopt=system_cachedir={}",
            workspace.join("cache").display()
        ),
        format!("--setopt=logdir={}", workspace.join("log").display()),
        "--setopt=*.gpgcheck=true".into(),
        "--setopt=*.gpgkey=".into(),
        "--setopt=*.sslverify=true".into(),
        "--setopt=localpkg_gpgcheck=true".into(),
        "--setopt=install_weak_deps=false".into(),
        "--setopt=best=true".into(),
        // A reviewed .repo may not silently drop itself or broken packages.
        "--setopt=skip_unavailable=false".into(),
        "--setopt=skip_broken=false".into(),
        "--setopt=*.skip_if_unavailable=false".into(),
        "--setopt=keepcache=true".into(),
        "--setopt=max_parallel_downloads=1".into(),
    ];
    if !protected.is_empty() {
        common.push(format!(
            "--exclude={}",
            protected.iter().cloned().collect::<Vec<_>>().join(",")
        ));
    }
    let cross = target != current;
    let mut solve = common.clone();
    if cross {
        solve.extend(["system-upgrade".into(), "download".into()]);
    } else {
        solve.extend([
            "install".into(),
            format!("--store={}", workspace.join("transaction").display()),
        ]);
        for p in &required {
            solve.push(nevra(p)?);
        }
    }
    let mut availability = common.clone();
    availability.extend([
        "repoquery".into(),
        "--available".into(),
        "--queryformat=%{name}\t%{arch}\t%{epoch}:%{version}-%{release}\n".into(),
    ]);
    for p in &required {
        availability.push(nevra(p)?);
    }
    Ok(
        json!({"schema":1,"kind":"mios-private-rpm-preparation","ready":true,"target_writes":false,"automatic_reboot":false,"host_id":live["host_id"],"manifest_sha256":m::hash(manifest)?,"inventory_sha256":m::hash(live)?,"release_commit":manifest["release_commit"],"image_digest":manifest["image_digest"],"source_release":current,"target_release":target,"phase":if cross{"fedora-system-upgrade-download"}else{"exact-image-package-store"},"workspace":workspace,"repos":repos,"repos_sha256":tree_hash(&repos)?,"snapshot":snapshot,"snapshot_db_sha256":m::sha(&db)?,"dnf_state":live["dnf_state"],"installed":live["packages"],"image_packages":manifest["packages"],"required":required,"protected_packages":protected,"availability_command":availability,"solve_command":solve,"prerequisites":if cross{json!(["Current Fedora release fully updated and reviewed","Storage stability and power continuity reviewed before offline activation","After supported offline major upgrade, repeat exact-image package preparation using fresh RPM inventory"])}else{json!([])},"activation":if cross{"separately coordinate supported dnf5 system-upgrade on target; do not copy private installroot offline state"}else{"review stored transaction and package hashes; separately coordinate dnf5 replay on target with unchanged RPM inventory"},"reboots":[]}),
    )
}
fn strings(v: &Value) -> Result<Vec<String>> {
    m::array(v)?
        .iter()
        .map(|v| Ok(v.as_str().ok_or("command argument")?.to_owned()))
        .collect()
}
pub fn check_transaction(transaction: &Value, plan: &Value) -> Result<Value> {
    if transaction["version"] != "1.0" {
        return Err("unsupported DNF stored transaction schema".into());
    }
    for k in ["groups", "environments"] {
        if transaction[k].as_array().is_some_and(|v| !v.is_empty()) {
            return Err("unreviewed group/environment transaction".into());
        }
    }
    let required: BTreeMap<String, &Value> = m::array(&plan["required"])?
        .iter()
        .map(|p| Ok((normalized_nevra(&nevra(p)?), p)))
        .collect::<Result<_>>()?;
    let installed: BTreeMap<String, &Value> = m::array(&plan["installed"])?
        .iter()
        .filter(|p| p["name"] != "gpg-pubkey")
        .map(|p| Ok((normalized_nevra(&nevra(p)?), p)))
        .collect::<Result<_>>()?;
    let protected: BTreeSet<&str> = m::array(&plan["protected_packages"])?
        .iter()
        .map(|p| p.as_str().ok_or_else(|| "protected package".into()))
        .collect::<Result<_>>()?;
    let empty = Vec::new();
    let rpms = transaction["rpms"].as_array().unwrap_or(&empty);
    let mut inbound = BTreeSet::new();
    let mut outbound = Vec::new();
    for rpm in rpms {
        let n = normalized_nevra(m::s(rpm, "nevra")?);
        let action = m::s(rpm, "action")?;
        let package = required
            .get(&n)
            .or_else(|| installed.get(&n))
            .ok_or_else(|| format!("transaction contains non-image NEVRA: {n}"))?;
        // Independently reject stale or edited plans, including same-NEVRA
        // reinstalls that still execute the daemon restart scriptlet.
        let name = m::s(package, "name")?;
        if m::ENFORCEMENT_RPMS.contains(&name) {
            return Err(m::ENFORCEMENT_HOLD.into());
        }
        if protected.contains(name) {
            return Err(format!("transaction touches protected package: {n}").into());
        }
        match action {
            "Install" | "Upgrade" | "Downgrade" | "Reinstall" => {
                if !required.contains_key(&n) {
                    return Err(format!("incoming version differs from image: {n}").into());
                }
                inbound.insert(n);
            }
            "Replaced" => {
                if !installed.contains_key(&n) {
                    return Err("replaced package was not installed".into());
                }
                outbound.push(*package);
            }
            "Reason Change" => {}
            _ => return Err(format!("unreviewed RPM action: {action}").into()),
        }
    }
    for old in outbound {
        let paired = inbound
            .iter()
            .filter_map(|n| required.get(n))
            .any(|new| new["name"] == old["name"] && new["arch"] == old["arch"]);
        if !paired {
            return Err(format!("unpaired package removal: {}", nevra(old)?).into());
        }
    }
    let missing: Vec<_> = required
        .keys()
        .filter(|n| !installed.contains_key(*n) && !inbound.contains(*n))
        .cloned()
        .collect();
    if plan["phase"] == "exact-image-package-store" && !missing.is_empty() {
        return Err("stored transaction omits required image packages".into());
    }
    Ok(
        json!({"incoming":inbound,"pending_exact_image_packages":missing,"protected_untouched":true,"deletions":[]}),
    )
}
fn import_reviewed_keys(repositories: &Path, workspace: &Path) -> Result<Vec<String>> {
    let declaration = repositories.join("trusted-keys.json");
    if !declaration.exists() {
        return Ok(Vec::new());
    }
    let document = m::doc(&declaration)?;
    if document["schema"] != 1 {
        return Err("unsupported trusted-key declaration".into());
    }
    let home = workspace.join("gnupg");
    fs::create_dir(&home)?;
    fs::set_permissions(&home, fs::Permissions::from_mode(0o700))?;
    let mut imported = Vec::new();
    for entry in m::array(&document["keys"])? {
        let name = m::relative(m::s(entry, "file")?)?;
        if name.contains('/') {
            return Err("trusted public key must be a sibling file".into());
        }
        let key = repositories.join(name);
        if key.is_symlink() || m::sha(&key)? != m::s(entry, "sha256")? {
            return Err("reviewed public key hash changed".into());
        }
        let expected = m::s(entry, "fingerprint")?.to_ascii_uppercase();
        if ![40, 64].contains(&expected.len()) || !expected.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err("public key needs full pinned fingerprint".into());
        }
        let shown = m::run(&[
            "gpg".into(),
            "--batch".into(),
            "--no-options".into(),
            "--homedir".into(),
            home.display().to_string(),
            "--with-colons".into(),
            "--show-keys".into(),
            key.display().to_string(),
        ])?;
        let mut primary = Vec::new();
        let mut pending = false;
        for line in shown.lines() {
            let columns: Vec<_> = line.split(':').collect();
            match columns.first().copied().unwrap_or("") {
                "sec" | "ssb" => {
                    return Err("private signing material must never enter release inputs".into())
                }
                "pub" => pending = true,
                "sub" => pending = false,
                "fpr" if pending => {
                    primary.push(
                        columns
                            .get(9)
                            .ok_or("key fingerprint missing")?
                            .to_ascii_uppercase(),
                    );
                    pending = false;
                }
                _ => {}
            }
        }
        // --show-keys may display the public view of a secret packet, so also
        // reject secret packet types before importing anything into the RPMDB.
        let packets = m::run(&[
            "gpg".into(),
            "--batch".into(),
            "--no-options".into(),
            "--homedir".into(),
            home.display().to_string(),
            "--list-packets".into(),
            key.display().to_string(),
        ])?;
        if packets.contains(":secret key packet:") || packets.contains(":secret sub key packet:") {
            return Err("private signing material must never enter release inputs".into());
        }
        if primary != vec![expected.clone()] {
            return Err("public key fingerprint differs from reviewed identity".into());
        }
        m::run(&[
            "rpmkeys".into(),
            "--root".into(),
            workspace.join("installroot").display().to_string(),
            "--import".into(),
            key.display().to_string(),
        ])?;
        imported.push(expected);
    }
    Ok(imported)
}

/// True only when `rpmkeys --checksig --verbose` reports a verified OpenPGP
/// signature. RPM 4 prints "Header V4 RSA/SHA256 Signature, key ID ...: OK";
/// RPM 6 prints "Header OpenPGP V4 RSA/SHA256 signature, key fingerprint:
/// ...: OK". Digest-only lines never count as a signature.
pub fn signature_verified(output: &str) -> bool {
    output.lines().any(|line| {
        let line = line.trim_end();
        let lower = line.to_ascii_lowercase();
        lower.contains(" signature") && !lower.contains(" digest") && line.ends_with(": OK")
    })
}
fn verify_rpm_signature(root: &Path, package: &Path) -> Result<()> {
    let signature = m::run(&[
        "rpmkeys".into(),
        "--root".into(),
        root.display().to_string(),
        "--checksig".into(),
        "--verbose".into(),
        package.display().to_string(),
    ])?;
    // rpmkeys can return success for an unsigned RPM whose digests are valid.
    if !signature_verified(&signature) {
        return Err("RPM is unsigned or lacks a verified signature".into());
    }
    Ok(())
}

/// Every incoming package of a stored transaction must name a downloaded RPM
/// inside the private workspace, so none can bypass signature verification.
pub fn stored_package_paths(
    stored: &Value,
    transaction: &Path,
    workspace: &Path,
) -> Result<Vec<PathBuf>> {
    let mut paths = Vec::new();
    for item in stored["rpms"].as_array().into_iter().flatten() {
        let incoming = matches!(
            item["action"].as_str(),
            Some("Install" | "Upgrade" | "Downgrade" | "Reinstall")
        );
        let Some(path) = item["package_path"].as_str() else {
            if incoming {
                return Err(format!(
                    "incoming package has no downloaded RPM path: {}",
                    item["nevra"]
                )
                .into());
            }
            continue;
        };
        let p = if Path::new(path).is_absolute() {
            PathBuf::from(path)
        } else {
            transaction.parent().ok_or("transaction parent")?.join(path)
        };
        let p = p.canonicalize()?;
        if !p.starts_with(workspace) || p.extension().is_none_or(|s| s != "rpm") {
            return Err("stored package path escapes workspace".into());
        }
        paths.push(p);
    }
    Ok(paths)
}
pub fn prepare(plan: &Value) -> Result<Value> {
    if plan["schema"] != 1
        || plan["kind"] != "mios-private-rpm-preparation"
        || plan["target_writes"] != false
    {
        return Err("unsupported RPM plan".into());
    }
    let workspace = workspace_path(Path::new(m::s(plan, "workspace")?))?;
    let repos = Path::new(m::s(plan, "repos")?);
    let snapshot = Path::new(m::s(plan, "snapshot")?);
    if tree_hash(repos)? != plan["repos_sha256"]
        || m::sha(&snapshot.join("rootfs/usr/lib/sysimage/rpm/rpmdb.sqlite"))?
            != m::s(plan, "snapshot_db_sha256")?
    {
        return Err("RPM preparation inputs changed".into());
    }
    // Regenerate executable arguments from bound data. Never execute arbitrary
    // commands supplied in a JSON plan, including malicious --installroot=/.
    let fake_manifest = json!({"scope":"full-image-owned-files-and-rpm","packages":plan["image_packages"],"abi":{"release":plan["target_release"].to_string()},"release_commit":plan["release_commit"],"image_digest":plan["image_digest"]});
    let inventory = m::doc(&snapshot.join("inventory.json"))?;
    if inventory["host_id"] != plan["host_id"]
        || inventory["packages"] != plan["installed"]
        || inventory["abi"]["release"]
            .as_str()
            .and_then(|v| v.parse::<u64>().ok())
            != plan["source_release"].as_u64()
        || inventory["dnf_state"] != plan["dnf_state"]
    {
        return Err("snapshot identity differs from reviewed RPM plan".into());
    }
    let expected = self::plan(&fake_manifest, &inventory, &workspace, repos, snapshot)?;
    if expected["required"] != plan["required"]
        || expected["installed"] != plan["installed"]
        || expected["phase"] != plan["phase"]
        || expected["activation"] != plan["activation"]
        || expected["solve_command"] != plan["solve_command"]
        || expected["availability_command"] != plan["availability_command"]
        || expected["protected_packages"] != plan["protected_packages"]
    {
        return Err("RPM plan executable arguments changed".into());
    }
    fs::create_dir(&workspace)?;
    fs::set_permissions(&workspace, fs::Permissions::from_mode(0o700))?;
    for name in [
        "repos",
        "vars",
        "cache",
        "log",
        "installroot/usr/lib/sysimage/rpm",
    ] {
        fs::create_dir_all(workspace.join(name))?;
    }
    fs::copy(
        snapshot.join("rootfs/usr/lib/sysimage/rpm/rpmdb.sqlite"),
        workspace.join("installroot/usr/lib/sysimage/rpm/rpmdb.sqlite"),
    )?;
    for (name, digest) in m::object(&plan["dnf_state"])? {
        if !digest.is_null() {
            let relative = format!("usr/lib/sysimage/libdnf5/{name}");
            let destination = workspace.join("installroot").join(&relative);
            fs::create_dir_all(destination.parent().ok_or("DNF state parent")?)?;
            fs::copy(m::leaf(&snapshot.join("rootfs"), &relative)?, destination)?;
        }
    }
    for name in m::object(&plan["repos_sha256"])?.keys() {
        fs::copy(
            repos.join(name),
            workspace.join("repos").join(m::relative(name)?),
        )?;
    }
    // The inputs were hashed before copying; bind the private copies too so a
    // change between the check and the copy cannot enter the workspace.
    if tree_hash(&workspace.join("repos"))? != plan["repos_sha256"]
        || m::sha(&workspace.join("installroot/usr/lib/sysimage/rpm/rpmdb.sqlite"))?
            != m::s(plan, "snapshot_db_sha256")?
    {
        return Err("copied RPM preparation inputs differ from the reviewed plan".into());
    }
    for (name, digest) in m::object(&plan["dnf_state"])? {
        if !digest.is_null() {
            let copy = workspace
                .join("installroot/usr/lib/sysimage/libdnf5")
                .join(m::relative(name)?);
            if digest.as_str() != Some(m::sha(&copy)?.as_str()) {
                return Err("copied DNF state differs from the reviewed plan".into());
            }
        }
    }
    fs::write(
        workspace.join("dnf.conf"),
        "[main]\ngpgcheck=True\nlocalpkg_gpgcheck=True\nsslverify=True\nplugins=False\n",
    )?;
    m::atomic_json(&workspace.join("plan.json"), plan)?;
    let imported_keys = import_reviewed_keys(&workspace.join("repos"), &workspace)?;
    let availability = m::run(&strings(&plan["availability_command"])?)?;
    let mut available = BTreeSet::new();
    for line in availability.lines() {
        let cols: Vec<_> = line.split('\t').collect();
        if cols.len() == 3 {
            available.insert(normalized_nevra(&nevra(
                &json!({"name":cols[0],"arch":cols[1],"evr":cols[2]}),
            )?));
        }
    }
    let mut unavailable = Vec::new();
    for p in m::array(&plan["required"])? {
        if !available.contains(&normalized_nevra(&nevra(p)?))
            && !m::array(&plan["installed"])?.contains(p)
        {
            unavailable.push(nevra(p)?);
        }
    }
    m::atomic_json(
        &workspace.join("availability.json"),
        &json!({"available":available,"unavailable":unavailable}),
    )?;
    if !unavailable.is_empty() {
        return Err(format!(
            "{} exact image RPMs unavailable; see private availability.json",
            unavailable.len()
        )
        .into());
    }
    let output = m::run(&strings(&plan["solve_command"])?)?;
    fs::write(workspace.join("dnf-prepare.log"), output)?;
    let transaction = if plan["phase"] == "fedora-system-upgrade-download" {
        workspace.join("installroot/usr/lib/sysimage/libdnf5/offline/transaction.json")
    } else {
        workspace.join("transaction/transaction.json")
    };
    let stored = m::doc(&transaction)?;
    let checked = check_transaction(&stored, plan)?;
    let mut packages = BTreeMap::new();
    for p in stored_package_paths(&stored, &transaction, &workspace)? {
        // --store downloads but does not itself run the RPM signature test.
        // Explicit signature verification uses the copied target trust DB.
        verify_rpm_signature(&workspace.join("installroot"), &p)?;
        packages.insert(
            p.strip_prefix(&workspace)?.display().to_string(),
            m::sha(&p)?,
        );
    }
    let receipt = json!({"schema":1,"prepared":true,"target_writes":false,"activated":false,"plan_sha256":m::hash(plan)?,"transaction_path":transaction,"transaction_sha256":m::sha(&transaction)?,"packages_sha256":packages,"trusted_key_fingerprints":imported_keys,"verification":checked,"next_step":expected["activation"]});
    m::atomic_json(&workspace.join("receipt.json"), &receipt)?;
    Ok(receipt)
}

#[cfg(test)]
mod key_tests {
    use super::*;
    #[test]
    fn signature_output_of_rpm4_and_rpm6_is_recognised() {
        let rpm6 = "/w/p.rpm:\n    Header OpenPGP V4 RSA/SHA256 signature, key fingerprint: 36f612dcf27f7d1a48a835e4dbfcf71c6d9f90a6: OK\n    Header SHA256 digest: OK\n    Payload SHA256 digest: OK\n";
        let rpm4 = "/w/p.rpm:\n    Header V4 RSA/SHA256 Signature, key ID 6d9f90a6: OK\n    Header SHA256 digest: OK\n    V4 RSA/SHA256 Signature, key ID 6d9f90a6: OK\n    MD5 digest: OK\n";
        let digests = "/w/p.rpm:\n    Header SHA256 digest: OK\n    Payload SHA256 digest: OK\n";
        let nokey = "/w/p.rpm:\n    Header OpenPGP V4 RSA/SHA256 signature, key ID dbfcf71c6d9f90a6: NOKEY\n    Header SHA256 digest: OK\n";
        assert!(signature_verified(rpm6));
        assert!(signature_verified(rpm4));
        assert!(!signature_verified(digests));
        assert!(!signature_verified(nokey));
    }
    #[test]
    fn unsigned_rpm_digest_success_is_not_signature_success() {
        let temp = tempfile::tempdir().expect("fixture");
        let spec = temp.path().join("fixture.spec");
        fs::write(&spec, "Name: mios-unsigned-fixture\nVersion: 1\nRelease: 1\nSummary: Isolated signature negative control\nLicense: MIT\nBuildArch: noarch\n%description\nFixture\n%install\nmkdir -p %{buildroot}/usr/share/mios-unsigned-fixture\necho fixture > %{buildroot}/usr/share/mios-unsigned-fixture/data\n%files\n/usr/share/mios-unsigned-fixture/data\n").expect("spec");
        m::run(&[
            "rpmbuild".into(),
            "-bb".into(),
            "--define".into(),
            format!("_topdir {}", temp.path().display()),
            spec.display().to_string(),
        ])
        .expect("isolated RPM build");
        let package = temp
            .path()
            .join("RPMS/noarch/mios-unsigned-fixture-1-1.noarch.rpm");
        let root = temp.path().join("root");
        fs::create_dir_all(root.join("usr/lib/sysimage/rpm")).expect("root");
        assert!(verify_rpm_signature(&root, &package).is_err());
    }
    #[test]
    fn public_key_pin_import_and_secret_rejection() {
        let temp = tempfile::tempdir().expect("fixture");
        let source = temp.path().join("signer");
        fs::create_dir(&source).expect("signer");
        fs::set_permissions(&source, fs::Permissions::from_mode(0o700)).expect("mode");
        m::run(&[
            "gpg".into(),
            "--homedir".into(),
            source.display().to_string(),
            "--batch".into(),
            "--pinentry-mode".into(),
            "loopback".into(),
            "--passphrase".into(),
            "".into(),
            "--quick-generate-key".into(),
            "MiOS Fixture <fixture@example.invalid>".into(),
            "ed25519".into(),
            "sign".into(),
            "0".into(),
        ])
        .expect("isolated signer");
        let listing = m::run(&[
            "gpg".into(),
            "--homedir".into(),
            source.display().to_string(),
            "--with-colons".into(),
            "--list-keys".into(),
        ])
        .expect("public metadata");
        let fingerprint = listing
            .lines()
            .find(|l| l.starts_with("fpr:"))
            .expect("fpr")
            .split(':')
            .nth(9)
            .expect("fpr value")
            .to_owned();
        let public = m::run(&[
            "gpg".into(),
            "--homedir".into(),
            source.display().to_string(),
            "--armor".into(),
            "--export".into(),
            fingerprint.clone(),
        ])
        .expect("public export");
        let repositories = temp.path().join("repos");
        fs::create_dir(&repositories).expect("repos");
        let key = repositories.join("fixture.asc");
        fs::write(&key, public).expect("public key");
        let declaration = json!({"schema":1,"keys":[{"file":"fixture.asc","sha256":m::sha(&key).expect("sha"),"fingerprint":fingerprint}]});
        m::atomic_json(&repositories.join("trusted-keys.json"), &declaration).expect("declaration");
        let workspace = temp.path().join("work");
        fs::create_dir_all(workspace.join("installroot/usr/lib/sysimage/rpm")).expect("workspace");
        assert_eq!(
            import_reviewed_keys(&repositories, &workspace).expect("public import"),
            vec![fingerprint.clone()]
        );
        let mut wrong = declaration.clone();
        wrong["keys"][0]["fingerprint"] = json!("A".repeat(fingerprint.len()));
        m::atomic_json(&repositories.join("trusted-keys.json"), &wrong).expect("wrong pin");
        let wrong_workspace = temp.path().join("wrong");
        fs::create_dir(&wrong_workspace).expect("workspace");
        assert!(import_reviewed_keys(&repositories, &wrong_workspace).is_err());
        let secret = m::run(&[
            "gpg".into(),
            "--homedir".into(),
            source.display().to_string(),
            "--batch".into(),
            "--pinentry-mode".into(),
            "loopback".into(),
            "--passphrase".into(),
            "".into(),
            "--armor".into(),
            "--export-secret-keys".into(),
            fingerprint,
        ])
        .expect("synthetic fixture secret");
        fs::write(&key, secret).expect("synthetic secret fixture");
        let mut forbidden = declaration;
        forbidden["keys"][0]["sha256"] = json!(m::sha(&key).expect("sha"));
        m::atomic_json(&repositories.join("trusted-keys.json"), &forbidden)
            .expect("secret declaration");
        let forbidden_workspace = temp.path().join("forbidden");
        fs::create_dir(&forbidden_workspace).expect("workspace");
        assert!(import_reviewed_keys(&repositories, &forbidden_workspace).is_err());
        assert!(!forbidden_workspace.join("installroot").exists());
    }
}

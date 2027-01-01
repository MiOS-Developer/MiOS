// AI-hint: Tests of USB media, disks and unattended install files, as one table of cases.
// AI-related: src/mios-rs/mios-tests/src/support.rs, installation/field-image.sh, installation/stage-mios-repo.sh, installation/mios-common.sh, tools/install.sh, field/loopback.cfg, usr/share/mios/ventoy/mios-kickstart.cfg, tools/windows/Export-MiOSDrivers.ps1, usr/share/mios/mios.toml
use crate::support::*;
use serde_json::{json, Value};
use std::{
    error::Error,
    fs,
    io::{BufRead, BufReader, Write},
    net::TcpListener,
    path::{Path, PathBuf},
    thread,
};

type Got<T> = Result<T, Box<dyn Error>>;

const SSOT: &str = "usr/share/mios/mios.toml";
const FIELD_IMAGE: &str = "installation/field-image.sh";
const KICKSTART: &str = "usr/share/mios/ventoy/mios-kickstart.cfg";
const OCI_KS: &str = "usr/share/mios/ventoy/mios-oci-install.ks";
const EFI_PROGRAM: &str = "/usr/lib/systemd/boot/efi/systemd-bootx64.efi";

fn word(path: &str) -> &'static str {
    let path: Vec<_> = path.split('.').collect();
    setting(&path).as_str().unwrap()
}
fn words(value: &'static toml::Value) -> impl Iterator<Item = &'static str> {
    let list = value.as_array().unwrap();
    list.iter().map(|word| word.as_str().unwrap())
}
fn like(text: &str, pattern: &str) -> bool {
    regex::Regex::new(pattern).unwrap().is_match(text)
}
/// The values of these keys, one JSON value after the other.
fn pick(from: &Value, keys: &str) -> String {
    let keys = keys.split(' ').map(|key| from[key].to_string());
    keys.collect::<Vec<_>>().join(" ")
}
fn read(path: impl AsRef<Path>) -> Got<String> {
    let path = path.as_ref();
    fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()).into())
}
/// The file names in a folder, sorted, on one line.
fn names(dir: &Path) -> Got<String> {
    let names = run("ls").args(["-A".as_ref(), dir.as_os_str()]).ok()?;
    Ok(names.trim_end().replace('\n', " "))
}
/// The part of `whole` after `from` and before `to`.
fn between<'a>(whole: &'a str, from: &str, to: &str) -> &'a str {
    let tail = whole
        .split_once(from)
        .unwrap_or_else(|| panic!("no {from}"));
    tail.1.split_once(to).unwrap_or_else(|| panic!("no {to}")).0
}
/// A bash script in `dir`, stopping at the first error, that also finds /usr/sbin.
fn script(dir: &Path, text: &str) -> Run {
    let text = format!("set -euo pipefail; PATH+=:/usr/sbin; {text}");
    let run = run("bash").args(["-c", &text]).dir(dir);
    run.env("ROOT", repo()).env("MIOS_NO_COLOR", "1")
}

fn field_image(dir: &Path, args: &str) -> Run {
    script(dir, &format!("bash \"$ROOT/{FIELD_IMAGE}\" {args}"))
}
/// Makes programs that do nothing, for all that the image builder asks for but `real`.
fn image_programs(bin: &Path, real: &str) {
    let needs = regex::Regex::new(r"(?m)^\s*need ([a-z].*)$").unwrap();
    let needs = needs.captures_iter(text(FIELD_IMAGE));
    for tool in needs.flat_map(|list| list.extract::<1>().1[0].split(' ')) {
        if tool != real {
            stand_in(bin, tool, "#!/bin/sh\n");
        }
    }
}

/// Makes a small but complete OCI archive, and links every program but the mirror tools in farm/.
const STICK: &str = r#"
mkdir -p stick/MiOS-Repo/repos/{MiOS,mios-bootstrap} src no-volume farm oci/blobs/sha256
cp "$ROOT/usr/share/mios/mios.toml" stick/MiOS-Repo/
(IFS=:; find -L $PATH -maxdepth 1 -type f ! -name 'dnf*' ! -name 'pip*' ! -name flatpak \
    ! -name createrepo_c -exec ln -s -t farm {} +) 2>/dev/null || true
cd oci; echo ID=mios > os-release; tar cf layer os-release
blob() {
    sum=$(sha256sum "$1"); sum=${sum%% *}; cp "$1" "blobs/sha256/$sum"
    printf '"digest":"sha256:%s","size":%s' "$sum" "$(stat -c %s "$1")"
}
layer=$(blob layer)
echo '{"os":"linux","rootfs":{"type":"layers","diff_ids":["x"]}}' > config
echo "{\"schemaVersion\":2,\"config\":{$(blob config)},\"layers\":[{$layer}]}" > manifest
type='"mediaType":"application/vnd.oci.image.manifest.v1+json"'
echo "{\"schemaVersion\":2,\"manifests\":[{$type,$(blob manifest)}]}" > index.json
echo '{"imageLayoutVersion":"1.0.0"}' > oci-layout
tar cf ../mios.tar oci-layout index.json blobs"#;

/// A field drive as folders, and a PATH without the programs that would download packages.
struct Stick(tempfile::TempDir);
impl Stick {
    /// `built` names the results of a build to put in build/.
    fn new(built: &str) -> Got<Stick> {
        let stick = Stick(tempfile::tempdir()?);
        script(stick.0.path(), STICK).ok()?;
        stick.tool("blkid", "echo \"$*\" >> blkid.log; exit 2");
        stick.tool("podman", "exit 1");
        stick.tool("mios-install", r#"printf '%s\n' "$@""#);
        for file in built.split_whitespace() {
            write(&stick.at("build").join(file), "x");
        }
        Ok(stick)
    }
    fn at(&self, path: &str) -> PathBuf {
        self.0.path().join(path)
    }
    fn tool(&self, name: &str, body: &str) {
        let body = format!("#!/usr/bin/env bash\n{body}\n");
        stand_in(&self.at("bin"), name, &body);
    }
    /// Runs bash in the temporary folder; each volume is an environment name and a folder there.
    fn bash(&self, args: &[&str], volumes: &[(&str, &str)]) -> Run {
        let path = format!("{}:{}", self.at("bin").display(), self.at("farm").display());
        let run = run("bash").args(args).dir(self.0.path());
        // Without links: the calls it logs name files below it.
        let root = repo().canonicalize().unwrap();
        let run = run.env("PATH", path).env("ROOT", root);
        let volumes = volumes.iter();
        volumes.fold(run, |run, (name, dir)| run.env(name, self.at(dir)))
    }
    fn stage(&self, gigabytes: &str, extra: &str) -> Run {
        let go = format!(
            r#". "$ROOT/installation/mios-common.sh"; invoke_mios_stage "$PWD/stick" {extra} \
            --source-root src --min-disk-gb 512 --simulated-free-gb 100 --simulated-disk-gb"#
        );
        self.bash(&["-c", &format!("{go} {gigabytes}")], &[])
    }
    /// Puts the results of a build in build/; returns the archive.
    fn release(&self) -> Got<PathBuf> {
        for file in ["MiOS.iso", "MiOS-Xbox.iso"] {
            write(&self.at("build/iso").join(file), file);
        }
        let image = format!("build/oci-archive/mios-{}.tar", text("VERSION").trim());
        write(&self.at(&image), "");
        fs::copy(self.at("mios.tar"), self.at(&image))?;
        Ok(self.at(&image))
    }
    /// The volumes that blkid knows by a setting's label, and the folder where each is mounted.
    fn mounts(&self, volumes: &[(&str, &str)]) {
        let (mut devices, mut folders) = (String::new(), String::new());
        for (number, (label, folder)) in volumes.iter().enumerate() {
            let device = format!("/dev/fake{number}");
            devices += &format!("'-L {}') echo {device};;\n", word(label));
            if !folder.is_empty() {
                folders += &format!("*' {device}') echo '{}';;\n", self.at(folder).display());
            }
        }
        self.tool("blkid", &format!("case $* in\n{devices}*) exit 2;; esac"));
        self.tool("findmnt", &format!("case $* in\n{folders}*) exit 1;; esac"));
    }
    fn stage_repo(&self, extra: &str, volumes: &[(&str, &str)]) -> Run {
        let go = format!("bash \"$ROOT/installation/stage-mios-repo.sh\" {extra}");
        let run = self.bash(&["-c", &go], volumes);
        run.env("MIOS_BUILD_DIR", self.at("build"))
            .env("MIOS_STAGE_REPOS", "0")
    }
    fn manifest(&self) -> Got<Value> {
        let text = read(self.at("stick/MiOS-Data/manifest.json"))?;
        Ok(serde_json::from_str(&text)?)
    }
    /// The archive that tools/install.sh hands to mios-install.
    fn install_source(&self, volume: (&str, &str)) -> Got<PathBuf> {
        let go = r#"bash "$ROOT/tools/install.sh" --target-disk /dev/null --dry-run"#;
        let out = self.bash(&["-c", go], &[volume]).ok()?;
        Ok(between(&out, "--source\noci-archive:", "\n").into())
    }
    /// The package source that the kickstart's %pre finds, as Anaconda's include file.
    fn kickstart_pre(&self, volumes: &[(&str, &str)]) -> Got<String> {
        let start = "\n%pre --log=/tmp/mios-field-repo.log\n";
        let body = between(text(KICKSTART), start, "\n%end\n");
        has(text(KICKSTART), &["\n%include /tmp/mios-field-repo.ks\n"])?;
        has(body, &["${MIOS_KS_INCLUDE:-/tmp/mios-field-repo.ks}"])?;
        fs::remove_file(self.at("blkid.log")).ok();
        let none = [
            ("MIOS_KS_INCLUDE", "include.ks"),
            ("MIOS_KS_USB_MP", "no-volume"),
        ];
        self.bash(&["-c", body], &[&none, volumes].concat()).ok()?;
        let include = read(self.at("include.ks"))?;
        assert!(
            include.starts_with("# ") != include.contains("repo "),
            "{include}"
        );
        Ok(include)
    }
}
const REPO_MP: (&str, &str) = ("MIOS_KS_REPO_MP", "stick/MiOS-Repo");
const DATA_MP: (&str, &str) = ("MIOS_KS_DATA_MP", "stick/MiOS-Data");
/// A drive below the size for a data partition: its data is a folder on the Ventoy volume.
const SMALL_DRIVE: [(&str, &str); 2] = [
    ("field.repo_partition.label", "repo"),
    ("field.sysrescue.ar_source_label", "field"),
];
fn dnf_line(mirror: PathBuf) -> String {
    let mirror = mirror.display();
    format!("repo --name=mios-field --baseurl=file://{mirror} --cost=10\n")
}

/// Adds the rpms of a package set and of the sets it requires, each once.
fn add_rpms(set: &str, all: &mut Vec<&'static str>) {
    let table = setting(&["packages", set]);
    for needed in table.get("requires_sections").into_iter().flat_map(words) {
        add_rpms(needed, all);
    }
    for rpm in words(&table["pkgs"]) {
        if !all.contains(&rpm) {
            all.push(rpm);
        }
    }
}

/// Serves the files of `dir` on loopback, 404 for the rest.
fn serve(dir: PathBuf) -> Got<String> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let address = format!("http://{}", listener.local_addr()?);
    thread::spawn(move || {
        for mut client in listener.incoming().flatten() {
            let head = BufReader::new(&client).lines().map_while(Result::ok);
            let head: Vec<String> = head.take_while(|line| !line.is_empty()).collect();
            let path = head[0].split(' ').nth(1).unwrap_or("/");
            let (status, body) = match fs::read(dir.join(&path[1..])) {
                Ok(body) => ("200 OK", body),
                Err(_) => ("404 Not Found", b"no such file".to_vec()),
            };
            let size = body.len();
            write!(client, "HTTP/1.1 {status}\r\nContent-Length: {size}\r\n").ok();
            write!(client, "Connection: close\r\n\r\n").ok();
            client.write_all(&body).ok();
        }
    });
    Ok(address)
}

/// GRUB's commands in bash, acting on the folders of the current one. Each is named by its
/// label, or uuid-ID for a volume without one.
const GRUB: &str = r#"
set() { printf -v "${1%%=*}" %s "${1#*=}"; }
search() {
    local arg mode into want volume
    for arg; do case $arg in
        --set=*) into=${arg#*=} ;; --label | --file) mode=$arg ;; --*) ;; *) want=$arg ;;
    esac; done
    for volume in *; do
        if [[ $mode$want == "--label$volume" || $mode == --file && -f $volume$want ]]; then
            printf -v "$into" %s "$volume"; return 0
        fi
    done
    return 1
}
probe() {
    local value
    case $2$3 in --labeluuid-*) ;; --label*) value=$3 ;; --fs-uuid*) value=${3#uuid-} ;; esac
    printf -v "${1#--set=}" %s "$value"
}
loopback() { echo "$root$2"; }; initrd() { :; }; linux() { printf '%s\n' "$@"; }
"#;
/// What a menu entry starts on these volumes: the ISO, then the kernel and its options.
fn menu_entry(menu: &str, title: &str, volumes: &Path) -> Got<String> {
    let entry = between(menu, &format!("menuentry \"{title}\" {{\n"), "\n}");
    let entry = entry.replace("(loop)", "loop");
    let run = run("bash").args(["-c", &(GRUB.to_owned() + &entry)]);
    Ok(run.dir(volumes).ok()?)
}
/// The kickstart (inst.ks=) that the menu's rescue entry finds on these volumes.
fn boot_entry(menu: &str, volumes: &Path) -> Got<String> {
    let title = "Install MiOS from OCI archive (rescue: mios-install, offline)";
    let started = menu_entry(menu, title, volumes)?;
    Ok(between(&started, "\ninst.ks=", "\n").into())
}
/// Runs installation/stage-mios-repo.sh from `root` onto two mounted volumes.
fn stage_menu(root: &Path, repo_mp: &Path, data_mp: &Path) -> Run {
    let version = text("VERSION").trim();
    let archive = format!("build/oci-archive/mios-{version}.tar");
    write(&root.join(archive), "");
    write(&root.join("build/iso/MiOS.iso"), "");
    let run = script(repo(), "bash installation/stage-mios-repo.sh").env("MIOS_ROOT", root);
    let run = run
        .env("MIOS_REPO_MP", repo_mp)
        .env("MIOS_DATA_MP", data_mp);
    run.env("MIOS_STAGE_REPOS", "0")
}
fn menu_root() -> tempfile::TempDir {
    tree(&[SSOT, "VERSION", OCI_KS, "field/loopback.cfg"])
}
fn rendered(repo_label: &str) -> String {
    let menu = text("field/loopback.cfg").replace("@@REPO_LABEL@@", repo_label);
    menu.replace("@@DATA_LABEL@@", word("field.data_partition.label"))
}

/// Skips when a program or file that the image rows need is missing.
fn image_tools(more: &str) -> Check {
    let find = format!(
        "for tool in curl git jq mcopy mformat mkfs.vfat openssl sbsign sbverify sfdisk unzip \
         {more}; do command -v $tool >/dev/null || [[ -f $tool ]] || echo -n \" $tool\"; done"
    );
    let missing = script(repo(), &find).ok()?;
    if missing.is_empty() {
        return Ok(());
    }
    skip(format!("no{missing}"))
}

/// Keys, certificates and a release of the memory test signed by $SIGNER, then its image.
const MEMTEST: &str = r#"
[[ -f good.cer ]] || for name in good other; do
    openssl req -x509 -newkey rsa:2048 -nodes -subj "/CN=$name" \
        -keyout $name.key -out $name.pem 2>/dev/null
    openssl x509 -in $name.pem -outform der -out $name.cer
done
rm -rf site cache m.img; mkdir -p site/v1.0 .config/mios; echo steps > README.TXT
sbsign --key $SIGNER.key --cert $SIGNER.pem --output mt86p_10_x86_64 $EFI
zip=site/v1.0/mt86plus_1.0.binaries.zip; python3 -m zipfile -c $zip mt86p_10_x86_64
sum() { sha256sum "$1" | cut -d' ' -f1; }
printf '%s = "%s"\n' version 1.0 url "file://$PWD/site" sha256 "${SUM:-$(sum $zip)}" \
    ca_url "file://$PWD/good.cer" ca_sha256 "$(sum good.cer)" > settings
{ echo '[field.memtest]'; cat settings; } > .config/mios/mios.toml
export HOME=$PWD MIOS_FIELD_CACHE=$PWD/cache
bash "$ROOT/installation/field-image.sh" memtest m.img README.TXT"#;

/// Puts two releases of MiOS on a drive image, then installs from it as install-mios.sh does.
const REPLACE: &str = r#"
export GIT_CONFIG_GLOBAL=/dev/null MIOS_FIELD_CACHE=$PWD/cache
url=https://github.com/example-org/MiOS.git
save() { git -C $1 add -A; git -C $1 -c user.name=t -c user.email=t@t commit -q -m x; }
git init -q -b work boot; git init -q -b work mios
mkdir -p boot/installation mios/usr/share/mios stick
echo "R=\"${url%MiOS.git}mios-bootstrap.git\"" > boot/installation/mios-install.sh
echo "mios_repo = \"$url\"" > mios/usr/share/mios/mios.toml
save boot
truncate -s 80M drive.img
printf '%s\n' 'label: gpt' 'start=2048, size=8192' \
    'start=10240, size=143360, name="MiOS-Repo"' | sfdisk -q drive.img
mformat -i drive.img@@5M -F -T 143360 -h 64 -s 32 ::
for text in one two; do
    echo $text > mios/a; save mios
    bash "$ROOT/installation/field-image.sh" mios drive.img mios boot >&2
done
mcopy -s -n -i drive.img@@5M ::/repos ::/gitconfig ::/RELEASE.txt ::/install-mios.sh stick
packs=(stick/repos/MiOS.git/objects/pack/*.pack); echo "packs ${#packs[@]}"
# The installer asks for the published address, the drive answers.
sed "s|/root/mios-field-drive|$PWD/stick|" stick/gitconfig > gitconfig
export GIT_CONFIG_SYSTEM=$PWD/gitconfig
. "$ROOT/installation/mios-common.sh"; mios_root_merge root $url main >&2
[[ $(git -C root rev-parse HEAD) == $(git -C mios rev-parse HEAD) ]]
[[ $(git -C root config remote.origin.url) == $url ]]
cat root/a"#;

/// Settings with one start entry; SITE, URL and the checksums are filled in by the case.
const SOURCES: &str = r#"[field.memtest]
version = "1"
url = "SITE"
sha256 = "ZIP"
ca_url = "SITE/ca.cer"
ca_sha256 = "CER"
[field.sysrescue]
ar_source_label = "L"
[field.repo_partition]
label = "R"
[field.image]
size_mb = 64
repo_mb = 8
ventoy_version = "0"
ventoy_url = "SITE/ventoy"
ventoy_sha256 = "ZIP"
[field.image.files.fedora_server]
path = "a.iso"
url = "URL"
sha256 = "ISO"
title = "t"
"#;

const CASES: &[Case] = &[
    ("the install media's shipped settings are usable", || {
        let entries = setting(&["field", "image", "files"]).as_table().unwrap();
        assert!(!entries.is_empty());
        for (name, entry) in entries {
            assert!(like(entry["url"].as_str().unwrap(), "^https://"), "{name}");
            assert!(
                like(entry["sha256"].as_str().unwrap(), "^[0-9a-f]{64}$"),
                "{name}"
            );
        }
        let answers = setting(&["field", "unattended"]);
        assert_eq!(answers["total_root_merge"].as_bool(), Some(true));
        assert!(like(word("field.unattended.install_mode"), "^(fhs|bootc)$"));
        assert!(answers["prompt_timeout"].as_integer() > Some(0));
        let verb = setting(&["verbs", "verify_install_image", "cmd"]);
        has(&verb.to_string(), &["mios-install-provenance"])
    }),
    ("an installed system is checked against its media", || {
        let dir = tempfile::tempdir()?;
        let media = r#"echo '{"manifests":[1]}' > index.json; tar cf m.tar index.json; sha256sum index.json"#;
        let digest = format!("sha256:{}", &script(dir.path(), media).ok()?[..64]);
        let tool = |args: &[&str], running: &str| {
            let image = json!({"status": {"booted": {"image": {"imageDigest": running}}}});
            let bootc = stand_in(dir.path(), "bootc", &format!("#!/bin/sh\necho '{image}'\n"));
            let run = miosd("mios-install-provenance").args(args);
            let run = run.env("MIOS_INSTALL_PROVENANCE_RECORD", dir.path().join("record"));
            run.env("MIOS_INSTALL_PROVENANCE_BOOTC", bootc).done()
        };
        let none = tool(&["verify"], &digest)?;
        assert_eq!(none.code, 2, "{none:?}");
        let media = dir.path().join("m.tar").display().to_string();
        assert_eq!(tool(&["record", &media], "")?.out.trim(), digest);
        for (running, code) in [(&*digest, 0), ("sha256:other", 1), ("", 2)] {
            assert_eq!(tool(&["verify"], running)?.code, code, "{running}");
        }
        Ok(())
    }),
    ("the web one-liners share one entry", || {
        let entry = setting(&["bootstrap", "entry"]);
        for (key, wanted) in [
            ("raw_base", "^\"https://"),
            ("command", "\\w"),
            ("wsl_handoff", r#"^\["wsl",.*curl -fsSL \{url\}"#),
            (
                "windows_handoff",
                r#"^\["(pwsh|powershell.exe)",.*\{url\}.*\{action\}"#,
            ),
            ("windows_actions", "hyperv-vm-create"),
            (
                "shims",
                "Get-MiOS.ps1.*bootstrap.ps1.*install.ps1.*bootstrap.sh",
            ),
        ] {
            assert!(
                like(&entry[key].to_string(), wanted),
                "{key}: {}",
                entry[key]
            );
        }
        assert!(words(&entry["verbs"]).any(|verb| verb == word("bootstrap.entry.default_verb")));
        let doors = ["windows_door", "posix_door"].map(|door| entry[door].as_str().unwrap());
        assert!(doors[0] != doors[1] && !doors.contains(&""));
        Ok(())
    }),
    ("the USB formatter refuses a system disk", || {
        let tool = "usr/libexec/mios/deploy/usb_format.py";
        let plan = |disk, more: &'static str| {
            let run = run("python3").args([tool, "--mock", "--json", "--target-dev", disk]);
            let run = run.args(
                "--repo-size-mb 4096 --label-repo R --label-data D --fs-data exfat".split(' '),
            );
            run.args(more.split_whitespace())
        };
        // The stand-in disk has 32 GiB.
        let done = plan("/dev/sdb", "--min-data-disk-gb 32").ok()?;
        let done: Value = serde_json::from_str(&done)?;
        assert_eq!(done["data_partition_skipped"], false);
        has(&done["commands_planned"].to_string(), &["mkfs.exfat"])?;
        assert_eq!(done["status"], "success");
        assert_eq!(done["device"]["device_path"], "/dev/sdb");
        assert!(done["commands_planned"].as_array().unwrap().len() >= 4);
        let parts = done["layout"].as_array().unwrap();
        let seen = parts
            .iter()
            .map(|part| pick(part, "name label filesystem type_guid bootable"));
        let wanted = [
            r#""MiOS-Repo" "R" "vfat" "c12a7328-f81f-11d2-ba4b-00a0c93ec93b" true"#,
            r#""MiOS-Data" "D" "exfat" "ebd0a0a2-b9e5-4433-87c0-68b6b72699c7" false"#,
        ];
        assert_eq!(seen.collect::<Vec<_>>(), wanted);
        assert_eq!(parts[0]["start_sector"], 2048);
        assert_eq!(parts[0]["end_sector"], 2048 + 4096 * 2048 - 1);
        assert!(parts[1]["start_sector"].as_u64() > parts[0]["end_sector"].as_u64());
        plan("/dev/nvme0n1", "").refused("Refusing to format potential system disk")?;

        // A disk below the limit gets no data partition.
        let least = setting(&["field", "data_partition", "min_disk_gb"]).as_integer();
        assert!(least >= Some(512));
        for limit in ["", "--min-data-disk-gb 33"] {
            let small: Value = serde_json::from_str(&plan("/dev/sdb", limit).ok()?)?;
            assert_eq!(small["data_partition_skipped"], true);
            assert_eq!(small["layout"].as_array().unwrap().len(), 1);
            assert_eq!(small["layout"][0]["name"], "MiOS-Repo");
            assert_eq!(small["commands_executed"], json!([]));
            has(&small["commands_planned"][1].to_string(), &["-h 1 "])?;
            let commands = small["commands_planned"].to_string();
            lacks(&commands, &["-n 2:", "mkfs.exfat", "mkfs.ext4"])?;
        }
        let parts = "import sys; sys.path.insert(0, 'usr/libexec/mios/deploy')
from usb_format import *
tool = UsbFormatEngine(target_dev='/dev/sdb', mock=True)
for short in 0, 1:
    size = int(sys.argv[1]) * 1024**3 - short * 512
    disk = DeviceInfo(device_path='/dev/sdb', model='x', size_bytes=size,
                      size_gb=512.0, is_removable=True, bus_type='usb')
    print(len(tool.plan_layout(disk)))";
        let least = least.unwrap().to_string();
        let parts = run("python3").args(["-B", "-c", parts, &least]).ok()?;
        assert_eq!(parts, "2\n1\n", "one sector short");
        Ok(())
    }),
    ("staging fills the data volume", || {
        let stick = Stick::new(
            "mios.vhdx raw/disk.raw iso/mios.iso qcow2/d.qcow2 vhdx/mios-1.vhdx \
             wsl2/mios-rootfs.tar.gz oci-archive/mios-1.tar raw/notes.txt",
        )?;
        let log = r#"{ printf '%s' "${0##*/}"; printf '\t%s' "$@"; echo; } >> calls; "#;
        let last = "while [[ $# -gt 1 && $1 != -d && $1 != --destdir ]]; do shift; done; ";
        for (tool, make) in [
            ("dnf", r#"mkdir -p "$2"; : > "$2/a-1.rpm""#),
            (
                "createrepo_c",
                "mkdir $1/repodata; : > $1/repodata/repomd.xml",
            ),
            ("flatpak", ""),
            ("pip", r#": > "$2/w-1-py3-none-any.whl""#),
        ] {
            stick.tool(tool, &[log, last, make].concat());
        }
        stick.stage("600", "--archive mios.tar").ok()?;

        let data = stick.at("stick/MiOS-Data");
        let archive = word("field.data_partition.image_archive");
        assert_eq!(
            fs::read(data.join(archive))?,
            fs::read(stick.at("mios.tar"))?
        );
        let manifest = stick.manifest()?;
        assert_eq!(
            manifest["oci_archive"]["path"],
            format!("MiOS-Data/{archive}")
        );
        for volume in [
            ("MIOS_DATA_MP", "stick/MiOS-Data"),
            ("MIOS_USB_MP", "stick"),
        ] {
            assert_eq!(stick.install_source(volume)?, data.join(archive));
        }
        let images = "d.qcow2 disk.raw mios-1.vhdx mios-latest.tar mios-rootfs.tar.gz mios.iso \
                      mios.vhdx";
        assert_eq!(names(&data.join("images"))?, images);

        let mut rpms = Vec::new();
        for set in words(setting(&["packages", "sections"])) {
            let enabled = setting(&["packages", set]).get("enable");
            if enabled.is_none_or(|on| on.as_bool().unwrap()) {
                add_rpms(set, &mut rpms);
            }
        }
        let flatpaks = words(setting(&["desktop", "flatpaks"]));
        let flatpaks: Vec<_> = flatpaks.filter_map(|app| app.rsplit(':').next()).collect();
        let wheels = words(setting(&["packages", "ai", "python_requirements"]));
        let wheels = wheels.map(|file| repo().join(file).canonicalize().unwrap());
        let wheels: Vec<_> = wheels
            .map(|file| format!("-r\t{}", file.display()))
            .collect();
        assert!(!rpms.is_empty() && !flatpaks.is_empty() && !wheels.is_empty());
        let dir = |name: &str| word(&format!("field.mirrors.{name}_dir"));
        let to = |name: &str| data.join(dir(name)).display().to_string();
        let options = "download\t--resolve\t--alldeps\t--destdir";
        let (rpm_list, app_list) = (rpms.join("\t"), flatpaks.join("\t"));
        let wanted = [
            format!("dnf\t{options}\t{}/Packages\t{rpm_list}", to("dnf")),
            format!("createrepo_c\t--update\t{}", to("dnf")),
            format!(
                "flatpak\tcreate-usb\t--allow-partial\t{}\t{app_list}",
                to("flatpak")
            ),
            format!("pip\tdownload\t-d\t{}\t{}", to("pip"), wheels.join("\t")),
        ];
        let calls = read(stick.at("calls"))?;
        assert_eq!(calls.lines().count(), wanted.len());
        for (call, wanted) in calls.lines().zip(wanted) {
            assert_eq!(call, wanted);
        }
        let mirrors = &manifest["mirrors"];
        for (name, tool, count) in [
            ("dnf", "dnf+createrepo_c", 1),
            ("flatpak", "flatpak", flatpaks.len()),
            ("pip", "pip", 1),
        ] {
            let wanted = format!(r#""ok" "{tool}" {count} "MiOS-Data/{}""#, dir(name));
            assert_eq!(pick(&mirrors[name], "status tool count path"), wanted);
            let digest = mirrors[name]["digest"].as_str().unwrap();
            assert!(
                name == "flatpak" || like(digest, "^[0-9a-f]{64}$"),
                "{name}: {digest}"
            );
        }
        assert_eq!(mirrors["dnf"]["requested"], rpms.len());

        let mirror = dnf_line(data.join(dir("dnf")));
        assert_eq!(stick.kickstart_pre(&[REPO_MP, DATA_MP])?, mirror);
        assert_eq!(
            stick.kickstart_pre(&[("MIOS_KS_USB_MP", "stick")])?,
            mirror,
            "one drive"
        );
        has(
            &read(stick.at("blkid.log"))?,
            &["-L MiOS-Repo", "-L MiOS-Data"],
        )?;
        assert_ne!(stick.kickstart_pre(&[])?, mirror, "no volume");

        // A second run (`update`) fills the mirrors again; a new wheel changes that digest.
        write(&data.join(dir("pip")).join("extra-2-py3-none-any.whl"), "");
        fs::remove_file(data.join("manifest.json"))?;
        stick.stage("600", "--archive mios.tar").ok()?;
        assert_eq!(read(stick.at("calls"))?.matches("dnf\tdownload").count(), 2);
        let again = &stick.manifest()?["mirrors"]["pip"];
        assert_eq!(again["status"], "ok");
        assert_ne!(again["digest"], mirrors["pip"]["digest"]);
        Ok(())
    }),
    ("staging works without the mirror tools", || {
        let stick = Stick::new("mios.vhdx raw/disk.raw iso/mios.iso")?;
        let no_image = "Large media requires a real MiOS OCI archive";
        stick.stage("600", "").refused(no_image)?;
        let podman = r#"echo "$*" >> podman.log
            [[ "$1 $2" != "image exists" ]] || { [[ $3 == localhost/mios:latest ]]; exit; }
            [[ $1 == save ]] || exit 1
            while [[ $1 != -o ]]; do shift; done; cp mios.tar "$2""#;
        stick.tool("podman", podman);
        // The stick's own settings say which build results are copied.
        let mut ssot = text(SSOT).to_owned();
        for (key, value) in [("dirs", "build/raw build/iso"), ("exts", "raw")] {
            let shipped = word(&format!("field.data_partition.artifact_{key}"));
            ssot = ssot.replace(&format!("\"{shipped}\""), &format!("\"{value}\""));
        }
        write(&stick.at("stick/MiOS-Repo/mios.toml"), &ssot);
        stick.stage("600", "").ok()?;
        assert_eq!(
            names(&stick.at("stick/MiOS-Data/images"))?,
            "disk.raw mios-latest.tar"
        );
        let calls = read(stick.at("podman.log"))?;
        has(&calls, &["save --format oci-archive -o"])?;
        lacks(&calls, &["build", "pull"])?;
        let staged = stick.install_source(("MIOS_DATA_MP", "stick/MiOS-Data"))?;
        assert_eq!(staged, stick.at("stick/MiOS-Data/images/mios-latest.tar"));
        assert_eq!(fs::read(staged)?, fs::read(stick.at("mios.tar"))?);
        let mirrors = &stick.manifest()?["mirrors"];
        for (name, tool) in [("dnf", "dnf"), ("flatpak", "flatpak"), ("pip", "pip3/pip")] {
            let wanted = format!(r#""skipped" "{tool} not found on PATH" 0 """#);
            assert_eq!(pick(&mirrors[name], "status reason count digest"), wanted);
        }
        let include = stick.kickstart_pre(&[REPO_MP, DATA_MP])?;
        assert!(include.starts_with("# "), "{include}");
        Ok(())
    }),
    ("a small stick gets only MiOS-Repo", || {
        let stick = Stick::new("")?;
        stick.stage("16", "").ok()?;
        assert_eq!(names(&stick.at("stick"))?, "MiOS-Repo");
        let archive = stick.at("stick/MiOS-Repo/mios-latest.tar");
        fs::copy(stick.at("mios.tar"), &archive)?;
        assert_eq!(stick.install_source(("MIOS_USB_MP", "stick"))?, archive);
        Ok(())
    }),
    ("the kickstart uses only an ok dnf mirror", || {
        let stick = Stick::new("")?;
        let settings = "[field.data_partition]\nlabel = \"FIELD-X\"\n\
                        [field.mirrors]\ndnf_enable = true\ndnf_dir = \"rpms\"\n";
        write(&stick.at("stick/MiOS-Repo/mios.toml"), settings);
        write(&stick.at("stick/MiOS-Data/rpms/repodata/repomd.xml"), "");
        let mirror = dnf_line(stick.at("stick/MiOS-Data/rpms"));
        for (status, used) in [("skipped", false), ("ok", true)] {
            let manifest = json!({"mirrors": {"dnf": {"status": status}}}).to_string();
            write(&stick.at("stick/MiOS-Data/manifest.json"), &manifest);
            let include = stick.kickstart_pre(&[REPO_MP, DATA_MP])?;
            assert_eq!(include == mirror, used, "{status}: {include}");
        }
        assert!(
            stick.kickstart_pre(&[REPO_MP])?.starts_with("# "),
            "no such volume"
        );
        has(&read(stick.at("blkid.log"))?, &["-L FIELD-X"])
    }),
    ("the kickstart copies the drive's repositories", || {
        let stick = Stick::new("")?;
        stick.tool("git", "echo \"$*\" >> git.log");
        write(
            &stick.at("stick/MiOS-Repo/repos/mios-bootstrap/build-mios.sh"),
            "",
        );
        write(&stick.at("stick/MiOS-Repo/repos/MiOS/usr/share/mios/a"), "");
        let end = "\n# --- Apply the MiOS FHS overlay";
        let body = between(text(KICKSTART), "\n# --- Locate the MiOS payload", end);
        let copy = |volume, to| {
            let tree = format!("{to}/mios");
            let boot = format!("{to}/boot");
            let trees = [("MIOS_KS_BOOT_DEST", &*boot), ("MIOS_KS_MIOS_TREE", &tree)];
            let volumes = [&trees[..], &[("MIOS_KS_USB_MP", volume)]].concat();
            stick
                .bash(&["-euo", "pipefail", "-c", &format!("#{body}")], &volumes)
                .ok()
        };
        copy("stick", "staged")?;
        assert!(!stick.at("git.log").exists(), "cloned what the drive has");
        assert!(stick.at("staged/boot/build-mios.sh").is_file());
        assert!(stick.at("staged/mios/usr/share/mios/a").is_file());
        copy("no-volume", "cloned")?;
        let clone = "clone --depth 1 https://github.com/mios-dev/mios-bootstrap.git ";
        let clone = clone.to_owned() + &stick.at("cloned/boot").display().to_string();
        assert_eq!(read(stick.at("git.log"))?.trim_end(), clone);
        Ok(())
    }),
    ("the kickstart answers from the settings", || {
        let start = "# The prompt answers come from";
        let end = "echo \"[MiOS-Field] Running build-mios.sh";
        let block = between(text(KICKSTART), start, end);
        let names = "FHS_TOTAL_ROOT_MERGE INSTALL_MODE PROMPT_TIMEOUT";
        let show = format!("for n in {names}; do n=MIOS_$n; echo -n \"${{!n-}}|\"; done");
        let dir = tempfile::tempdir()?;
        let file = dir.path().join("mios.toml");
        for (settings, wanted) in [
            (
                "total_root_merge=true\ninstall_mode=\"fhs\"\nprompt_timeout=1",
                "1|fhs|1|",
            ),
            (
                "total_root_merge=false\ninstall_mode=\"bootc\"\nprompt_timeout=7",
                "0|bootc|7|",
            ),
            ("x=1", "|||"),
            ("not toml [", "|||"),
        ] {
            write(&file, &format!("[field.unattended]\n{settings}\n"));
            let run = run("bash").args(["-c", &format!("#{block}\n{show}")]);
            let run = run.env("MIOS_TREE", "/nonexistent").env("MIOS_TOML", &file);
            assert_eq!(run.ok()?, wanted, "{settings}");
        }
        Ok(())
    }),
    ("both boot menus come from one template", || {
        let shipped = word("field.repo_partition.label");
        let line = format!("label              = \"{shipped}\"");
        assert_eq!(text(SSOT).matches(&line).count(), 1);
        let root = menu_root();
        let at = |path: &str| root.path().join(path);
        // Each time to a new drive: a release is never staged over another.
        let stage = |to: &str| stage_menu(root.path(), &at(to).join("repo"), &at(to).join("data"));
        for label in [shipped, "MiOS-Repo-Changed"] {
            let ssot = text(SSOT).replace(&line, &line.replace(shipped, label));
            write(&at(SSOT), &ssot);
            stage(label).ok()?;
            for menu in [
                "repo/ventoy/mios-loopback.cfg",
                "data/ventoy/ventoy_grub.cfg",
            ] {
                let staged = read(at(label).join(menu))?;
                assert!(staged == rendered(label), "{menu} for {label}");
            }
        }
        let second = repo().join("cat/loopback.cfg");
        assert!(!second.exists(), "a second template");
        fs::remove_file(at("field/loopback.cfg"))?;
        stage("none").refused("missing at field/loopback.cfg")?;
        assert!(!at("none/data/ventoy/ventoy_grub.cfg").exists());
        Ok(())
    }),
    ("the boot menu finds the kickstart", || {
        let label = word("field.repo_partition.label");
        let data = word("field.data_partition.label");
        let staged = format!("{label}/ventoy/mios-oci-install.ks");
        let clone = format!("{label}/repos/MiOS/{OCI_KS}");
        // The kickstart's volume and path, and the ISO's volume when the script stages the drive.
        for (volume, kickstart, iso) in [
            (label, "ventoy/mios-oci-install.ks", Some(data)),
            ("Ventoy", &staged, Some("Ventoy")),
            ("MiOS-Field", &clone, None),
        ] {
            let (root, volumes) = (menu_root(), tempfile::tempdir()?);
            let file = volumes.path().join(volume).join(kickstart);
            if let Some(iso) = iso {
                let repo_mp = file.ancestors().nth(2).unwrap();
                stage_menu(root.path(), repo_mp, &volumes.path().join(iso)).ok()?;
            } else {
                write(&file, text(OCI_KS));
            }
            let found = boot_entry(&rendered(label), volumes.path())?;
            assert_eq!(found, format!("hd:LABEL={volume}:/{kickstart}"));
            assert!(read(&file)? == text(OCI_KS), "{kickstart} differs");
        }
        assert_eq!(boot_entry(&rendered(label), &repo().join("field"))?, "");
        Ok(())
    }),
    ("the menu starts the ISO from any drive", || {
        let data = word("field.data_partition.label");
        let menu = rendered(word("field.repo_partition.label"));
        let iso = "/Live_Operating_Systems/MiOS.iso";
        let install = "Install MiOS (Immutable bootc Workstation & Agentic AI OS)";
        // The data volume, a volume with another name, and one without a name.
        for (volume, source) in [
            (data, format!("LABEL={data}")),
            ("MiOS-Field", "LABEL=MiOS-Field".into()),
            ("uuid-12AB", "UUID=12AB".into()),
        ] {
            let volumes = tempfile::tempdir()?;
            write(&volumes.path().join("Other/file"), "");
            write(&volumes.path().join(volume).join(&iso[1..]), "");
            let started = format!("{volume}{iso}\nloop/images/pxeboot/vmlinuz\n");
            let found = menu_entry(&menu, install, volumes.path())?;
            assert_eq!(
                found,
                format!("{started}inst.stage2=hd:{source}:{iso}\nquiet\n")
            );
            let live = menu_entry(&menu, "MiOS Live / Rescue Environment", volumes.path())?;
            assert_eq!(live, format!("{started}rd.live.image\nquiet\n"));
        }
        Ok(())
    }),
    ("staging never takes the Xbox ISO for the MiOS one", || {
        let stick = Stick::new("")?;
        stick.release()?;
        stick
            .stage_repo("", &[("MIOS_REPO_MP", "repo"), ("MIOS_DATA_MP", "data")])
            .ok()?;
        for file in ["MiOS.iso", "MiOS-Xbox.iso"] {
            let staged = read(stick.at("data/Live_Operating_Systems").join(file))?;
            assert_eq!(staged, file);
        }
        let archive = word("field.data_partition.image_archive");
        assert!(stick.at("data").join(archive).is_file());
        assert!(stick.at("data/manifest.json").is_file());

        fs::remove_file(stick.at("build/iso/MiOS.iso"))?;
        stick
            .stage_repo("", &[("MIOS_REPO_MP", "repo"), ("MIOS_DATA_MP", "data-2")])
            .ok()?;
        let staged = names(&stick.at("data-2/Live_Operating_Systems"))?;
        assert_eq!(staged, "MiOS-Xbox.iso");

        stick.mounts(&[("field.sysrescue.ar_source_label", "")]);
        fs::create_dir(stick.at("dry"))?;
        let plan = stick
            .stage_repo("--dry-run", &[("MIOS_REPO_MP", "dry")])
            .ok()?;
        has(&plan, &["DRY-RUN complete", "would stage"])?;
        assert_eq!(names(&stick.at("dry"))?, "");
        Ok(())
    }),
    ("staging onto a Ventoy drive keeps what is there", || {
        let stick = Stick::new("")?;
        let image = stick.release()?;
        let menu = "{\"theirs\": true}\n";
        write(&stick.at("field/ventoy/ventoy.json"), menu);
        fs::create_dir(stick.at("repo"))?;
        stick.mounts(&SMALL_DRIVE);
        stick.stage_repo("", &[]).ok()?;
        let label = word("field.data_partition.label");
        let path = format!("{label}/{}", word("field.data_partition.image_archive"));
        let staged = stick.at("field").join(&path);
        let manifest = stick.at("field").join(label).join("manifest.json");
        let record = read(&manifest)?;
        let known: Value = serde_json::from_str(&record)?;
        let sum = run("sha256sum").args([stick.at("mios.tar")]).ok()?;
        let wanted = json!({"path": path, "sha256": &sum[..64]});
        assert_eq!(known, json!({"gate_passed": true, "oci_archive": wanted}));
        assert!(!stick.at("repo/mios-latest.tar").exists());
        let iso = stick.at("field/Live_Operating_Systems/MiOS.iso");
        assert!(iso.is_file());

        // Another image must not land beside the first one's manifest.
        fs::write(image, "another image")?;
        stick
            .stage_repo("", &[])
            .refused("Existing Field release")?;
        assert_eq!(fs::read(staged)?, fs::read(stick.at("mios.tar"))?);
        assert_eq!(read(manifest)?, record);
        assert_eq!(read(stick.at("field/ventoy/ventoy.json"))?, menu);
        Ok(())
    }),
    ("a small drive installs the archive it carries", || {
        let stick = Stick::new("")?;
        let label = word("field.data_partition.label");
        let archive = stick.at("field").join(label);
        write(&archive.join("manifest.json"), "{}");
        let archive = archive.join(word("field.data_partition.image_archive"));
        write(&archive, "image");
        write(&stick.at("repo/mios.toml"), text(SSOT));
        let tree = "mkdir repo/repos; ln -s \"$ROOT\" repo/repos/MiOS";
        stick.bash(&["-c", tree], &[]).ok()?;
        stick.mounts(&SMALL_DRIVE);
        stick.tool("mios-install", r#"printf '%s\n' "$@" > asked"#);
        let asked = |disk: &str| -> Check {
            let source = archive.display();
            let wanted =
                format!("disk\n--target-disk\n{disk}\n--source\noci-archive:{source}\n--dry-run\n");
            assert_eq!(read(stick.at("asked"))?, wanted);
            Ok(fs::remove_file(stick.at("asked"))?)
        };
        let go = "bash repo/repos/MiOS/tools/install.sh --target-disk /dev/sda --dry-run";
        stick.bash(&["-c", go], &[]).ok()?;
        asked("/dev/sda")?;

        let start = "%post --nochroot --log=/var/log/mios-oci-install.log --erroronfail\n";
        let body = between(text(OCI_KS), start, "\n%end");
        lacks(body, &["echo \"YES\"", "TYPE,RM | awk"])?;
        // Never the real console: without one the kickstart must not erase anything.
        let console = "exec 3<>/dev/console";
        has(body, &[console, "[[ -t 3 ]]", "IFS= read -r target <&3"])?;
        let body = body.replace(console, "exec 3<>/dev/null");
        let post = |body: &str| stick.bash(&["-c", body], &[]);
        post(&body).refused("No interactive installer console")?;
        assert!(!stick.at("asked").exists());
        let answer = |disk: &str| {
            let body = body.replace("[[ -t 3 ]]", "true");
            let body = body.replace("IFS= read -r target <&3", &format!("target={disk}"));
            post(&format!(
                "bash() {{ command bash \"$@\" --dry-run; }}\n{body}"
            ))
        };
        for cancelled in ["", "/dev/sda"] {
            let done = answer(cancelled).done()?;
            assert_eq!((done.code, stick.at("asked").exists()), (1, false));
        }
        answer("/dev/disk/by-id/test-drive").ok()?;
        asked("/dev/disk/by-id/test-drive")
    }),
    ("the plan of a drive image writes nothing", || {
        let dir = tempfile::tempdir()?;
        image_programs(&dir.path().join("bin"), "");
        for args in ["build --dry-run drive.img", "--dry-run build drive.img"] {
            let plan = field_image(dir.path(), args).path_first(&dir.path().join("bin"));
            let plan = plan.env("HOME", dir.path()).ok()?;
            let labels = [
                word("field.sysrescue.ar_source_label"),
                word("field.repo_partition.label"),
            ];
            has(&plan, &labels)?;
            has(&plan, &["VTOYEFI", "build plan verified"])?;
            assert_eq!(names(dir.path())?, "bin", "{args}");
        }
        Ok(())
    }),
    ("the drive's start menu follows its files", || {
        if !installed("jq") {
            return skip("no jq");
        }
        let dir = tempfile::tempdir()?;
        let at = |path: &str| dir.path().join(path);
        let entries = setting(&["field", "image", "files"]).as_table().unwrap();
        let isos = entries.values().filter_map(|entry| entry["path"].as_str());
        let extra = "Live_Operating_Systems/Memtest86+.efi Live_Operating_Systems/MiOS.iso \
            Live_Operating_Systems/MiOS-Xbox.iso ventoy/mios-oci-install.ks \
            ventoy/mios-kickstart.cfg ventoy/sysrescue_grub.cfg ventoy/sysrescue_syslinux.cfg \
            ventoy/theme/uefi/theme.txt";
        for path in isos.chain(extra.split_whitespace()) {
            write(&at(path), "x");
        }
        let look =
            "bash \"$ROOT/installation/field-glass.sh\" \"$ROOT\"/usr/share/mios/ventoy/autorun .";
        script(dir.path(), look).ok()?;
        for path in [
            "autorun/mios.ico",
            "autorun/glass/Theme/PATheme.ini",
            "autorun.inf",
        ] {
            assert!(at(path).is_file(), "{path}");
        }
        let first = "autorun/01-sysrescue-firstboot.sh";
        write(&at(first), text(&format!("usr/share/mios/ventoy/{first}")));
        let menu = field_image(dir.path(), "_menu .").ok()?;
        write(&at("ventoy/ventoy.json"), &menu);
        field_image(dir.path(), "verify .").ok()?;

        let menu: Value = serde_json::from_str(&menu)?;
        let aliases = menu["menu_alias"].to_string();
        for image in ["MiOS.iso", "MiOS-Xbox.iso", "Memtest86+.efi"] {
            let image = format!("\"/Live_Operating_Systems/{image}\"");
            has(&aliases, &[&image])?;
        }
        let theme =
            json!({"file": "/ventoy/theme/uefi/theme.txt", "ventoy_color": word("colors.warning")});
        assert_eq!(menu["theme"], theme);
        let unattended = json!([
            {"image": "/Live_Operating_Systems/MiOS.iso", "template": "/ventoy/mios-oci-install.ks"},
            {"image": "/Live_Operating_Systems/Fedora-Server.iso", "template": "/ventoy/mios-kickstart.cfg"},
        ]);
        assert_eq!(menu["auto_install"], unattended);
        fs::remove_file(at(first))?;
        field_image(dir.path(), "verify .").refused(first)?;
        Ok(())
    }),
    ("the shipped start menu has the system's colours", || {
        let shipped = text("usr/share/mios/ventoy/ventoy.json");
        lacks(shipped, &["#F35C15", "#1A407F"])?;
        let menu: Value = serde_json::from_str(shipped)?;
        for (theme, colour) in [
            ("theme", "warning"),
            ("theme_uefi", "warning"),
            ("theme_legacy", "accent"),
        ] {
            let wanted = word(&format!("colors.{colour}"));
            assert_eq!(menu[theme]["ventoy_color"], wanted, "{theme}");
        }
        let first = "usr/share/mios/ventoy/autorun/01-sysrescue-firstboot.sh";
        run("bash").args(["-n".into(), repo().join(first)]).ok()?;
        let header = "if [ \"${MIOS_HEADER:-1}\" != \"0\" ]; then";
        let beside = "\"$(basename \"$(dirname \"$0\")\")\" = \"autorun\"";
        has(text(first), &[header, beside])
    }),
    ("verify names every missing path", || {
        if !installed("jq") {
            return skip("no jq");
        }
        let dir = tempfile::tempdir()?;
        let at = |path: &str| dir.path().join(path);
        let verify = || field_image(dir.path(), "verify .");
        let entries = setting(&["field", "image", "files"]).as_table().unwrap();
        let isos = entries.values().map(|entry| entry["path"].as_str());
        let isos: Vec<_> = isos.flatten().collect();
        let alias = |path: &&str| json!({"image": format!("/{path}"), "alias": "x"});
        let aliases: Vec<_> = isos.iter().map(alias).collect();
        let required = word("field.image.verify.required_paths").split(' ');
        let memtest = "Live_Operating_Systems/Memtest86+.efi";
        let paths: Vec<_> = isos.into_iter().chain(required).chain([memtest]).collect();
        for path in &paths {
            write(&at(path), "x");
        }
        let loader = "ventoy/ventoy.json";
        let menu = |aliases: &[Value]| json!({ "menu_alias": aliases }).to_string();
        write(&at(loader), &menu(&aliases));
        verify().ok()?;
        for path in &paths {
            fs::rename(at(path), at("aside"))?;
            verify().refused(path)?;
            fs::rename(at("aside"), at(path))?;
        }
        for (broken, why) in [
            (String::new(), loader),
            (
                menu(&[&aliases[..], &[alias(&"nope.iso")]].concat()),
                "nope.iso",
            ),
            (menu(&[]), "no menu entry for"),
        ] {
            write(&at(loader), &broken);
            verify().refused(why)?;
        }
        Ok(())
    }),
    ("a build stops at a source that is gone or wrong", || {
        let dir = tempfile::tempdir()?;
        let at = |path: &str| dir.path().join(path);
        // The build stops before it uses these programs; curl and sha256sum are the real ones.
        image_programs(&at("bin"), "curl");
        let site = serve(at("site"))?;
        let mut settings = SOURCES.replace("SITE", &site);
        let mut iso = String::new();
        for (name, file) in [
            ("ZIP", "v1/mt86plus_1.binaries.zip"),
            ("CER", "ca.cer"),
            ("ISO", "good"),
        ] {
            write(&at("site").join(file), name);
            iso = run("sha256sum").args([at("site").join(file)]).ok()?[..64].into();
            settings = settings.replace(name, &iso);
        }
        write(&at("site/other"), "not it");
        let next = format!("download failed: {site}/ventoy/v0/ventoy-0-linux.tar.gz");
        let expected = format!("(expected SHA-256 {iso}");
        // Case, address, reason, and what the cache holds before and after.
        for (case, file, why, before, after) in [
            ("good", "good", &*next, None, Some("ISO")),
            ("gone", "gone", "download failed", None, None),
            ("wrong", "other", "wrong checksum", None, None),
            ("stale", "good", "wrong checksum", Some("old"), Some("old")),
        ] {
            let url = format!("{site}/{file}");
            // Also as the user's settings, so that no file of this machine is read first.
            for path in [
                "root/usr/share/mios/mios.toml",
                "home/.config/mios/mios.toml",
            ] {
                write(&at(path), &settings.replace("URL", &url));
            }
            let cached = at(case).join("files/fedora_server");
            if let Some(before) = before {
                write(&cached, before);
            }
            let build = field_image(dir.path(), "build drive.img").path_first(&at("bin"));
            let build = build.env("MIOS_ROOT", at("root")).env("HOME", at("home"));
            let done = build.env("MIOS_FIELD_CACHE", at(case)).done()?;
            assert_eq!(done.code, 1, "{case}: {done:?}");
            assert!(!at("drive.img").exists(), "{case}: the image was started");
            has(&done.err, &[why])?;
            if case == "good" {
                lacks(&done.err, &[&expected])?;
            } else {
                has(&done.err, &[&url, &expected])?;
                lacks(&(done.out + &done.err), &[&next])?;
            }
            assert_eq!(fs::read_to_string(&cached).ok().as_deref(), after, "{case}");
            let kept = after.map_or("", |_| "fedora_server");
            assert_eq!(names(&at(case).join("files"))?, kept, "{case}");
        }
        Ok(())
    }),
    ("the memory test image starts with UEFI", || {
        image_tools(EFI_PROGRAM)?;
        let dir = tempfile::tempdir()?;
        let make = |signer: &str, sum: &str| {
            let run = script(dir.path(), MEMTEST).env("EFI", EFI_PROGRAM);
            run.env("SIGNER", signer).env("SUM", sum)
        };
        make("good", "").ok()?;
        let look = r#"mcopy -n -i m.img@@1M ::/EFI/BOOT/BOOTX64.EFI ::/README.TXT site/
            cmp site/BOOTX64.EFI mt86p_10_x86_64; cmp site/README.TXT README.TXT
            sfdisk -J m.img | jq -c '.partitiontable.partitions | map([.start, .type])'"#;
        // Reports are saved only to a FAT partition that is not an EFI system partition.
        assert_eq!(script(dir.path(), look).ok()?, "[[2048,\"c\"]]\n");
        let zeros = "0".repeat(64);
        for (signer, sum, why) in [
            ("good", &*zeros, "wrong checksum"),
            ("other", "", "signature is not valid"),
        ] {
            make(signer, sum).refused(why)?;
            assert!(!dir.path().join("m.img").exists(), "{why}");
        }
        Ok(())
    }),
    ("MiOS on the drive is replaced and installs", || {
        image_tools("")?;
        let dir = tempfile::tempdir()?;
        assert_eq!(script(dir.path(), REPLACE).ok()?, "packs 1\ntwo\n");
        Ok(())
    }),
    ("MiOS is not written to another folder", || {
        let dir = tempfile::tempdir()?;
        for tool in ["mcopy", "mdel", "sfdisk", "jq"] {
            stand_in(&dir.path().join("bin"), tool, "#!/bin/sh\n");
        }
        let write = field_image(dir.path(), "mios . . .").path_first(&dir.path().join("bin"));
        write.refused("is not the MiOS-Repo volume")?;
        assert_eq!(names(dir.path())?, "bin");
        Ok(())
    }),
    ("every launcher starts the one installer", || {
        let dir = tempfile::tempdir()?;
        let launcher = between(text(FIELD_IMAGE), "<<'INSTALLER'\n", "\nINSTALLER\n");
        let launcher = launcher.replace("@@COPY@@", &dir.path().join("copy").to_string_lossy());
        write(&dir.path().join("drive/install-mios.sh"), &launcher);
        let start = r#"id() { echo 0; }; export -f id; touch drive/gitconfig; git init -q -b main work
            mkdir work/installation; echo 'echo "got $*"' > work/installation/mios-install.sh
            git -C work add -A; git -C work -c user.name=t -c user.email=t@t commit -q -m x
            git clone -q --bare work drive/repos/mios-bootstrap.git; bash drive/install-mios.sh"#;
        assert_eq!(script(dir.path(), start).ok()?, "got fedora\n");

        let root = tree(&[
            "automation/build-mios.sh",
            "automation/install-bootstrap.sh",
        ]);
        let installer = root.path().join("installation/mios-install.sh");
        write(&installer, "echo \"got $*\"");
        let start = "bootc() { false; }; export -f bootc; bash automation/build-mios.sh --flag";
        assert_eq!(script(root.path(), start).ok()?, "got fedora --flag\n");
        lacks(text("installation/mios-install.sh"), &["build-mios.sh"])
    }),
    ("the driver pack stages only the listed hardware", || {
        if !installed("pwsh") {
            return skip("no pwsh");
        }
        let dir = tempfile::tempdir()?;
        for driver in "Net-8086 Net-10EC Net-14C3 Net-10DE Display-8086".split(' ') {
            let (class, vendor) = driver.split_once('-').unwrap();
            let inf = format!("[Version]\nClass = {class}\n[M]\n%a%=I,PCI\\VEN_{vendor}&DEV_1\n");
            write(&dir.path().join("src").join(driver).join("x.inf"), &inf);
        }
        let export = |config: &str| {
            let go = "pwsh -NoProfile -File $ROOT/tools/windows/Export-MiOSDrivers.ps1 -PlanOnly \
                      -Source src -Destination out -Wim install.wim -Config";
            script(dir.path(), &format!("{go} {config}")).limit(120)
        };
        let plan = export("$ROOT/usr/share/mios/mios.toml").ok()?;
        let fragment = word("windows.driver_pack.unattend_fragment");
        let staged = names(&dir.path().join("out"))?;
        assert_eq!(staged, format!("Net-10EC Net-14C3 Net-8086 {fragment}"));
        let steps = r"(?s)/Add-Driver /Driver:\S+ /Recurse\n.*/Unmount-Image [^\n]*/Commit";
        assert!(like(&plan, steps), "{plan}");
        export("/nonexistent.toml").refused("config not found")?;
        Ok(())
    }),
    ("an unreachable file index names no pinned client", || {
        let dir = tempfile::tempdir()?;
        let pin = "#!/bin/sh\n[ \"$2\" = everything_cli_version ] && echo 9.9.9.99\n";
        stand_in(dir.path(), "mios-toml-get", pin);
        let failing = "#!/bin/sh\necho 'Error 8: IPC window not found' >&2\nexit 8\n";
        let client = stand_in(dir.path(), "es.exe", failing);
        let shipped = text("usr/libexec/mios/mios-everything");
        let read_pin =
            "_MSG=\"$(\"$(dirname \"$0\")/mios-toml-get\" paths everything_cli_version) ";
        let broken = shipped.replace("_MSG=\"", read_pin);
        for (source, pinned) in [(shipped, false), (&broken, true)] {
            let tool = run(stand_in(dir.path(), "mios-everything", source));
            let tool = tool
                .args(["--json", "probe"])
                .env("EVERYTHING_CLI", &client);
            let answer = tool.refused("\"error\":\"everything_unreachable\"")?;
            has(&answer, &["latest es.exe"])?;
            assert_eq!(answer.contains("9.9.9.99"), pinned);
        }
        lacks(shipped, &["everything_cli_version"])
    }),
];
#[test]
fn disks_and_media() {
    table(CASES);
}

// AI-hint: Tests of the virtual machine tools: the OVMF firmware library that proves Secure Boot enrollment from content, never from names.
// AI-related: src/mios-rs/mios-tests/src/support.rs, src/mios-rs/mios-tests/src/audio_video_gpu.rs, tools/find-ovmf-firmware.sh
use crate::support::*;
use std::{
    fs,
    path::{Path, PathBuf},
};

const GLOBAL: &str = "8be4df61-93ca-11d2-aa0d-00e098032b8c";
const DB: &str = "d719b2cb-3d3a-4596-a3bc-dad00e67656f";
const ENABLE: &str = "f0a30bc7-af08-4556-99c4-001009c93a44";
const RSA: &str = "3c5766e8-269c-4e34-aa14-ed776e85b3b6";
const SHA256: &str = "c1c41626-504c-4092-aca9-41f936934328";
const X509: &str = "a5c059a1-94e4-4aa7-87b5-ab155c2bf072";
/// A self-signed P-256 certificate for C=DE with one critical extension.
const CERTIFICATE: &str = "\
    3082013b3081e1a003020102020101300a06082a8648ce3d040302300d310b3009060355040613024445301e170d\
    3236313232353032343132305a170d3336313232323032343132305a300d310b3009060355040613024445305930\
    1306072a8648ce3d020106082a8648ce3d0301070342000425c354df3555b6b1da96351f2f33dc5e1aa57c1a286a\
    6922ad8e5bb261c3599b3d7de009730e5644d745b9cbf952a376b52666c92c29db1ea9a5cbedd303f688a3323030\
    300f0603551d130101ff040530030101ff301d0603551d0e0416041425b39dda6bc6a6a432cbdcc72034fbd56c54\
    2b15300a06082a8648ce3d0403020349003046022100ace25249bcace67ef80657c7c5d7338b51a44dbe6365ba93\
    7d6ddd28674eface022100b58463c97b82a8a5a5e4fe8782f5752e1882870a2ee24e311320e25ad9d3c93d";
const ENROLLED: &str = r#"["secure-boot","enrolled-keys"]"#;

/// A UEFI variable: name, vendor, payload, state, attributes.
type Variable = (&'static str, &'static str, Vec<u8>, u8, u32);

/// A GUID in the byte order firmware stores it.
fn guid(value: &str) -> Vec<u8> {
    let hex = value.replace('-', "");
    let byte = |i: usize| u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).unwrap();
    [3, 2, 1, 0, 5, 4, 7, 6, 8, 9, 10, 11, 12, 13, 14, 15]
        .map(byte)
        .to_vec()
}

fn bytes(hex: &str) -> Vec<u8> {
    let byte = |i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap();
    (0..hex.len()).step_by(2).map(byte).collect()
}

fn words(values: &[u32]) -> Vec<u8> {
    values.iter().flat_map(|v| v.to_le_bytes()).collect()
}

/// A signature list with one entry.
fn list(kind: &str, payload: &[u8]) -> Vec<u8> {
    let size = 16 + payload.len() as u32;
    let head = [guid(kind), words(&[28 + size, 0, size]), guid(GLOBAL)].concat();
    [&head, payload].concat()
}

/// The live, authenticated PK, KEK and db plus the enable switch of an enrolled template.
fn keys() -> Vec<Variable> {
    let rsa = list(RSA, &[&[0x80][..], &[0x11; 254], &[1]].concat());
    vec![
        ("PK", GLOBAL, rsa.clone(), 0x3f, 0x27),
        ("KEK", GLOBAL, rsa, 0x3f, 0x27),
        ("db", DB, list(SHA256, &[0x22; 32]), 0x3f, 0x27),
        ("SecureBootEnable", ENABLE, vec![1], 0x3f, 3),
    ]
}

/// A 4 KiB firmware volume with a variable store, in the authenticated or the standard layout.
fn store(variables: &[Variable], authenticated: bool) -> Vec<u8> {
    let mut data = vec![0; 16];
    data.extend(guid("fff12b8d-7696-4c8b-a985-2747075b4f50"));
    data.extend(4096u64.to_le_bytes());
    data.extend(b"_FVH");
    data.extend(words(&[0x800, 72, 0x0200_0000, 1, 4096, 0, 0]));
    let sum = data.chunks(2).fold(0u16, |sum, w| {
        sum.wrapping_add(u16::from_le_bytes([w[0], w[1]]))
    });
    data[50..52].copy_from_slice(&sum.wrapping_neg().to_le_bytes());
    data.extend(guid(if authenticated {
        "aaf32c78-947b-439a-a180-2e144ec37792"
    } else {
        "ddcf3616-3275-4164-98b6-fe85707ffe7d"
    }));
    data.extend(words(&[4096 - 72, 0xfe5a, 0]));
    for (name, vendor, payload, state, attributes) in variables {
        let name: Vec<u8> = name
            .encode_utf16()
            .chain([0])
            .flat_map(u16::to_le_bytes)
            .collect();
        data.extend([0xaa, 0x55, *state, 0]);
        data.extend(attributes.to_le_bytes());
        // Monotonic count, timestamp and key index exist only in the authenticated layout.
        data.extend(vec![0; if authenticated { 28 } else { 0 }]);
        data.extend(words(&[name.len() as u32, payload.len() as u32]));
        data.extend([guid(vendor), name, payload.clone()].concat());
        data.resize(data.len().next_multiple_of(4), 0xff);
    }
    data.resize(4096, 0xff);
    data
}

/// A private /usr/share with firmware images and one firmware descriptor.
struct Share(tempfile::TempDir);
impl Share {
    fn new() -> Share {
        Share(tempfile::tempdir().unwrap())
    }
    fn path(&self, name: &str) -> PathBuf {
        self.0.path().join(name)
    }
    fn image(&self, name: &str, data: &[u8]) -> PathBuf {
        fs::write(self.path(name), data).unwrap();
        self.path(name)
    }
    /// A valid CODE image and a VARS image holding these variables.
    fn pair(&self, variables: &[Variable]) -> (PathBuf, PathBuf) {
        (
            self.image("OVMF_CODE.fd", &store(&[], true)),
            self.image("OVMF_VARS.fd", &store(variables, true)),
        )
    }
    fn descriptor(&self, code: &Path, vars: &Path, features: &str, formats: [&str; 2]) {
        write(
            &self.path("descriptors/10-fixture.json"),
            &format!(
                r#"{{"description":"fixture","features":{features},"mapping":{{"device":"flash",
                "executable":{{"filename":{code:?},"format":"{}"}},
                "nvram-template":{{"filename":{vars:?},"format":"{}"}}}}}}"#,
                formats[0], formats[1]
            ),
        );
    }
    /// One function of the sourced library.
    fn call(&self, function: &str, args: &[&Path]) -> Run {
        run("bash")
            .args([
                "-c",
                "source tools/find-ovmf-firmware.sh; \"$@\"",
                "ovmf",
                function,
            ])
            .args(args)
            .env("OVMF_SHARE_ROOT", self.0.path())
            .env("OVMF_FWDESC_DIR", self.path("descriptors"))
            .limit(20)
    }
    fn expect(&self, function: &str, args: &[&Path], code: i32, starts: &str) -> Check {
        self.expect_run(self.call(function, args), code, starts)
            .map_err(|e| format!("{function}: {e}").into())
    }
    fn expect_run(&self, call: Run, code: i32, starts: &str) -> Check {
        let done = call.done()?;
        if done.code != code || !done.out.starts_with(starts) {
            return Err(format!("expected {code} {starts:?}, got {done:?}").into());
        }
        Ok(())
    }
}

/// Whether the library reads this image as `starts`, with exit code `code`.
fn enrollment(data: &[u8], code: i32, starts: &str) -> Check {
    let share = Share::new();
    // The name claims Secure Boot; only the content may decide.
    let vars = share.image("OVMF_VARS.secboot.fd", data);
    share.expect("ovmf_vars_enrollment", &[&vars], code, starts)
}

pub const CASES: &[Case] = &[
    (
        "OVMF keys are read from both variable store layouts",
        || {
            for authenticated in [true, false] {
                enrollment(&store(&keys(), authenticated), 0, "ENROLLED")?;
                enrollment(&store(&[], authenticated), 0, "BLANK")?;
            }
            Ok(())
        },
    ),
    ("OVMF enrollment needs every live, well-formed key", || {
        type Break = fn(&mut Vec<Variable>);
        const INCOMPLETE: &str = "UNKNOWN incomplete live PK/KEK/db enrollment: ";
        const EMPTY: &str = "UNKNOWN PK empty or missing authenticated";
        const DISABLED: &str = "UNKNOWN Secure Boot enable intent absent or disabled";
        let broken: &[(Break, &str)] = &[
            (|k| k[0].2.clear(), EMPTY),
            (|k| k[0].4 = 7, EMPTY),
            (|k| k[0].3 = 0x3c, INCOMPLETE),
            (|k| k[0].3 = 0x3d, INCOMPLETE),
            (|k| k[0].3 = 0x3e, INCOMPLETE),
            (|k| k[0].3 = 0x7f, INCOMPLETE),
            (|k| k[0].1 = DB, INCOMPLETE),
            (|k| k.truncate(1), INCOMPLETE),
            (|k| k[3].2 = vec![0], DISABLED),
            (|k| k.truncate(3), DISABLED),
            (
                |k| k[0].2 = b"not a signature list".to_vec(),
                "UNKNOWN PK signature list header truncated",
            ),
            (
                |k| k.push(k[0].clone()),
                "UNKNOWN ambiguous duplicate live variable PK",
            ),
        ];
        for (row, (change, why)) in broken.iter().enumerate() {
            let mut keys = keys();
            change(&mut keys);
            enrollment(&store(&keys, true), 1, why).map_err(|e| format!("row {row}: {e}"))?;
        }
        Ok(())
    }),
    ("an OVMF certificate must be strict DER", || {
        let with = |hex: &str| {
            let mut keys = keys();
            keys[2].2 = list(X509, &bytes(hex));
            store(&keys, true)
        };
        enrollment(&with(CERTIFICATE), 0, "ENROLLED")?;
        const WHY: &str = "UNKNOWN db certificate invalid";
        enrollment(&with(&format!("{CERTIFICATE}00")), 1, WHY)?;
        enrollment(&with(&CERTIFICATE[2..]), 1, WHY)?;
        for (what, from, to) in [
            ("length", "3082", "3083"),
            ("version", "a003020102", "a003020101"),
            ("serial number", "020101", "030101"),
            ("country", "13024445", "1302445f"),
            ("month", "170d32363132", "170d32363133"),
            ("curve", "06082a8648ce3d0301", "05082a8648ce3d0301"),
            ("wide text", "13024445", "1c024445"),
            ("DSA numbers", "06072a8648ce3d0201", "06072a8648ce380401"),
            ("critical flag", "0101ff", "010101"),
        ] {
            let broken = CERTIFICATE.replacen(from, to, 1);
            assert_ne!(broken, CERTIFICATE, "{what}");
            enrollment(&with(&broken), 1, WHY).map_err(|e| format!("{what}: {e}"))?;
        }
        Ok(())
    }),
    ("a cut OVMF variable or store is refused", || {
        let whole = store(&keys(), true);
        enrollment(&whole[..300], 1, "UNKNOWN truncated firmware volume")?;
        let mut data = whole;
        data[140..144].copy_from_slice(&4096u32.to_le_bytes());
        enrollment(&data, 1, "UNKNOWN invalid or truncated variable sizes")
    }),
    (
        "another tool's key listing proves no OVMF enrollment",
        || {
            let share = Share::new();
            let vars = share.image("OVMF_VARS.fd", &store(&[], true));
            let tools = share.path("bin");
            stand_in(
                &tools,
                "virt-fw-vars",
                "#!/bin/sh\nprintf 'PK: fake\\nKEK: fake\\ndb: fake\\n'\n",
            );
            let call = share.call("ovmf_vars_enrollment", &[&vars]);
            share.expect_run(call.path_first(&tools), 0, "BLANK")
        },
    ),
    ("OVMF names prove neither capability nor a pair", || {
        let share = Share::new();
        for name in ["OVMF_CODE.secboot.fd", "OVMF_CODE.secboot.qcow2"] {
            let code = share.image(name, &store(&[], true));
            share.expect("ovmf_sb_capability", &[&code], 1, "unknown no validated")?;
        }
        let code = share.image("OVMF_CODE_4M.fd", &store(&[], true));
        let vars = share.image("OVMF_VARS_4M.fd", &store(&keys(), true));
        share.expect(
            "ovmf_pair_status",
            &[&code, &vars],
            1,
            "REJECT UNPROVEN_PAIR",
        )?;
        share.expect("find_vars_for_code", &[&code], 1, "")
    }),
    (
        "an OVMF descriptor with valid images proves the pair",
        || {
            let share = Share::new();
            let (code, vars) = share.pair(&keys());
            share.descriptor(&code, &vars, ENROLLED, ["raw", "raw"]);
            share.expect("ovmf_pair_status", &[&code, &vars], 0, "OK ")?;
            share.expect("ovmf_sb_capability", &[&code], 0, "yes ")?;
            let found = format!("{}\n", vars.display());
            share.expect("find_vars_for_code", &[&code], 0, &found)?;

            let (code, vars) = share.pair(&[]);
            share.descriptor(&code, &vars, "[]", ["raw", "raw"]);
            share.expect("ovmf_pair_status", &[&code, &vars], 0, "OK ")?;
            share.expect("ovmf_sb_capability", &[&code], 0, "no ")
        },
    ),
    ("an OVMF descriptor cannot bless broken images", || {
        let share = Share::new();
        let (code, vars) = share.pair(&keys());
        let pair: &[&Path] = &[&code, &vars];
        share.descriptor(&code, &vars, ENROLLED, ["qcow2", "raw"]);
        share.expect("ovmf_pair_status", pair, 1, "REJECT FORMAT_MISMATCH")?;

        share.descriptor(&code, &vars, ENROLLED, ["raw", "raw"]);
        let mut checksum = store(&[], true);
        checksum[50] ^= 1;
        for (data, why) in [
            (
                &b"empty or truncated"[..],
                "invalid firmware-volume signature/size",
            ),
            (&checksum, "invalid firmware-volume checksum"),
        ] {
            fs::write(&code, data)?;
            let why = format!("REJECT INVALID_FIRMWARE {why}");
            share.expect("ovmf_pair_status", pair, 1, &why)?;
            share.expect("ovmf_sb_capability", &[&code], 1, &format!("unknown {why}"))?;
        }

        share.pair(&[]);
        let why = "REJECT DESCRIPTOR_ENROLLMENT_MISMATCH BLANK";
        share.expect("ovmf_pair_status", pair, 1, why)
    }),
    ("OVMF install publishes only a verified new file", || {
        let share = Share::new();
        let vars = share.image("OVMF_VARS.fd", &store(&keys(), true));
        let target = share.path("target");
        write(&target.join("existing.fd"), "keep this");
        let install = |name: &str, code: &Path| {
            let args = [&vars, &target, Path::new(name), code];
            share.call("ovmf_install_verified_vars", &args)
        };
        let (none, missing) = (Path::new(""), share.path("missing_CODE.fd"));
        share.expect_run(install("existing.fd", none), 1, "refusing to overwrite")?;
        share.expect_run(
            install("new.fd", &missing),
            1,
            "refusing to install: REJECT CODE_MISSING",
        )?;
        share.expect_run(install("published.fd", none), 0, "installed")?;
        let tools = share.path("bin");
        stand_in(
            &tools,
            "cp",
            "#!/bin/sh\nfor target do :; done\nprintf corrupt > \"$target\"\n",
        );
        share.expect_run(
            install("corrupt.fd", none).path_first(&tools),
            1,
            "copied candidate failed",
        )?;

        assert_eq!(fs::read(target.join("existing.fd"))?, b"keep this");
        assert_eq!(fs::read(target.join("published.fd"))?, fs::read(&vars)?);
        // Nothing else stays behind, not even a partial copy.
        assert_eq!(fs::read_dir(&target)?.count(), 2);
        Ok(())
    }),
    (
        "OVMF reads qcow2 images but not their backing files",
        || {
            if !installed("qemu-img") {
                return skip("qemu-img is not installed");
            }
            let share = Share::new();
            let (code, raw) = share.pair(&keys());
            let vars = share.path("OVMF_VARS.qcow2");
            run("qemu-img")
                .args(["convert", "-f", "raw", "-O", "qcow2"])
                .args([&raw, &vars])
                .ok()?;
            share.descriptor(&code, &vars, ENROLLED, ["raw", "qcow2"]);
            share.expect("ovmf_pair_status", &[&code, &vars], 0, "OK ")?;

            fs::remove_file(&vars)?;
            run("qemu-img")
                .args(["create", "-f", "qcow2", "-F", "raw", "-b"])
                .args([&raw, &vars])
                .ok()?;
            share.expect("ovmf_vars_enrollment", &[&vars], 1, "UNKNOWN qcow2 image")
        },
    ),
];

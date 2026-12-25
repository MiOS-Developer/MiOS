// AI-hint: Build steps for the firmware finder: which CODE and VARS files belong together, and what a firmware image really holds.
// AI-related: src/mios-rs/mios-runtime/src/port/mios_build_step.rs, tools/find-ovmf-firmware.sh
//! Every step reads files only. `ovmf-volume` and `ovmf-varstore` print one line and fail on an image they cannot prove.
use super::Step;
use crate::support::{quiet_pipe, Json};
use std::{fs::File, io::Read};

pub const STEPS: &[Step] = &[
    ("ovmf-descriptors", |args| step(args, descriptors)),
    ("ovmf-volume", |args| {
        step(args, |path| {
            let checked =
                read(path).and_then(|data| Ok(volume(&data, 0).map_err(|rule| IMAGE[rule])?));
            checked.map_err(|why| format!("REJECT INVALID_FIRMWARE {why}\n"))?;
            Ok("OK verified firmware-volume header and block map\n".into())
        })
    }),
    ("ovmf-varstore", |args| {
        step(args, |path| {
            let data = read(path).map_err(|why| format!("UNKNOWN unreadable: {why}\n"))?;
            varstore(&data)
                .map(|state| state + "\n")
                .map_err(|why| format!("UNKNOWN {why}\n"))
        })
    }),
];

const LARGEST: usize = 64 << 20;
const GLOBAL: &str = "8be4df61-93ca-11d2-aa0d-00e098032b8c";
const SIGNATURES: &str = "d719b2cb-3d3a-4596-a3bc-dad00e67656f";
const ENABLE: &str = "f0a30bc7-af08-4556-99c4-001009c93a44";
const RSA2048: &str = "3c5766e8-269c-4e34-aa14-ed776e85b3b6";
const X509: &str = "a5c059a1-94e4-4aa7-87b5-ab155c2bf072";
const SHA256: &str = "c1c41626-504c-4092-aca9-41f936934328";

/// Runs `read` on the one path given and prints its answer, also a refusal.
fn step(args: &[String], read: fn(&str) -> Result<String, String>) -> i32 {
    let [path] = args else {
        eprintln!("mios-build-step: this step takes one path");
        return 2;
    };
    quiet_pipe();
    let answer = read(path);
    print!("{}", answer.as_ref().unwrap_or_else(|why| why));
    i32::from(answer.is_err())
}

/// The file, cut just above the size every reader refuses.
fn read(path: &str) -> Result<Vec<u8>, String> {
    let mut data = Vec::new();
    let done =
        File::open(path).and_then(|file| file.take(LARGEST as u64 + 1).read_to_end(&mut data));
    done.map(|_| data).map_err(|error| {
        let text = error.to_string();
        let text = text.split(" (os error").next().unwrap_or_default();
        format!(
            "[Errno {}] {text}: '{path}'",
            error.raw_os_error().unwrap_or(0)
        )
    })
}

/// A line per split-flash descriptor of the folder: file, CODE, VARS, features, both formats, description.
fn descriptors(folder: &str) -> Result<String, String> {
    let folder = folder.trim_end_matches('/');
    let entries = std::fs::read_dir(format!("{folder}/"));
    let mut files: Vec<String> = (entries.into_iter())
        .flatten()
        .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
        .filter(|name| name.ends_with(".json") && !name.starts_with('.'))
        .map(|name| format!("{folder}/{name}"))
        .collect();
    files.sort();
    Ok(files.iter().filter_map(|path| descriptor(path)).collect())
}

fn descriptor(path: &str) -> Option<String> {
    let data = Json::parse(&std::fs::read_to_string(path).ok()?).ok()?;
    let mapping = data.get("mapping")?;
    let is = |key, want| mapping.get(key).map(|value| value.as_str() == Some(want));
    if is("device", "flash") != Some(true) || is("mode", "split") == Some(false) {
        return None;
    }
    let image = |key| {
        let image = mapping.get(key)?;
        let format = image.get("format")?.as_str()?;
        let known = ["raw", "qcow2"].contains(&format);
        known.then_some((image.get("filename")?.as_str()?, format))
    };
    let ((code, code_format), (vars, vars_format)) =
        (image("executable")?, image("nvram-template")?);
    let mut features = match data.get("features") {
        None => Vec::new(),
        Some(Json::List(items)) => items.iter().map(Json::as_str).collect::<Option<Vec<_>>>()?,
        Some(_) => return None,
    };
    let odd = |c: char| !c.is_alphanumeric() && !"-_".contains(c);
    let about = data.get("description").map_or(Some(""), Json::as_str)?;
    let fields = [path, code, vars, about].concat();
    if [code, vars].contains(&"")
        || fields.contains(['\t', '\r', '\n'])
        || features
            .iter()
            .any(|name| name.is_empty() || name.contains(odd))
    {
        return None;
    }
    features.sort_unstable();
    let or_dash = |text: &str| (if text.is_empty() { "-" } else { text }).to_owned();
    let (features, about) = (or_dash(&features.join(",")), or_dash(about));
    Some(format!(
        "{path}\t{code}\t{vars}\t{features}\t{code_format}:{vars_format}\t{about}\n"
    ))
}

/// The little-endian number in `size` bytes.
fn number(data: &[u8], at: usize, size: usize) -> usize {
    data[at..at + size]
        .iter()
        .rev()
        .fold(0, |sum, byte| sum << 8 | usize::from(*byte))
}

fn guid(raw: &[u8]) -> String {
    let [a, b, c] = [(0, 4), (4, 2), (6, 2)].map(|(at, size)| number(raw, at, size));
    let end = raw[8..16]
        .iter()
        .fold(0u64, |sum, byte| sum << 8 | u64::from(*byte));
    format!(
        "{a:08x}-{b:04x}-{c:04x}-{:04x}-{:012x}",
        end >> 48,
        end & 0xffff_ffff_ffff
    )
}

/// Why a firmware volume is refused, by rule: of any image, and of one that holds a variable store.
const IMAGE: [&str; 7] = [
    "invalid firmware-volume signature/size",
    "invalid firmware-volume bounds/revision",
    "invalid firmware-volume bounds/revision",
    "invalid firmware-volume checksum",
    "invalid block map",
    "unterminated block map",
    "block map disagrees with volume length",
];
const STORE: [&str; 7] = [
    "invalid or unsupported firmware-volume image",
    "truncated firmware volume or invalid header length",
    "invalid firmware-volume revision/checksum",
    "invalid firmware-volume revision/checksum",
    "invalid firmware block map",
    "unterminated firmware block map",
    "firmware block map disagrees with volume length",
];

/// Header and whole length of a sound firmware volume with `spare` bytes after its header, or the rule it breaks.
fn volume(data: &[u8], spare: usize) -> Result<(usize, usize), usize> {
    let rule = |row: usize, holds: bool| holds.then_some(()).ok_or(row);
    rule(
        0,
        (72..=LARGEST).contains(&data.len()) && data[40..44] == *b"_FVH",
    )?;
    let (length, header) = (number(data, 32, 8), number(data, 48, 2));
    let room = (header + spare..=data.len()).contains(&length);
    rule(1, header >= 72 && header % 2 == 0 && room)?;
    rule(2, data[54..56] == [0, 2])?;
    let sum = (0..header)
        .step_by(2)
        .fold(0, |sum, at| sum + number(data, at, 2));
    rule(3, sum & 0xffff == 0)?;
    let blocks = (56..header - 7).step_by(8);
    let mut total = 0u128;
    for (count, size) in blocks.map(|at| (number(data, at, 4), number(data, at + 4, 4))) {
        if (count, size) == (0, 0) {
            return rule(6, total == length as u128).map(|()| (header, length));
        }
        rule(4, count != 0 && size != 0)?;
        total += count as u128 * size as u128;
    }
    Err(5)
}

/// What the live variables of an EDK2 variable store say about Secure Boot; an error says why nothing is proven.
fn varstore(data: &[u8]) -> Result<String, String> {
    let (store, length) = volume(data, 28).map_err(|rule| STORE[rule])?;
    let size = number(data, store + 16, 4);
    let end = store + size;
    if size < 28 || end > length || data[store + 20..store + 22] != [0x5a, 0xfe] {
        return Err("truncated, unformatted, or unhealthy variable store".into());
    }
    let (header, sizes_at, vendor_at) = match guid(&data[store..]).as_str() {
        "aaf32c78-947b-439a-a180-2e144ec37792" => (60, 36, 44),
        "ddcf3616-3275-4164-98b6-fe85707ffe7d" => (32, 8, 16),
        _ => return Err("unsupported variable-store signature".into()),
    };
    let mut active: Vec<(String, String, &[u8], usize)> = Vec::new();
    let mut at = (store + 28).next_multiple_of(4);
    while at < end && data[at..end].iter().any(|byte| *byte != 0xff) {
        if at + header > end || data[at..at + 2] != [0xaa, 0x55] {
            return Err(format!("truncated or invalid variable header at {at:#x}"));
        }
        let [name_size, size] = [0, 4].map(|more| number(data, at + sizes_at + more, 4));
        let from = at + header + name_size;
        if !(2..=4096).contains(&name_size)
            || name_size % 2 != 0
            || size > 262_144
            || from + size > end
        {
            return Err(format!("invalid or truncated variable sizes at {at:#x}"));
        }
        let name: Vec<u16> = (at + header..from)
            .step_by(2)
            .map(|at| number(data, at, 2) as u16)
            .collect();
        let name = match name.split_last() {
            Some((0, name)) if !name.contains(&0) => String::from_utf16(name).ok(),
            _ => None,
        };
        let name = name.ok_or(format!("invalid variable name at {at:#x}"))?;
        match data[at + 2] {
            // Only an added variable is live; the others are records of old ones.
            0x3f => {
                let vendor = guid(&data[at + vendor_at..]);
                if active.iter().any(|live| live.0 == name && live.1 == vendor) {
                    return Err(format!("ambiguous duplicate live variable {name}"));
                }
                active.push((
                    name,
                    vendor,
                    &data[from..from + size],
                    number(data, at + 4, 4),
                ));
            }
            0x3c..=0x3e | 0x7f => {}
            state => return Err(format!("unsupported variable state {state:#x}")),
        }
        at = (from + size).next_multiple_of(4);
    }
    let live = |name: &str, vendor: &str| {
        active
            .iter()
            .find(|live| live.0 == name && live.1 == vendor)
    };
    let keys = [("PK", GLOBAL), ("KEK", GLOBAL), ("db", SIGNATURES)];
    let seen: Vec<_> = keys
        .iter()
        .filter_map(|(name, vendor)| live(name, vendor))
        .collect();
    if seen.is_empty() {
        return Ok("BLANK no live PK/KEK/db in their UEFI namespaces".into());
    }
    if seen.len() < keys.len() {
        let names: Vec<&str> = seen.iter().map(|live| live.0.as_str()).collect();
        return Err(format!(
            "incomplete live PK/KEK/db enrollment: {}",
            names.join(",")
        ));
    }
    for (name, _, lists, attributes) in seen {
        if lists.is_empty() || attributes & 0x27 != 0x27 {
            return Err(format!(
                "{name} empty or missing authenticated NV/BS/RT attributes"
            ));
        }
        signatures(name, lists)?;
    }
    if let Some(revoked) = live("dbx", SIGNATURES).filter(|live| !live.2.is_empty()) {
        signatures("dbx", revoked.2)?;
    }
    if live("SetupMode", GLOBAL).is_some_and(|live| live.2 != [0]) {
        return Err("SetupMode contradicts enrollment".into());
    }
    if live("SecureBootEnable", ENABLE)
        .or(live("SecureBoot", GLOBAL))
        .is_none_or(|live| live.2 != [1])
    {
        return Err("Secure Boot enable intent absent or disabled".into());
    }
    Ok("ENROLLED live authenticated PK+KEK+db signature lists and enable intent verified; runtime enforcement is not measured".into())
}

/// Every EFI_SIGNATURE_LIST in `data` must be whole, of a known kind and hold well-formed entries.
fn signatures(name: &str, mut data: &[u8]) -> Result<(), String> {
    let mut entries = 0;
    while !data.is_empty() {
        if data.len() < 28 {
            return Err(format!("{name} signature list header truncated"));
        }
        let [size, header, entry] = [16, 20, 24].map(|at| number(data, at, 4));
        if header != 0 || entry <= 16 || size <= 28 || (size - 28) % entry != 0 || size > data.len()
        {
            return Err(format!("{name} signature list size invalid"));
        }
        let kind = guid(data);
        if ![RSA2048, X509, SHA256].contains(&kind.as_str()) || (name == "PK" && kind == SHA256) {
            return Err(format!("{name} unsupported signature type"));
        }
        for signature in data[28..size].chunks(entry) {
            let payload = &signature[16..];
            let (sound, what) = match kind.as_str() {
                RSA2048 => (
                    payload.len() == 256 && payload[255] & 1 == 1,
                    "invalid RSA2048 entry",
                ),
                SHA256 => (payload.len() == 32, "invalid SHA256 entry"),
                _ => (
                    certificate(payload),
                    "certificate invalid or cryptography unavailable",
                ),
            };
            if !sound {
                return Err(format!("{name} {what}"));
            }
            entries += 1;
        }
        data = &data[size..];
    }
    if entries == 0 || (name == "PK" && entries != 1) {
        return Err(format!("{name} must contain valid signature entries"));
    }
    Ok(())
}

/// DER values one after another; every reader takes the next one or refuses.
struct Der<'a>(&'a [u8]);
impl<'a> Der<'a> {
    fn any(&mut self) -> Option<(u8, &'a [u8])> {
        let (&[tag, first], rest) = self.0.split_first_chunk()?;
        let (size, rest) = match first {
            0..=0x7f => (usize::from(first), rest),
            0x81..=0x84 => {
                let (bytes, rest) = rest.split_at_checked(usize::from(first & 0x7f))?;
                let size = bytes
                    .iter()
                    .fold(0, |sum, byte| sum << 8 | usize::from(*byte));
                (bytes[0] != 0 && size > 0x7f).then_some((size, rest))?
            }
            _ => return None,
        };
        let (value, rest) = rest.split_at_checked(size)?;
        self.0 = rest;
        (tag & 0x1f != 0x1f).then_some((tag, value))
    }
    fn one(&mut self, tag: u8) -> Option<&'a [u8]> {
        self.any()
            .filter(|value| value.0 == tag)
            .map(|value| value.1)
    }
    /// `read` on the content of the next value, which it must use up.
    fn inside(&mut self, tag: u8, read: impl FnOnce(&mut Self) -> Option<()>) -> Option<()> {
        let mut content = Der(self.one(tag)?);
        read(&mut content)?;
        content.0.is_empty().then_some(())
    }
    fn maybe(&mut self, tag: u8, read: impl FnOnce(&mut Self) -> Option<()>) -> Option<()> {
        if self.0.first() == Some(&tag) {
            self.inside(tag, read)
        } else {
            Some(())
        }
    }
    fn all(&mut self, mut read: impl FnMut(&mut Self) -> Option<()>) -> Option<()> {
        while !self.0.is_empty() {
            read(self)?;
        }
        Some(())
    }
    /// A number in its shortest form.
    fn integer(&mut self) -> Option<&'a [u8]> {
        let value = self.one(2)?;
        let longer = matches!(value, [] | [0, 0..=0x7f, ..] | [0xff, 0x80..=0xff, ..]);
        (!longer).then_some(value)
    }
    /// One of at most `most` bytes and not below zero.
    fn natural(&mut self, most: usize) -> Option<()> {
        let value = self.integer()?;
        (value[0] < 0x80 && value.len() <= most).then_some(())
    }
    /// The bits must fill their bytes but for the zero ones the first byte counts.
    fn bits(&mut self) -> Option<()> {
        let (unused, bytes) = std::mem::take(&mut self.0).split_first()?;
        let last = u16::from(*bytes.last().unwrap_or(&1));
        (*unused < 8 && last & ((1 << unused) - 1) == 0).then_some(())
    }
    /// An object identifier: every part in its shortest form and within 32 bits.
    fn oid(&mut self) -> Option<&'a [u8]> {
        let raw = self.one(6)?;
        let sound = |part: &[u8]| {
            let value = part.iter().try_fold(0u32, |sum, byte| {
                Some(sum.checked_mul(128)? + u32::from(byte & 0x7f))
            });
            part[0] != 0x80 && value.is_some()
        };
        let whole = raw.last()? & 0x80 == 0 && raw.len() <= 63;
        (whole && raw.split_inclusive(|byte| byte & 0x80 == 0).all(sound)).then_some(raw)
    }
    /// An algorithm; the parameters of the RSA, DSA, elliptic curve and SHA-2 ones must be of their kind.
    fn algorithm(&mut self) -> Option<()> {
        const RSA: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 1, 1];
        const ECDSA: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 4];
        const SHA2: &[u8] = &[0x60, 0x86, 0x48, 1, 0x65, 3, 4, 2];
        const CURVE_KEY: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 2, 1];
        const DSA_KEY: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x38, 4, 1];
        self.inside(0x30, |found| match (found.oid()?, found.0.first()) {
            (DSA_KEY, _) => {
                found.inside(0x30, |key| (0..3).try_for_each(|_| key.natural(usize::MAX)))
            }
            (CURVE_KEY, Some(6)) => found.oid().map(drop),
            (CURVE_KEY, Some(0x30)) => {
                found.inside(0x30, |curve| curve.all(|part| part.any().map(drop)))
            }
            (CURVE_KEY, _) => found.inside(5, |_| Some(())),
            (_, None) => Some(()),
            // The hash, mask and two numbers of an RSA-PSS signature, each one optional.
            ([front @ .., 10], _) if front == RSA => found.inside(0x30, |pss| {
                pss.maybe(0xa0, Der::algorithm)?;
                pss.maybe(0xa1, |mask| {
                    mask.inside(0x30, |mask| mask.oid().and(mask.algorithm()))
                })?;
                pss.maybe(0xa2, |salt| salt.natural(3))?;
                pss.maybe(0xa3, |trailer| trailer.natural(3))
            }),
            (kind, _)
                if [RSA, ECDSA, SHA2]
                    .iter()
                    .any(|front| kind.starts_with(front)) =>
            {
                found.inside(5, |_| Some(()))
            }
            // DSA with SHA-2 and the Ed25519 family have none.
            ([0x60, 0x86, 0x48, 1, 0x65, 3, 4, 3, 1..=4] | [0x2b, 0x65, 0x6e..=0x71], _) => None,
            _ => found.any().map(drop),
        })
    }
    fn name(&mut self) -> Option<()> {
        let printable = |b: &u8| b.is_ascii_alphanumeric() || b" '()+,-./:=?".contains(b);
        self.inside(0x30, |names| {
            names.all(|names| {
                names.inside(0x31, |set| {
                    let mut last: &[u8] = &[];
                    set.all(|set| {
                        let before = set.0;
                        set.inside(0x30, |pair| {
                            pair.oid()?;
                            match pair.any()? {
                                (0x13, text) => text.iter().all(printable),
                                (0x1c, text) => text.len() % 4 == 0,
                                (0x1e, text) => text.len() % 2 == 0,
                                _ => true,
                            }
                            .then_some(())
                        })?;
                        let whole = &before[..before.len() - set.0.len()];
                        (std::mem::replace(&mut last, whole) <= whole).then_some(())
                    })
                })
            })
        })
    }
    fn time(&mut self) -> Option<()> {
        let (tag, text) = self.any()?;
        let text = std::str::from_utf8(text).ok()?;
        let whole = match (tag, text.len()) {
            (0x17, 13) => format!("{}{text}", if text < "5" { 20 } else { 19 }),
            (0x18, 15) => text.to_owned(),
            _ => return None,
        };
        let digits = whole.strip_suffix('Z')?;
        // The parser also takes signs, spaces and a leap second.
        let plain = digits.bytes().all(|byte| byte.is_ascii_digit()) && &digits[12..] < "60";
        let time = chrono::NaiveDateTime::parse_from_str(digits, "%Y%m%d%H%M%S");
        (plain && time.is_ok()).then_some(())
    }
}

/// Whether `der` is exactly one X.509 certificate in strict DER; whom it names and trusts is not judged.
fn certificate(der: &[u8]) -> bool {
    let mut whole = Der(der);
    let read = whole.inside(0x30, |signed| {
        signed.inside(0x30, |body| {
            // Only version 3 is written; version 1 is the default.
            body.maybe(0xa0, |version| (version.one(2)? == [2]).then_some(()))?;
            body.integer()?;
            body.algorithm()?;
            body.name()?;
            body.inside(0x30, |validity| validity.time().and(validity.time()))?;
            body.name()?;
            body.inside(0x30, |key| key.algorithm().and(key.inside(3, Der::bits)))?;
            body.maybe(0x81, Der::bits)?;
            body.maybe(0x82, Der::bits)?;
            body.maybe(0xa3, |extensions| {
                extensions.inside(0x30, |rows| {
                    rows.all(|rows| {
                        rows.inside(0x30, |row| {
                            row.oid()?;
                            // DER leaves out the default, so only "critical" may be written.
                            row.maybe(1, |critical| {
                                (std::mem::take(&mut critical.0) == [0xff]).then_some(())
                            })?;
                            row.one(4).map(drop)
                        })
                    })
                })
            })
        })?;
        signed.algorithm()?;
        signed.inside(3, Der::bits)
    });
    read.is_some() && whole.0.is_empty()
}

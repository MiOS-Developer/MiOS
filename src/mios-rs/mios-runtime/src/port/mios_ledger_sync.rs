// AI-hint: Appends to, verifies and replicates hash-chained ledgers between storage pools, refusing tampered or forked chains.
// AI-related: usr/libexec/mios/storage/mios-ledger-sync, usr/lib/systemd/system/mios-ledger-sync.service, usr/share/mios/mios.toml
use crate::support::{self, Json, Outcome};
use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fs::{self, File},
    io::Write,
    path::{Component, Path, PathBuf},
    sync::LazyLock,
};

pub const TOOLS: &[crate::Tool] = &[("mios-ledger-sync", main)];

const GENESIS: &str = "0000000000000000000000000000000000000000000000000000000000000000";
const USAGE: &str = "usage: mios-ledger-sync [-h] [--json] [--secret-key SECRET_KEY] [COMMAND]

Transactional ledger replication and integrity verification

commands (default: sync between the configured pools):
  append --dir DIR --payload JSON_OR_FILE   add a transaction block
  verify --dir DIR                          check the whole chain
  sync [--src DIR] [--dst DIR] [--reconciliation-log FILE]
                                            copy missing blocks to the destination
  status --dir DIR                          show the chain state and latest block

options:
  -h, --help               show this help message and exit
  --json                   format output as JSON
  --secret-key SECRET_KEY  HMAC key for block signatures (or MIOS_LEDGER_SECRET_KEY)";

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn sha256(text: &str) -> String {
    hex(&Sha256::digest(text))
}

fn sign(key: &str, text: &str) -> Outcome<String> {
    let mut mac = Hmac::<Sha256>::new_from_slice(key.as_bytes())?;
    mac.update(text.as_bytes());
    Ok(hex(&mac.finalize().into_bytes()))
}

fn now() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Micros, false)
}

fn text(value: &str) -> Json {
    Json::Str(value.into())
}

fn dict(rows: Vec<(&str, Json)>) -> Json {
    Json::Dict(rows.into_iter().map(|(k, v)| (k.into(), v)).collect())
}

/// `os.path.abspath`: `..` is resolved in the text, not on disk.
fn absolute(path: &str) -> std::io::Result<PathBuf> {
    let mut whole = std::env::current_dir()?;
    for part in Path::new(path).components() {
        match part {
            Component::ParentDir => {
                whole.pop();
            }
            Component::CurDir => {}
            other => whole.push(other),
        }
    }
    Ok(whole)
}

/// Starts the string that stands for an integer beyond 64 bits in a Json tree. `untag` refuses
/// real strings that contain it, and `plain` turns the stand-in back into digits.
const WIDE: &str = "\u{0}int:";

fn plain(json: String) -> String {
    let mut parts = json.split("\"\\u0000int:");
    let mut out = parts.next().unwrap_or_default().to_owned();
    for part in parts {
        // The first quote closes the stand-in, which holds only digits.
        let (digits, rest) = part.split_once('"').unwrap_or((part, ""));
        out.push_str(digits);
        out.push_str(rest);
    }
    out
}

fn canonical(value: &Json) -> String {
    plain(value.compact(true, false))
}

/// Parse JSON with exactly rounded floats. serde_json may miss a float by its last digit, which
/// would change the payload hash, so numbers travel through it as strings tagged `n` (text is `s`).
fn parse(source: &str) -> Outcome<Json> {
    static TOKEN: LazyLock<Result<regex::Regex, regex::Error>> = LazyLock::new(|| {
        regex::Regex::new(
            r#""((?:[^"\\]|\\.)*)"|(-?(?:0|[1-9][0-9]*)(?:\.[0-9]+)?(?:[eE][+-]?[0-9]+)?|NaN|-?Infinity)"#,
        )
    });
    let token = TOKEN.as_ref()?;
    let tagged = token.replace_all(source, |found: &regex::Captures| match found.get(2) {
        Some(number) => format!("\"n{}\"", number.as_str()),
        None => format!("\"s{}\"", &found[1]),
    });
    let tree = serde_json::from_str(&tagged).map_err(|tagged_error| {
        // Positions in the tagged text mean nothing to the reader.
        serde_json::from_str::<Json>(source)
            .err()
            .unwrap_or(tagged_error)
    })?;
    untag(tree)
}

fn genuine(text: &str) -> Outcome<String> {
    if text.contains(WIDE) {
        return Err("a string holds a reserved character sequence".into());
    }
    Ok(text.into())
}

fn untag(tree: Json) -> Outcome<Json> {
    Ok(match tree {
        Json::Str(tagged) => match tagged.strip_prefix('n') {
            Some(number) if number.contains(['.', 'e', 'E', 'N', 'I']) => {
                Json::Float(number.parse()?)
            }
            // Python's own limit on the digits of an integer.
            Some(number) if number.trim_start_matches('-').len() > 4300 => {
                return Err("integer has more than 4300 digits".into())
            }
            Some(number) => number
                .parse()
                .map_or_else(|_| Json::Str(format!("{WIDE}{number}")), Json::Int),
            None => Json::Str(genuine(&tagged[1..])?),
        },
        Json::List(rows) => Json::List(rows.into_iter().map(untag).collect::<Outcome<_>>()?),
        Json::Dict(rows) => {
            let row = |(key, value): (String, Json)| -> Outcome<_> {
                let key = key.strip_prefix('s').ok_or("object key is not a string")?;
                Ok((genuine(key)?, untag(value)?))
            };
            Json::Dict(rows.into_iter().map(row).collect::<Outcome<_>>()?)
        }
        other => other,
    })
}

fn load(path: &Path) -> Outcome<Json> {
    fs::read_to_string(path)
        .map_err(Into::into)
        .and_then(|source| parse(&source))
        .map_err(|error| format!("{}: {error}", path.display()).into())
}

struct Block {
    index: i64,
    timestamp: String,
    prev_hash: String,
    payload: Json,
    payload_hash: String,
    block_hash: String,
    signature: Option<String>,
}

impl Block {
    fn next(head: Option<&Block>, payload: Json, key: Option<&str>) -> Outcome<Block> {
        let mut block = Block {
            index: head.map_or(0, |head| head.index.wrapping_add(1)),
            timestamp: now(),
            prev_hash: head.map_or(GENESIS, |head| &head.block_hash).into(),
            payload_hash: sha256(&canonical(&payload)),
            payload,
            block_hash: String::new(),
            signature: None,
        };
        block.block_hash = block.header_hash();
        block.signature = key.map(|key| sign(key, &block.block_hash)).transpose()?;
        Ok(block)
    }

    fn header_hash(&self) -> String {
        sha256(&format!(
            "{}:{}:{}:{}",
            self.index, self.timestamp, self.prev_hash, self.payload_hash
        ))
    }

    fn from_json(data: &Json) -> Outcome<Block> {
        let field = |name: &str| {
            data.get(name)
                .ok_or_else(|| format!("Corrupted block missing field '{name}'"))
        };
        let string = |name: &str| -> Outcome<String> {
            let value = field(name)?.as_str();
            Ok(value
                .ok_or_else(|| format!("Corrupted block field '{name}' is not a string"))?
                .into())
        };
        Ok(Block {
            index: match field("index")? {
                Json::Int(index) => *index,
                _ => return Err("Corrupted block field 'index' is not an integer".into()),
            },
            timestamp: string("timestamp")?,
            prev_hash: string("prev_hash")?,
            payload: field("payload")?.clone(),
            payload_hash: string("payload_hash")?,
            block_hash: string("block_hash")?,
            signature: match data.get("signature") {
                None | Some(Json::Null) => None,
                Some(_) => Some(string("signature")?),
            },
        })
    }

    fn to_json(&self) -> Json {
        let mut rows = vec![
            ("index", Json::Int(self.index)),
            ("timestamp", text(&self.timestamp)),
            ("prev_hash", text(&self.prev_hash)),
            ("payload", self.payload.clone()),
            ("payload_hash", text(&self.payload_hash)),
            ("block_hash", text(&self.block_hash)),
        ];
        if let Some(signature) = &self.signature {
            rows.push(("signature", text(signature)));
        }
        dict(rows)
    }

    /// The first thing wrong with this block after `prev`, or None.
    fn fault(&self, prev: Option<&Block>, key: Option<&str>) -> Outcome<Option<String>> {
        let index = self.index;
        let payload_hash = sha256(&canonical(&self.payload));
        let block_hash = self.header_hash();
        let (due, parent) = prev.map_or((0, GENESIS), |prev| {
            (prev.index.wrapping_add(1), prev.block_hash.as_str())
        });
        let fault = if self.payload_hash != payload_hash {
            format!(
                "Block {index} payload hash mismatch (computed {payload_hash} != stored {})",
                self.payload_hash
            )
        } else if self.block_hash != block_hash {
            format!(
                "Block {index} block hash mismatch (computed {block_hash} != stored {})",
                self.block_hash
            )
        } else if index != due {
            match prev {
                None => format!("Genesis block index must be 0, got {index}"),
                Some(prev) => format!(
                    "Sequence discontinuity: block {index} followed {}",
                    prev.index
                ),
            }
        } else if self.prev_hash != parent {
            match prev {
                None => format!(
                    "Genesis block prev_hash must be '{GENESIS}', got '{}'",
                    self.prev_hash
                ),
                Some(_) => format!(
                    "Block {index} prev_hash '{}' does not match parent block_hash '{parent}'",
                    self.prev_hash
                ),
            }
        } else if let Some(key) = key {
            let stored = self.signature.as_deref().unwrap_or_default().as_bytes();
            let wanted = sign(key, &self.block_hash)?;
            if stored.is_empty() {
                format!("Block {index} missing signature when secret_key enforcement is enabled")
            } else if stored.len() != wanted.len()
                || stored
                    .iter()
                    .zip(wanted.as_bytes())
                    .fold(0, |diff, (a, b)| diff | (a ^ b))
                    != 0
            {
                format!("Block {index} signature verification failed")
            } else {
                return Ok(None);
            }
        } else {
            return Ok(None);
        };
        Ok(Some(fault))
    }
}

/// Every block of the ledger in `dir`, in file name order. Creates the ledger directory.
fn blocks(dir: &str) -> Outcome<Vec<Block>> {
    let store = absolute(dir)?.join("blocks");
    let context = |error: std::io::Error| format!("{}: {error}", store.display());
    fs::create_dir_all(&store).map_err(context)?;
    let mut names = Vec::new();
    for entry in fs::read_dir(&store).map_err(context)? {
        let name = entry?.file_name();
        if name
            .to_str()
            .is_some_and(|n| n.starts_with("block_") && n.ends_with(".json"))
        {
            names.push(name);
        }
    }
    names.sort_unstable();
    names
        .iter()
        .map(|name| {
            let path = store.join(name);
            Block::from_json(&load(&path)?)
                .map_err(|error| format!("{}: {error}", path.display()).into())
        })
        .collect()
}

fn verify(blocks: &[Block], key: Option<&str>) -> Outcome<Vec<String>> {
    let mut faults = Vec::new();
    let mut prev = None;
    for block in blocks {
        faults.extend(block.fault(prev, key)?);
        prev = Some(block);
    }
    Ok(faults)
}

fn replace(path: &Path, content: &str) -> std::io::Result<()> {
    let mut temporary = path.as_os_str().to_owned();
    temporary.push(".tmp");
    let mut file = File::create(&temporary)?;
    file.write_all(content.as_bytes())?;
    file.sync_all()?;
    fs::rename(&temporary, path)
}

fn add_line(path: &Path, row: &Json) -> std::io::Result<()> {
    let mut file = File::options().create(true).append(true).open(path)?;
    file.write_all((canonical(row) + "\n").as_bytes())
}

/// Write the block file, then the journal line, then the head pointer.
fn commit(dir: &str, block: &Block) -> Outcome<()> {
    let dir = absolute(dir)?;
    let row = block.to_json();
    let path = dir.join(format!("blocks/block_{:08}.json", block.index));
    replace(&path, &plain(row.pretty(2, false, false)))?;
    add_line(&dir.join("ledger.jsonl"), &row)?;
    let head = dict(vec![
        ("latest_index", Json::Int(block.index)),
        ("latest_hash", text(&block.block_hash)),
        ("updated_at", text(&block.timestamp)),
    ]);
    Ok(replace(
        &dir.join("head.json"),
        &head.pretty(2, false, true),
    )?)
}

fn replicate(src: &str, dst: &str, log: &str, key: Option<&str>) -> Outcome<(usize, usize, Json)> {
    let source = blocks(src)?;
    let held = blocks(dst)?;
    for (label, chain) in [
        ("Source ledger integrity failure", &source),
        ("Destination ledger integrity failure before sync", &held),
    ] {
        let faults = verify(chain, key)?;
        if !faults.is_empty() {
            return Err(format!("{label}: {}", faults.join("; ")).into());
        }
    }
    for (index, (ours, theirs)) in source.iter().zip(&held).enumerate() {
        if ours.block_hash != theirs.block_hash {
            return Err(format!(
                "Ledger fork/divergence detected at block index {index}: source hash {} != dest hash {}",
                ours.block_hash, theirs.block_hash
            )
            .into());
        }
    }
    // Both chains are valid and share a prefix, so each missing block links to the one before it.
    let missing = source.get(held.len()..).unwrap_or_default();
    for block in missing {
        let path = absolute(dst)?.join(format!("blocks/block_{:08}.json", block.index));
        if path.exists() {
            return Err(format!(
                "Block {} rejected during sync: the destination gained this block meanwhile",
                block.index
            )
            .into());
        }
        commit(dst, block)?;
    }
    let after = blocks(dst)?;
    let faults = verify(&after, key)?;
    if !faults.is_empty() {
        let faults = faults.join("; ");
        return Err(format!("Post-sync destination integrity check failed: {faults}").into());
    }
    let head = after.last();
    let report = dict(vec![
        ("status", text("synchronized")),
        ("source_dir", text(src)),
        ("dest_dir", text(dst)),
        ("synced_blocks", Json::Int(missing.len() as i64)),
        ("total_blocks", Json::Int(after.len() as i64)),
        (
            "latest_index",
            Json::Int(head.map_or(-1, |head| head.index)),
        ),
        (
            "latest_hash",
            text(head.map_or(GENESIS, |head| &head.block_hash)),
        ),
        ("timestamp", text(&now())),
    ]);
    if !log.is_empty() {
        let path = Path::new(log);
        if let Some(parent) = absolute(log)?.parent() {
            fs::create_dir_all(parent)?;
        }
        add_line(path, &report).map_err(|error| format!("{log}: {error}"))?;
    }
    Ok((missing.len(), after.len(), report))
}

/// The command and its options; flags hold an empty value.
struct Args(String, HashMap<&'static str, String>);

impl Args {
    fn get(&self, name: &str) -> Option<&str> {
        self.1.get(name).map(String::as_str)
    }
}

/// Errors name options, never their values: one of them is the signing key.
fn arguments(args: &[String]) -> Result<Args, String> {
    let mut parsed = Args("".into(), HashMap::new());
    let mut known: &[&'static str] = &["--json", "--secret-key"];
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let (name, inline) = arg
            .split_once('=')
            .map_or((arg.as_str(), None), |(name, value)| (name, Some(value)));
        if let "-h" | "--help" = name {
            parsed.1.insert("--help", String::new());
            return Ok(parsed);
        } else if let Some(option) = known.iter().find(|option| **option == name) {
            let value = match (*option, inline) {
                ("--json", None) => Some(""),
                ("--json", _) => None,
                // A value may look like a negative number or a phrase, not like an option.
                (_, None) => args
                    .next()
                    .map(String::as_str)
                    .filter(|v| !v.starts_with('-') || v.contains(' ') || v.parse::<f64>().is_ok()),
                _ => inline,
            };
            let value =
                value.ok_or_else(|| format!("argument {option}: wrong number of values"))?;
            parsed.1.insert(option, value.into());
        } else if name.starts_with('-') || !parsed.0.is_empty() {
            return Err(format!("unrecognized arguments: {name}"));
        } else {
            known = match arg.as_str() {
                "append" => &["--dir", "--payload"],
                "verify" | "status" => &["--dir"],
                "sync" => &["--src", "--dst", "--reconciliation-log"],
                _ => return Err(format!("argument command: invalid choice: '{arg}'")),
            };
            parsed.0 = arg.clone();
        }
    }
    let absent =
        |option: &&&str| matches!(**option, "--dir" | "--payload") && parsed.get(option).is_none();
    match known.iter().find(absent) {
        Some(option) => Err(format!("the following arguments are required: {option}")),
        None => Ok(parsed),
    }
}

fn execute(args: &Args) -> Outcome<i32> {
    let config = support::config().ok();
    let setting = |name: &str| {
        let ledger = support::at(config.as_ref()?, "storage.ledger")?;
        ledger.get(name)?.as_str().map(str::to_owned)
    };
    let given = |option: &str| {
        args.get(option)
            .filter(|v| !v.is_empty())
            .map(str::to_owned)
    };
    // A key that is not UTF-8 must stop the run, not turn signature checks off.
    let exported = match std::env::var("MIOS_LEDGER_SECRET_KEY") {
        Err(std::env::VarError::NotUnicode(_)) => {
            return Err("MIOS_LEDGER_SECRET_KEY is not valid UTF-8".into())
        }
        other => other.ok().filter(|key| !key.is_empty()),
    };
    let key = given("--secret-key")
        .or(exported)
        .or_else(|| setting("secret_key").filter(|key| !key.is_empty()));
    let key = key.as_deref();
    let json = args.get("--json").is_some();
    let show = |value: Json| println!("{}", plain(value.pretty(2, false, true)));
    let short = |hash: &str| hash.chars().take(16).collect::<String>();

    if matches!(args.0.as_str(), "" | "sync") {
        let pick = |option: &str, name: &str, default: &str| {
            given(option)
                .or_else(|| setting(name))
                .unwrap_or_else(|| default.into())
        };
        let src = pick(
            "--src",
            "default_hot_pool",
            "/var/lib/mios/cephfs/ledger/hot",
        );
        let dst = pick(
            "--dst",
            "default_bulk_pool",
            "/var/lib/mios/cephfs/ledger/bulk",
        );
        let log = pick(
            "--reconciliation-log",
            "reconciliation_log",
            "/var/log/mios/ledger-reconciliation.log",
        );
        let (synced, total, report) = replicate(&src, &dst, &log, key)
            .map_err(|error| format!("[ERROR] Ledger sync failed: {error}"))?;
        if json {
            show(report);
        } else {
            println!("[OK] Ledger sync complete: {synced} blocks synced (total {total})");
        }
        return Ok(0);
    }
    let dir = args.get("--dir").unwrap_or_default();
    let chain = blocks(dir)?;
    let head = chain.last();
    if args.0 == "append" {
        let source = args.get("--payload").unwrap_or_default();
        let payload = if Path::new(source).exists() {
            load(Path::new(source))?
        } else {
            parse(source).map_err(|error| format!("Invalid JSON payload: {error}"))?
        };
        let block = Block::next(head, payload, key)?;
        commit(dir, &block)?;
        if json {
            show(block.to_json());
        } else {
            println!(
                "[OK] Block {} appended (hash: {}...)",
                block.index,
                short(&block.block_hash)
            );
        }
        return Ok(0);
    }
    let faults = verify(&chain, key)?;
    let valid = faults.is_empty();
    let count = chain.len();
    let errors = Json::List(faults.iter().map(|fault| text(fault)).collect());
    match (args.0.as_str(), json) {
        ("status", true) => show(dict(vec![
            ("ledger_dir", text(dir)),
            ("valid", Json::Bool(valid)),
            ("total_blocks", Json::Int(count as i64)),
            ("head", head.map_or(Json::Null, Block::to_json)),
            ("errors", errors),
        ])),
        ("status", false) => {
            println!("Ledger: {dir}");
            println!(
                "Blocks: {count} (Valid: {})",
                if valid { "True" } else { "False" }
            );
            if let Some(head) = head {
                let hash = short(&head.block_hash);
                println!(
                    "Head: Index {} | Hash {hash}... | Timestamp {}",
                    head.index, head.timestamp
                );
            }
        }
        (_, true) => show(dict(vec![
            ("valid", Json::Bool(valid)),
            ("block_count", Json::Int(count as i64)),
            ("errors", errors),
            ("ledger_dir", text(dir)),
        ])),
        _ if valid => println!("[OK] Ledger chain valid ({count} blocks checked)."),
        _ => {
            println!(
                "[FAIL] Ledger chain verification failed ({} errors):",
                faults.len()
            );
            faults.iter().for_each(|fault| println!("  - {fault}"));
        }
    }
    Ok(i32::from(!valid && args.0 == "verify"))
}

fn main(args: &[String]) -> i32 {
    support::quiet_pipe();
    let done = match arguments(args) {
        Ok(args) if args.get("--help").is_some() => {
            println!("{USAGE}");
            Ok(0)
        }
        Ok(args) => execute(&args),
        Err(error) => {
            let usage = USAGE.lines().next().unwrap_or_default();
            eprintln!("{usage}\nmios-ledger-sync: error: {error}");
            Ok(2)
        }
    };
    done.unwrap_or_else(|error| {
        eprintln!("{error}");
        1
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    // Written by the Python program with the key "k1".
    const PYTHON_BLOCKS: [&str; 2] = [
        r#"{"block_hash":"6c4227d4defbd2b8a109f31e95dd00b07056ab207712cd3d2d18d4b8cc91274d","index":0,"payload":{"b":true,"n":[1,2.0,1e+20,{}],"t":1733333333.1234567,"é":"xé"},"payload_hash":"6ecc5bb9da89ccff6c3bee9fa2cd61e4a0e8e3b5afe95e3f85d87f6e817f8e2c","prev_hash":"0000000000000000000000000000000000000000000000000000000000000000","signature":"0554bd29f46f2fe08fb6b508e34484108a2f3cf656208e5cd4c334edfa26aa1e","timestamp":"2026-12-21T23:10:20.572349+00:00"}"#,
        r#"{"block_hash":"3ae23bc23c7d61e9bd56efdc13575a00bb6aa5dc261d5166ff8aec21fcf636c2","index":1,"payload":"s","payload_hash":"0f4657778ae14ff7aeeb2c2190ede79099aa9c4e8a9e54829462f0e92af659e5","prev_hash":"6c4227d4defbd2b8a109f31e95dd00b07056ab207712cd3d2d18d4b8cc91274d","signature":"8e4c146e0da83643abeccd53def67e5555f600d3c8bd1b208b7485da21f97f5a","timestamp":"2026-12-21T23:10:20.638994+00:00"}"#,
    ];

    #[test]
    fn ledgers_replicate_byte_for_byte_and_bad_chains_are_refused() {
        let root = tempfile::tempdir().unwrap();
        let dir = |name: &str| root.path().join(name).display().to_string();
        let (src, dst, fork, empty) = (dir("a"), dir("b"), dir("fork"), dir("c"));
        blocks(&src).unwrap();
        for row in PYTHON_BLOCKS {
            commit(&src, &Block::from_json(&parse(row).unwrap()).unwrap()).unwrap();
        }
        let wrong_key = vec![
            "Block 0 signature verification failed",
            "Block 1 signature verification failed",
        ];
        for (key, want) in [
            (None, vec![]),
            (Some("k1"), vec![]),
            (Some("no"), wrong_key),
        ] {
            let found = verify(&blocks(&src).unwrap(), key).unwrap();
            assert_eq!(found, want, "{key:?}");
        }
        for (key, code) in [("k1", 0), ("no", 1)] {
            let line = format!("--secret-key={key} verify --dir={src}");
            let args: Vec<_> = line.split(' ').map(String::from).collect();
            assert_eq!(main(&args), code, "{key}");
        }
        let log = dir("r/x.log");
        for copied in [2, 0] {
            assert_eq!(replicate(&src, &dst, &log, Some("k1")).unwrap().0, copied);
        }
        assert_eq!(fs::read_to_string(&log).unwrap().lines().count(), 2);
        let journal = fs::read_to_string(Path::new(&dst).join("ledger.jsonl")).unwrap();
        assert_eq!(journal, PYTHON_BLOCKS.join("\n") + "\n");

        let long = dir("long");
        let mut head: Option<Block> = None;
        blocks(&long).unwrap();
        for index in 0..150 {
            let block = Block::next(head.as_ref(), Json::Int(index), Some("k1")).unwrap();
            assert!(block.signature.is_some());
            commit(&long, &block).unwrap();
            head = Some(block);
        }
        let copy = dir("long-copy");
        assert_eq!(replicate(&long, &copy, "", None).unwrap().0, 150);
        let copied = blocks(&copy).unwrap();
        assert_eq!(copied.len(), 150);
        assert!(verify(&copied, Some("k1")).unwrap().is_empty());
        // A chain starts at block 0, which follows nothing.
        for (index, parent, why) in [
            (1, GENESIS.to_owned(), "Genesis block index must be 0"),
            (0, "1".repeat(64), "Genesis block prev_hash must be"),
        ] {
            let mut first = Block::next(None, Json::Int(1), None).unwrap();
            (first.index, first.prev_hash) = (index, parent);
            first.block_hash = first.header_hash();
            let found = verify(&[first], None).unwrap();
            assert!(found.len() == 1 && found[0].starts_with(why), "{found:?}");
        }

        let refused = |dst: &str, start: &str, held: usize| {
            let error = replicate(&src, dst, "", None).unwrap_err().to_string();
            assert!(error.starts_with(start), "{error}");
            assert_eq!(blocks(dst).unwrap().len(), held, "{start}");
        };
        blocks(&fork).unwrap();
        commit(&fork, &Block::next(None, Json::Int(7), None).unwrap()).unwrap();
        refused(&fork, "Ledger fork/divergence detected at block index 0", 1);
        let (later, held) = (dir("later"), blocks(&src).unwrap());
        blocks(&later).unwrap();
        commit(&later, &held[0]).unwrap();
        let other = Block::next(Some(&held[0]), Json::Int(7), None).unwrap();
        commit(&later, &other).unwrap();
        refused(
            &later,
            "Ledger fork/divergence detected at block index 1",
            2,
        );
        let path = Path::new(&src).join("blocks/block_00000001.json");
        fs::write(&path, PYTHON_BLOCKS[1].replace("\"s\"", "\"t\"")).unwrap();
        refused(
            &empty,
            "Source ledger integrity failure: Block 1 payload hash mismatch",
            0,
        );
        fs::write(&path, "{}").unwrap();
        let error = blocks(&src).err().unwrap().to_string();
        assert!(
            error.ends_with("Corrupted block missing field 'index'"),
            "{error}"
        );

        // Blocks link by hash, and each sync copies only the new ones.
        let payloads = [
            r#"{"uid":1000,"action":"create"}"#,
            r#"{"nested":{"z":10,"y":20}}"#,
            r#"{"status":"approved"}"#,
            "3",
            "4",
        ];
        let (grown, copy, log) = (dir("grown"), dir("copy"), dir("grown.log"));
        let command = |line: String| {
            let words: Vec<_> = line.split(' ').map(str::to_owned).collect();
            execute(&arguments(&words).unwrap()).unwrap()
        };
        let check = |dir: &str| command(format!("--secret-key k verify --dir {dir}"));
        for (new, total) in [(&payloads[..3], 3), (&payloads[3..], 5)] {
            for payload in new {
                let line = format!("--secret-key k append --dir {grown} --payload {payload}");
                assert_eq!(command(line), 0, "{payload}");
            }
            let (synced, count, report) = replicate(&grown, &copy, &log, Some("k")).unwrap();
            assert_eq!((synced, count), (new.len(), total));
            assert_eq!(report.get("status"), Some(&text("synchronized")));
            assert_eq!((check(&copy), blocks(&copy).unwrap().len()), (0, total));
        }
        let counts: Vec<_> = fs::read_to_string(&log)
            .unwrap()
            .lines()
            .map(|line| parse(line).unwrap().get("synced_blocks").cloned())
            .collect();
        assert_eq!(counts, [Some(Json::Int(3)), Some(Json::Int(2))]);
        let mut chain = blocks(&copy).unwrap();
        let mut parent = GENESIS;
        for (index, (block, payload)) in chain.iter().zip(payloads).enumerate() {
            let seen = (block.index, block.prev_hash.as_str(), &block.payload);
            assert_eq!(seen, (index as i64, parent, &parse(payload).unwrap()));
            parent = &block.block_hash;
        }
        assert_eq!(
            chain[1].payload_hash,
            "43bcbc50e399ade64defadd44a55ce70de7884ba89316476c0b54a0b8f8a1822"
        );
        chain[1].prev_hash = "f".repeat(64);
        chain[1].block_hash = chain[1].header_hash();
        let faults = verify(&chain[..2], None).unwrap();
        assert!(faults[0].contains("does not match parent"), "{faults:?}");
        commit(&copy, &chain[1]).unwrap();
        assert_eq!(check(&copy), 1);

        // `..` is folded in the text, so a missing directory on the way is neither needed nor made.
        let through_missing = format!("{empty}/../gone/../fork");
        assert_eq!(blocks(&through_missing).unwrap().len(), 1);
        assert!(!root.path().join("gone").exists());
    }

    #[test]
    fn json_and_arguments_parse_exactly_or_are_refused() {
        for (source, want) in [
            (
                r#"{"a":[-0,-0.0,0.1,1e400,NaN,8.41e21,123456789.12345679],"n1":"n\"2","s":null}"#,
                r#"{"a":[0,-0.0,0.1,Infinity,NaN,8.41e+21,123456789.12345679],"n1":"n\"2","s":null}"#,
            ),
            (
                r#"{"b":18446744073709551616,"a":["\"",-99999999999999999999]}"#,
                r#"{"a":["\"",-99999999999999999999],"b":18446744073709551616}"#,
            ),
        ] {
            assert_eq!(canonical(&parse(source).unwrap()), want);
        }
        for bad in [
            "{1:2}",
            "01",
            "1.",
            "[1 2]",
            "\"a",
            "'a'",
            "",
            "{bad",
            r#""\u0000int:5""#,
            r#"["a\"\u0000int:5"]"#,
        ] {
            assert!(parse(bad).is_err(), "{bad}");
        }
        // The messages never repeat a value: one could be the signing key.
        let unknown_key = Some("unrecognized arguments: --secret-key");
        for (line, want) in [
            ("--json --secret-key=k append --dir=d --payload -5", None),
            (
                "verify",
                Some("the following arguments are required: --dir"),
            ),
            ("sync --secret-key hush", unknown_key),
            ("sync --secret-key=hush", unknown_key),
            (
                "sync --src --dst x",
                Some("argument --src: wrong number of values"),
            ),
        ] {
            let args: Vec<String> = line.split(' ').map(String::from).collect();
            assert_eq!(arguments(&args).err().as_deref(), want, "{line}");
        }
    }
}

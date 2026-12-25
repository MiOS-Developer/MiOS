// AI-hint: Artifact verification gate for mios-gate: validates OCI descriptor closure, non-executing SafeTensors/GGUF headers, and OpenAI SFT/DPO JSONL datasets.
// AI-related: src/mios-rs/mios-gate/src/main.rs, usr/share/doc/mios/adr/0027-dual-tier-oci-ai-artifacts.md

use crate::Report;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

const CHECK: &str = "artifact";

const SECRET_PATTERNS: [&str; 5] = [
    "ghp_",
    "sk-",
    "BEGIN PRIVATE KEY",
    "BEGIN OPENSSH PRIVATE KEY",
    "password =",
];

fn cannot_run(why: impl Into<String>) -> Report {
    Report {
        check: CHECK.to_string(),
        ok: false,
        could_not_run: Some(why.into()),
        summary: String::new(),
        findings: Vec::new(),
    }
}

/// Checks OpenAI Chat SFT format in `var/lib/mios/training/sft.jsonl`.
fn check_sft(path: &Path, findings: &mut Vec<String>) {
    let content = match std::fs::read_to_string(path) {
        Ok(c) => c,
        Err(e) => {
            findings.push(format!(
                "{}: failed to read SFT dataset: {e}",
                path.display()
            ));
            return;
        }
    };

    let mut line_count = 0;
    for (idx, line) in content.lines().enumerate() {
        let line_no = idx + 1;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        line_count += 1;

        // Check secret patterns
        scan_secrets(path, line_no, line, findings);

        // Parse JSON
        let val: serde_json::Value = match serde_json::from_str(trimmed) {
            Ok(v) => v,
            Err(e) => {
                findings.push(format!(
                    "{}:{}: failed to parse JSON: {e}",
                    path.display(),
                    line_no
                ));
                continue;
            }
        };

        // Validate "messages" array
        let Some(messages) = val.get("messages").and_then(|m| m.as_array()) else {
            findings.push(format!(
                "{}:{}: missing or invalid 'messages' array",
                path.display(),
                line_no
            ));
            continue;
        };

        if messages.is_empty() {
            findings.push(format!(
                "{}:{}: 'messages' array is empty",
                path.display(),
                line_no
            ));
            continue;
        }

        let mut has_assistant = false;
        for (m_idx, msg) in messages.iter().enumerate() {
            let Some(role) = msg.get("role").and_then(|r| r.as_str()) else {
                findings.push(format!(
                    "{}:{}: message[{m_idx}] missing string 'role'",
                    path.display(),
                    line_no
                ));
                continue;
            };

            if role != "system" && role != "user" && role != "assistant" {
                findings.push(format!(
                    "{}:{}: message[{m_idx}] invalid role {:?}, must be system, user, or assistant",
                    path.display(),
                    line_no,
                    role
                ));
            }

            let Some(content_str) = msg.get("content").and_then(|c| c.as_str()) else {
                findings.push(format!(
                    "{}:{}: message[{m_idx}] missing string 'content'",
                    path.display(),
                    line_no
                ));
                continue;
            };

            if content_str.trim().is_empty() {
                findings.push(format!(
                    "{}:{}: message[{m_idx}] 'content' is empty",
                    path.display(),
                    line_no
                ));
            }

            if role == "assistant" && !content_str.trim().is_empty() {
                has_assistant = true;
            }
        }

        if !has_assistant {
            findings.push(format!(
                "{}:{}: missing assistant message with non-empty content",
                path.display(),
                line_no
            ));
        }
    }

    if line_count == 0 {
        findings.push(format!("{}: SFT dataset is empty", path.display()));
    }
}

/// Checks OpenAI Preference DPO format in `var/lib/mios/training/dpo.jsonl`.
fn check_dpo(path: &Path, findings: &mut Vec<String>) {
    let content = match std::fs::read_to_string(path) {
        Ok(c) => c,
        Err(e) => {
            findings.push(format!(
                "{}: failed to read DPO dataset: {e}",
                path.display()
            ));
            return;
        }
    };

    let mut line_count = 0;
    for (idx, line) in content.lines().enumerate() {
        let line_no = idx + 1;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        line_count += 1;

        // Check secret patterns
        scan_secrets(path, line_no, line, findings);

        // Parse JSON
        let val: serde_json::Value = match serde_json::from_str(trimmed) {
            Ok(v) => v,
            Err(e) => {
                findings.push(format!(
                    "{}:{}: failed to parse JSON: {e}",
                    path.display(),
                    line_no
                ));
                continue;
            }
        };

        // Validate "input" object with non-empty "messages" array
        let Some(input_obj) = val.get("input").and_then(|i| i.as_object()) else {
            findings.push(format!(
                "{}:{}: missing or invalid 'input' object",
                path.display(),
                line_no
            ));
            continue;
        };

        let Some(input_messages) = input_obj.get("messages").and_then(|m| m.as_array()) else {
            findings.push(format!(
                "{}:{}: missing or invalid 'messages' array in 'input'",
                path.display(),
                line_no
            ));
            continue;
        };

        if input_messages.is_empty() {
            findings.push(format!(
                "{}:{}: 'input.messages' array is empty",
                path.display(),
                line_no
            ));
        } else {
            for (m_idx, msg) in input_messages.iter().enumerate() {
                let Some(role) = msg.get("role").and_then(|r| r.as_str()) else {
                    findings.push(format!(
                        "{}:{}: input message[{m_idx}] missing string 'role'",
                        path.display(),
                        line_no
                    ));
                    continue;
                };

                if role != "system" && role != "user" && role != "assistant" {
                    findings.push(format!(
                        "{}:{}: input message[{m_idx}] invalid role {:?}",
                        path.display(),
                        line_no,
                        role
                    ));
                }

                let Some(content_str) = msg.get("content").and_then(|c| c.as_str()) else {
                    findings.push(format!(
                        "{}:{}: input message[{m_idx}] missing string 'content'",
                        path.display(),
                        line_no
                    ));
                    continue;
                };

                if content_str.trim().is_empty() {
                    findings.push(format!(
                        "{}:{}: input message[{m_idx}] 'content' is empty",
                        path.display(),
                        line_no
                    ));
                }
            }
        }

        // Validate "preferred_output"
        let pref = val.get("preferred_output");
        match pref.and_then(|p| p.as_array()) {
            Some(pref_arr) => {
                validate_assistant_messages(path, line_no, "preferred_output", pref_arr, findings);
            }
            None => {
                findings.push(format!(
                    "{}:{}: missing or invalid 'preferred_output' array",
                    path.display(),
                    line_no
                ));
            }
        }

        // Validate "non_preferred_output"
        let non_pref = val.get("non_preferred_output");
        match non_pref.and_then(|np| np.as_array()) {
            Some(non_pref_arr) => {
                validate_assistant_messages(
                    path,
                    line_no,
                    "non_preferred_output",
                    non_pref_arr,
                    findings,
                );
            }
            None => {
                findings.push(format!(
                    "{}:{}: missing or invalid 'non_preferred_output' array",
                    path.display(),
                    line_no
                ));
            }
        }

        // Validate distinct outputs
        if let (Some(p), Some(np)) = (pref, non_pref) {
            if p == np {
                findings.push(format!(
                    "{}:{}: 'preferred_output' and 'non_preferred_output' are identical",
                    path.display(),
                    line_no
                ));
            }
        }
    }

    if line_count == 0 {
        findings.push(format!("{}: DPO dataset is empty", path.display()));
    }
}

/// Validates that an array of messages contains only valid assistant messages with non-empty content.
fn validate_assistant_messages(
    path: &Path,
    line_no: usize,
    field_name: &str,
    messages: &[serde_json::Value],
    findings: &mut Vec<String>,
) {
    if messages.is_empty() {
        findings.push(format!(
            "{}:{}: '{}' array is empty",
            path.display(),
            line_no,
            field_name
        ));
        return;
    }

    for (idx, msg) in messages.iter().enumerate() {
        let Some(role) = msg.get("role").and_then(|r| r.as_str()) else {
            findings.push(format!(
                "{}:{}: {}[{idx}] missing string 'role'",
                path.display(),
                line_no,
                field_name
            ));
            continue;
        };

        if role != "assistant" {
            findings.push(format!(
                "{}:{}: {}[{idx}] invalid role {:?}, expected 'assistant'",
                path.display(),
                line_no,
                field_name,
                role
            ));
        }

        let Some(content_str) = msg.get("content").and_then(|c| c.as_str()) else {
            findings.push(format!(
                "{}:{}: {}[{idx}] missing string 'content'",
                path.display(),
                line_no,
                field_name
            ));
            continue;
        };

        if content_str.trim().is_empty() {
            findings.push(format!(
                "{}:{}: {}[{idx}] 'content' is empty",
                path.display(),
                line_no,
                field_name
            ));
        }
    }
}

/// Scans a text line for high-entropy secrets and private token patterns.
fn scan_secrets(path: &Path, line_no: usize, line: &str, findings: &mut Vec<String>) {
    for pattern in SECRET_PATTERNS {
        if line.contains(pattern) {
            findings.push(format!(
                "{}:{}: forbidden secret or private token pattern detected: {:?}",
                path.display(),
                line_no,
                pattern
            ));
        }
    }
}

/// The entries of `dir`. One that cannot be listed is a finding: whatever it
/// holds was not checked. One gone since its parent was listed holds nothing.
fn list_dir(dir: &Path, findings: &mut Vec<String>) -> Vec<PathBuf> {
    let listed = std::fs::read_dir(dir).and_then(|entries| {
        entries
            .map(|entry| entry.map(|e| e.path()))
            .collect::<std::io::Result<Vec<_>>>()
    });
    match listed {
        Ok(mut paths) => {
            paths.sort();
            paths
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(e) => {
            findings.push(format!(
                "{}: could not be listed, so its contents were not checked: {e}",
                dir.display()
            ));
            Vec::new()
        }
    }
}

/// Scans directories for safe weight deserialization.
fn scan_weights(dir: &Path, findings: &mut Vec<String>) {
    for path in list_dir(dir, findings) {
        if path.is_dir() {
            scan_weights(&path, findings);
        } else {
            check_weight_file(&path, findings);
        }
    }
}

/// Verifies individual weight file format.
fn check_weight_file(path: &Path, findings: &mut Vec<String>) {
    let file_name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
    let label = path.display().to_string();
    if !is_weight_name(file_name) {
        return;
    }
    let len = match std::fs::metadata(path) {
        Ok(meta) if meta.is_file() => meta.len(),
        Ok(_) => {
            findings.push(format!(
                "{label}: weight name on something that is not a file"
            ));
            return;
        }
        Err(e) => {
            findings.push(format!("{label}: failed to read metadata: {e}"));
            return;
        }
    };
    match File::open(path) {
        Ok(mut f) => check_weight_stream(&label, file_name, len, &mut f, findings),
        Err(e) => findings.push(format!("{label}: failed to open weight file: {e}")),
    }
}

/// Pickle-family extensions: loading them executes code.
fn is_unsafe_weight_name(file_name: &str) -> bool {
    let lower = file_name.to_ascii_lowercase();
    [".pt", ".bin", ".pickle", ".pkl"]
        .iter()
        .any(|ext| lower.ends_with(ext))
}

/// Names the weight rules apply to: pickle-family, GGUF and SafeTensors.
pub(crate) fn is_weight_name(file_name: &str) -> bool {
    let lower = file_name.to_ascii_lowercase();
    is_unsafe_weight_name(file_name) || lower.ends_with(".gguf") || lower.ends_with(".safetensors")
}

/// The weight rules over a stream positioned at the start of a `len`-byte
/// file named `file_name`, reported under `label`. Shared by files on disk
/// and entries inside OCI layer tarballs.
pub(crate) fn check_weight_stream(
    label: &str,
    file_name: &str,
    len: u64,
    r: &mut impl Read,
    findings: &mut Vec<String>,
) {
    let lower = file_name.to_ascii_lowercase();
    if is_unsafe_weight_name(file_name) {
        findings.push(format!(
            "{label}: unsafe weights deserialization format rejected (.pt, .bin, .pickle, .pkl)"
        ));
    } else if lower.ends_with(".gguf") {
        let mut magic = [0u8; 4];
        match r.read_exact(&mut magic) {
            Ok(()) if &magic != b"GGUF" => findings.push(format!(
                "{label}: invalid GGUF magic header: expected b\"GGUF\", found {magic:?}"
            )),
            Ok(()) => {}
            Err(e) => findings.push(format!("{label}: failed to read GGUF magic header: {e}")),
        }
    } else if lower.ends_with(".safetensors") {
        if len < 8 {
            findings.push(format!(
                "{label}: safetensors file size ({len} bytes) is less than 8 bytes"
            ));
            return;
        }
        let mut buf = [0u8; 8];
        if let Err(e) = r.read_exact(&mut buf) {
            findings.push(format!("{label}: failed to read safetensors header: {e}"));
            return;
        }
        let header_len = u64::from_le_bytes(buf);
        let payload = len - 8;
        if header_len == 0 {
            findings.push(format!("{label}: safetensors header length is 0"));
        } else if header_len > payload {
            findings.push(format!(
                "{label}: safetensors header length ({header_len}) exceeds payload size ({payload})"
            ));
        } else if header_len > SAFETENSORS_MAX_HEADER {
            findings.push(format!(
                "{label}: safetensors header length ({header_len}) exceeds the {SAFETENSORS_MAX_HEADER}-byte format limit"
            ));
        } else {
            check_safetensors_header(label, r, header_len, payload - header_len, findings);
        }
    }
}

/// The SafeTensors format caps the JSON header at 100 MB.
const SAFETENSORS_MAX_HEADER: u64 = 100_000_000;

/// Reads and decodes the SafeTensors JSON header: it must be an object whose
/// entries (other than `__metadata__`) each declare a string `dtype`, an
/// integer `shape` array and `data_offsets` `[begin, end]` inside the data
/// section that follows the header.
fn check_safetensors_header(
    label: &str,
    r: &mut impl Read,
    header_len: u64,
    data_len: u64,
    findings: &mut Vec<String>,
) {
    let mut header = vec![0u8; header_len as usize];
    if let Err(e) = r.read_exact(&mut header) {
        findings.push(format!(
            "{label}: failed to read safetensors JSON header: {e}"
        ));
        return;
    }
    let obj = match serde_json::from_slice::<serde_json::Value>(&header) {
        Ok(serde_json::Value::Object(o)) => o,
        Ok(_) => {
            findings.push(format!("{label}: safetensors header is not a JSON object"));
            return;
        }
        Err(e) => {
            findings.push(format!(
                "{label}: safetensors header is not valid JSON: {e}"
            ));
            return;
        }
    };
    for (name, tensor) in &obj {
        if name == "__metadata__" {
            continue;
        }
        let dtype_ok = tensor.get("dtype").and_then(|d| d.as_str()).is_some();
        let shape_ok = tensor
            .get("shape")
            .and_then(|s| s.as_array())
            .is_some_and(|a| a.iter().all(|v| v.as_u64().is_some()));
        let offsets = tensor
            .get("data_offsets")
            .and_then(|o| o.as_array())
            .filter(|a| a.len() == 2)
            .and_then(|a| Some((a[0].as_u64()?, a[1].as_u64()?)));
        if !dtype_ok || !shape_ok {
            findings.push(format!(
                "{label}: safetensors tensor {name:?} lacks a string 'dtype' or an integer 'shape'"
            ));
        }
        match offsets {
            Some((begin, end)) if begin <= end && end <= data_len => {}
            Some((begin, end)) => findings.push(format!(
                "{label}: safetensors tensor {name:?} data_offsets [{begin}, {end}] fall outside the {data_len}-byte data section"
            )),
            None => findings.push(format!(
                "{label}: safetensors tensor {name:?} lacks integer 'data_offsets' [begin, end]"
            )),
        }
    }
}

/// Recursively discovers OCI layout directories (containing `oci-layout`).
fn find_oci_layout_dirs(root: &Path, findings: &mut Vec<String>) -> Vec<PathBuf> {
    let mut layouts = Vec::new();
    if root.join("oci-layout").is_file() {
        layouts.push(root.to_path_buf());
    }
    find_oci_layouts_recursive(root, 0, &mut layouts, findings);
    layouts.sort();
    layouts.dedup();
    layouts
}

fn find_oci_layouts_recursive(
    dir: &Path,
    depth: usize,
    layouts: &mut Vec<PathBuf>,
    findings: &mut Vec<String>,
) {
    if depth > 4 {
        return;
    }
    for path in list_dir(dir, findings) {
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        if path.is_symlink()
            || !path.is_dir()
            || name.starts_with('.')
            || name == "target"
            || name == "node_modules"
        {
            continue;
        }
        if path.join("oci-layout").is_file() {
            layouts.push(path);
        } else {
            find_oci_layouts_recursive(&path, depth + 1, layouts, findings);
        }
    }
}

/// Deepest index -> index -> manifest chain the walker follows before reporting.
const MAX_DESCRIPTOR_DEPTH: usize = 8;

/// Parses `sha256`/`sha512` lowercase-hex digests only, so none can escape `blobs/`.
fn parse_digest(digest: &str) -> Option<(&str, &str)> {
    let (algo, hash) = digest.split_once(':')?;
    let want = match algo {
        "sha256" => 64,
        "sha512" => 128,
        _ => return None,
    };
    if hash.len() != want || !hash.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return None;
    }
    Some((algo, hash))
}

/// Resolves an OCI digest (e.g. `sha256:<hash>`) to its location in `blobs/<algo>/<hash>`.
fn resolve_blob_path(oci_dir: &Path, digest: &str) -> Option<PathBuf> {
    let (algo, hash) = parse_digest(digest)?;
    Some(oci_dir.join("blobs").join(algo).join(hash))
}

/// Streams `path` through the digest's algorithm and returns the lowercase hex.
fn hash_file(path: &Path, algo: &str) -> std::io::Result<String> {
    use sha2::Digest;
    fn run<D: sha2::Digest>(mut f: File, mut d: D) -> std::io::Result<Vec<u8>> {
        let mut buf = vec![0u8; 1 << 16];
        loop {
            let n = f.read(&mut buf)?;
            if n == 0 {
                break;
            }
            d.update(&buf[..n]);
        }
        Ok(d.finalize().to_vec())
    }
    let f = File::open(path)?;
    let raw = match algo {
        "sha512" => run(f, sha2::Sha512::new())?,
        _ => run(f, sha2::Sha256::new())?,
    };
    Ok(raw.iter().map(|b| format!("{b:02x}")).collect())
}

/// Verifies one descriptor: the blob exists, its size and its digest match.
/// When `expand` is set the blob is a manifest or an index, so its config,
/// layers and child manifests are verified too, recursively.
fn verify_descriptor(
    oci_dir: &Path,
    desc: &serde_json::Value,
    context: &str,
    expand: bool,
    depth: usize,
    visited: &mut std::collections::BTreeSet<String>,
    findings: &mut Vec<String>,
) {
    let Some(digest) = desc.get("digest").and_then(|d| d.as_str()) else {
        findings.push(format!("{context}: missing string 'digest'"));
        return;
    };
    let Some(expected_size) = desc.get("size").and_then(|s| s.as_u64()) else {
        findings.push(format!("{context}: missing integer 'size'"));
        return;
    };
    let (Some((algo, hash)), Some(blob_path)) =
        (parse_digest(digest), resolve_blob_path(oci_dir, digest))
    else {
        findings.push(format!("{context}: invalid digest format {:?}", digest));
        return;
    };
    if !blob_path.is_file() {
        findings.push(format!(
            "{context}: blob {digest} not found at {}",
            blob_path.display()
        ));
        return;
    }
    match std::fs::metadata(&blob_path) {
        Ok(meta) if meta.len() != expected_size => {
            findings.push(format!(
                "{context}: blob {digest} size mismatch: expected {expected_size} bytes, found {} bytes",
                meta.len()
            ));
            return;
        }
        Ok(_) => {}
        Err(e) => {
            findings.push(format!(
                "{context}: failed to read metadata for blob {}: {e}",
                blob_path.display()
            ));
            return;
        }
    }
    match hash_file(&blob_path, algo) {
        Ok(actual) if actual != hash => {
            findings.push(format!(
                "{context}: blob {digest} digest mismatch: content hashes to {algo}:{actual}"
            ));
            return;
        }
        Ok(_) => {}
        Err(e) => {
            findings.push(format!(
                "{context}: failed to hash blob {}: {e}",
                blob_path.display()
            ));
            return;
        }
    }
    if !expand {
        match desc.get("mediaType").and_then(|m| m.as_str()) {
            Some(media_type) => {
                crate::artifact_layers::scan_layer(&blob_path, media_type, context, findings);
            }
            None => findings.push(format!(
                "{context}: missing string 'mediaType', so its contents were not scanned"
            )),
        }
        return;
    }
    if !visited.insert(digest.to_string()) {
        return;
    }
    if depth >= MAX_DESCRIPTOR_DEPTH {
        findings.push(format!(
            "{context}: descriptor nesting deeper than {MAX_DESCRIPTOR_DEPTH} levels"
        ));
        return;
    }

    let child = match std::fs::read_to_string(&blob_path)
        .map_err(|e| e.to_string())
        .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).map_err(|e| e.to_string()))
    {
        Ok(v) => v,
        Err(e) => {
            findings.push(format!(
                "{context}: failed to parse manifest JSON at {}: {e}",
                blob_path.display()
            ));
            return;
        }
    };

    let (layers, nested) = (
        child.get("layers").and_then(|l| l.as_array()),
        child.get("manifests").and_then(|m| m.as_array()),
    );
    if layers.is_none() && nested.is_none() {
        findings.push(format!(
            "{context}: {digest} lists no 'layers' and no 'manifests', so nothing below it was checked"
        ));
    }
    if let Some(config_desc) = child.get("config") {
        verify_descriptor(
            oci_dir,
            config_desc,
            &format!("manifest {digest} config"),
            false,
            depth + 1,
            visited,
            findings,
        );
    }
    if let Some(layers) = layers {
        for (l_idx, layer_desc) in layers.iter().enumerate() {
            verify_descriptor(
                oci_dir,
                layer_desc,
                &format!("manifest {digest} layer[{l_idx}]"),
                false,
                depth + 1,
                visited,
                findings,
            );
        }
    }
    // A nested index: every child manifest is walked the same way.
    if let Some(nested) = nested {
        for (n_idx, n_desc) in nested.iter().enumerate() {
            verify_descriptor(
                oci_dir,
                n_desc,
                &format!("index {digest} manifests[{n_idx}]"),
                true,
                depth + 1,
                visited,
                findings,
            );
        }
    }
}

/// Validates an OCI image layout directory for Merkle descriptor closure.
fn check_oci_layout(oci_dir: &Path, findings: &mut Vec<String>) {
    let layout_path = oci_dir.join("oci-layout");
    match std::fs::read_to_string(&layout_path) {
        Ok(text) => match serde_json::from_str::<serde_json::Value>(&text) {
            Ok(val) => {
                let version = val.get("imageLayoutVersion").and_then(|v| v.as_str());
                match version {
                    Some(v) if !v.trim().is_empty() => {}
                    Some(_) => findings.push(format!(
                        "{}: 'imageLayoutVersion' is empty",
                        layout_path.display()
                    )),
                    None => findings.push(format!(
                        "{}: missing 'imageLayoutVersion' in oci-layout",
                        layout_path.display()
                    )),
                }
            }
            Err(e) => findings.push(format!(
                "{}: failed to parse oci-layout as JSON: {e}",
                layout_path.display()
            )),
        },
        Err(e) => findings.push(format!(
            "{}: failed to read oci-layout: {e}",
            layout_path.display()
        )),
    }

    let index_path = oci_dir.join("index.json");
    if !index_path.is_file() {
        findings.push(format!(
            "{}: missing index.json in OCI layout",
            oci_dir.display()
        ));
        return;
    }

    let index_val = match std::fs::read_to_string(&index_path) {
        Ok(text) => match serde_json::from_str::<serde_json::Value>(&text) {
            Ok(v) => v,
            Err(e) => {
                findings.push(format!(
                    "{}: failed to parse index.json as JSON: {e}",
                    index_path.display()
                ));
                return;
            }
        },
        Err(e) => {
            findings.push(format!(
                "{}: failed to read index.json: {e}",
                index_path.display()
            ));
            return;
        }
    };

    let manifests = match index_val.get("manifests").and_then(|m| m.as_array()) {
        Some(m) if !m.is_empty() => m,
        Some(_) => {
            findings.push(format!(
                "{}: 'manifests' array is empty in index.json",
                index_path.display()
            ));
            return;
        }
        None => {
            findings.push(format!(
                "{}: missing 'manifests' array in index.json",
                index_path.display()
            ));
            return;
        }
    };

    let mut visited = std::collections::BTreeSet::new();
    for (m_idx, manifest_desc) in manifests.iter().enumerate() {
        verify_descriptor(
            oci_dir,
            manifest_desc,
            &format!("{}: manifests[{m_idx}]", index_path.display()),
            true,
            0,
            &mut visited,
            findings,
        );
    }
}

pub fn check(root: &Path) -> Report {
    if !root.is_dir() {
        return cannot_run(format!(
            "root directory {} is not a directory",
            root.display()
        ));
    }

    let mut findings = Vec::new();

    // a) OpenAI Chat SFT format validation
    let sft_path = root.join("var/lib/mios/training/sft.jsonl");
    if sft_path.is_file() {
        check_sft(&sft_path, &mut findings);
    } else {
        findings.push(format!(
            "{}: SFT training dataset file is missing",
            sft_path.display()
        ));
    }

    // b) OpenAI Preference DPO format validation
    let dpo_path = root.join("var/lib/mios/training/dpo.jsonl");
    if dpo_path.is_file() {
        check_dpo(&dpo_path, &mut findings);
    } else {
        findings.push(format!(
            "{}: DPO training dataset file is missing",
            dpo_path.display()
        ));
    }

    // c) Non-executing safe weights deserialization
    let training_dir = root.join("var/lib/mios/training");
    if training_dir.exists() {
        scan_weights(&training_dir, &mut findings);
    }
    let models_dir = root.join("models");
    if models_dir.exists() {
        scan_weights(&models_dir, &mut findings);
    }

    // d) OCI Merkle Descriptor Closure
    let oci_layouts = find_oci_layout_dirs(root, &mut findings);
    for oci_dir in oci_layouts {
        check_oci_layout(&oci_dir, &mut findings);
    }

    let ok = findings.is_empty();
    let summary = if ok {
        "all AI artifacts conform to schema, safe deserialization, and OCI descriptor closure"
            .to_string()
    } else {
        format!("{} artifact violation(s) found", findings.len())
    };

    Report {
        check: CHECK.to_string(),
        ok,
        could_not_run: None,
        summary,
        findings,
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Rows that collect every failure and report them together. A row wants
    /// one fragment for each finding and no finding over, or why the check
    /// could not run.
    #[derive(Default)]
    pub(crate) struct Table {
        rows: usize,
        failed: Vec<String>,
    }

    impl Table {
        pub(crate) fn row(
            &mut self,
            name: &str,
            got: Result<Vec<String>, String>,
            want: Result<&[&str], &str>,
        ) {
            self.rows += 1;
            let wrong = match (&got, want) {
                (Err(got), Err(want)) if got.contains(want) => None,
                (Ok(got), Ok(want)) => {
                    let mut extra: Vec<&String> = got.iter().collect();
                    let mut missing = Vec::new();
                    for fragment in want {
                        match extra.iter().position(|f| f.contains(fragment)) {
                            Some(at) => drop(extra.remove(at)),
                            None => missing.push(fragment),
                        }
                    }
                    (!missing.is_empty() || !extra.is_empty())
                        .then(|| format!("missing {missing:#?}, unexpected {extra:#?}"))
                }
                _ => Some(format!("got {got:?}, want {want:?}")),
            };
            if let Some(wrong) = wrong {
                self.failed.push(format!("[{name}] {wrong}"));
            }
        }

        pub(crate) fn finish(self) {
            assert!(
                self.failed.is_empty(),
                "{} of {} rows failed:\n{}",
                self.failed.len(),
                self.rows,
                self.failed.join("\n")
            );
        }
    }

    /// A report as rows want it; its verdict must agree with its findings.
    pub(crate) fn verdict(report: Report) -> Result<Vec<String>, String> {
        match report.could_not_run {
            Some(why) => Err(why),
            None if report.ok == report.findings.is_empty() => Ok(report.findings),
            None => Err(format!("ok = {} with {:?}", report.ok, report.findings)),
        }
    }

    const SFT: &str = r#"{"messages":[{"role":"system","content":"sys prompt"},{"role":"user","content":"user question"},{"role":"assistant","content":"helpful response"}]}"#;
    const DPO: &str = r#"{"input":{"messages":[{"role":"system","content":"sys prompt"},{"role":"user","content":"user question"}]},"preferred_output":[{"role":"assistant","content":"preferred response"}],"non_preferred_output":[{"role":"assistant","content":"inferior response"}]}"#;

    /// Valid datasets with `files` written over them.
    fn tree(files: &[(&str, &[u8])]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let datasets: [(&str, &[u8]); 2] = [(SFT_FILE, SFT.as_bytes()), (DPO_FILE, DPO.as_bytes())];
        for (rel, bytes) in datasets.iter().chain(files) {
            let path = dir.path().join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, bytes).unwrap();
        }
        dir
    }

    const SFT_FILE: &str = "var/lib/mios/training/sft.jsonl";
    const DPO_FILE: &str = "var/lib/mios/training/dpo.jsonl";

    /// A SafeTensors file: header length, header, `data` zero bytes.
    fn safetensors(header: &[u8], data: usize) -> Vec<u8> {
        let mut bytes = (header.len() as u64).to_le_bytes().to_vec();
        bytes.extend_from_slice(header);
        bytes.extend(std::iter::repeat_n(0u8, data));
        bytes
    }

    #[test]
    fn datasets_and_weights() {
        const ST: &str = "models/model.safetensors";
        const GGUF: &str = "models/bad.gguf";
        let tensor = |end: u32| {
            safetensors(
                format!(r#"{{"w":{{"dtype":"F32","shape":[2],"data_offsets":[0,{end}]}}}}"#)
                    .as_bytes(),
                8,
            )
        };
        let sft_with_dpo_record = format!("{SFT}\n{{\"input\":{{\"messages\":[]}},\"preferred_output\":[],\"non_preferred_output\":[]}}\n");
        let mut t = Table::default();
        let rows: Vec<(&str, &str, Vec<u8>, &[&str])> = vec![
            ("clean datasets", "README", b"x".to_vec(), &[]),
            ("SFT without messages", SFT_FILE, br#"{"role":"user","content":"no messages array"}"#.to_vec(), &["sft.jsonl:1: missing or invalid 'messages' array"]),
            ("SFT holding a DPO record", SFT_FILE, sft_with_dpo_record.into_bytes(), &["sft.jsonl:2: missing or invalid 'messages' array"]),
            ("SFT with an unknown role", SFT_FILE, br#"{"messages":[{"role":"operator","content":"hello"}]}"#.to_vec(), &["message[0] invalid role \"operator\"", "missing assistant message"]),
            ("SFT with a token", SFT_FILE, br#"{"messages":[{"role":"user","content":"my token is ghp_1234567890abcdef"},{"role":"assistant","content":"redacted"}]}"#.to_vec(), &["sft.jsonl:1: forbidden secret or private token pattern detected: \"ghp_\""]),
            ("an empty SFT file", SFT_FILE, b"\n".to_vec(), &["SFT dataset is empty"]),
            ("DPO with identical outputs", DPO_FILE, br#"{"input":{"messages":[{"role":"user","content":"q"}]},"preferred_output":[{"role":"assistant","content":"same answer"}],"non_preferred_output":[{"role":"assistant","content":"same answer"}]}"#.to_vec(), &["'preferred_output' and 'non_preferred_output' are identical"]),
            ("a pickle", "models/weights.pickle", b"pickle bytecode".to_vec(), &["weights.pickle: unsafe weights deserialization format rejected (.pt, .bin, .pickle, .pkl)"]),
            ("a pickle in a subdirectory", "var/lib/mios/training/a/b/w.PT", b"x".to_vec(), &["w.PT: unsafe weights"]),
            ("a GGUF without its magic", GGUF, b"NOPE_NOT_GGUF".to_vec(), &["invalid GGUF magic header"]),
            ("a GGUF", GGUF, b"GGUF\x03\x00\x00\x00".to_vec(), &[]),
            ("a GGUF cut short", GGUF, b"GG".to_vec(), &["failed to read GGUF magic header"]),
            ("a safetensors cut short", ST, b"short".to_vec(), &["(5 bytes) is less than 8 bytes"]),
            ("a safetensors with no tensor", ST, safetensors(b"{}", 0), &[]),
            ("a safetensors", ST, tensor(8), &[]),
            ("a safetensors header that is not JSON", ST, safetensors(b"not json at all!", 0), &["header is not valid JSON"]),
            ("a tensor outside the data section", ST, tensor(64), &["data_offsets [0, 64] fall outside the 8-byte data section"]),
            ("a models path that cannot be listed", "models", b"x".to_vec(), &["models: could not be listed, so its contents were not checked"]),
        ];
        for (name, file, bytes, want) in &rows {
            t.row(
                name,
                verdict(check(tree(&[(file, bytes)]).path())),
                Ok(want),
            );
        }
        let dir = tree(&[]);
        std::fs::create_dir_all(dir.path().join("models")).unwrap();
        for (target, name) in [("gone", "m.gguf"), ("/dev/null", "n.gguf")] {
            std::os::unix::fs::symlink(target, dir.path().join("models").join(name)).unwrap();
        }
        std::fs::remove_file(dir.path().join(DPO_FILE)).unwrap();
        std::fs::remove_file(dir.path().join(SFT_FILE)).unwrap();
        t.row(
            "no datasets, a dangling weight link and one to a device",
            verdict(check(dir.path())),
            Ok(&[
                "SFT training dataset file is missing",
                "DPO training dataset file is missing",
                "m.gguf: failed to read metadata",
                "n.gguf: weight name on something that is not a file",
            ]),
        );
        let mut gone = Vec::new();
        list_dir(&dir.path().join("gone"), &mut gone);
        t.row("a directory gone since it was found", Ok(gone), Ok(&[]));
        t.row(
            "no root",
            verdict(check(&dir.path().join("gone"))),
            Err("is not a directory"),
        );

        let shipped = check(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.."));
        let summary = shipped.summary.clone();
        t.row("this repository", verdict(shipped), Ok(&[]));
        t.row("its summary", Ok(vec![summary]), Ok(&["all AI artifacts conform to schema, safe deserialization, and OCI descriptor closure"]));
        t.finish();
    }

    fn sha256_hex(bytes: &[u8]) -> String {
        use sha2::Digest;
        sha2::Sha256::digest(bytes)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }

    /// Writes `bytes` as a blob and returns its descriptor JSON.
    fn put_blob(blobs: &Path, media: &str, bytes: &[u8]) -> String {
        let hash = sha256_hex(bytes);
        std::fs::write(blobs.join(&hash), bytes).unwrap();
        format!(
            r#"{{"mediaType":"{media}","digest":"sha256:{hash}","size":{}}}"#,
            bytes.len()
        )
    }

    const IMAGE: &str = "application/vnd.oci.image.manifest.v1+json";
    const TAR: &str = "application/vnd.oci.image.layer.v1.tar";

    /// A layout whose image manifest (config + one layer) index.json reaches
    /// through `nest` nested indexes. Returns the tree, the layout directory
    /// and the layer's blob path.
    fn layout(nest: usize, media: &str, layer: &[u8]) -> (tempfile::TempDir, PathBuf, PathBuf) {
        let dir = tree(&[(
            "artifacts/modelkit/oci-layout",
            br#"{"imageLayoutVersion": "1.0.0"}"#,
        )]);
        let oci = dir.path().join("artifacts/modelkit");
        let blobs = oci.join("blobs/sha256");
        std::fs::create_dir_all(&blobs).unwrap();
        let layer_desc = put_blob(&blobs, media, layer);
        let config = put_blob(&blobs, "application/vnd.oci.image.config.v1+json", b"{}");
        let manifest =
            format!(r#"{{"schemaVersion":2,"config":{config},"layers":[{layer_desc}]}}"#);
        let mut desc = put_blob(&blobs, IMAGE, manifest.as_bytes());
        for _ in 0..nest {
            let index = format!(r#"{{"schemaVersion":2,"manifests":[{desc}]}}"#);
            desc = put_blob(
                &blobs,
                "application/vnd.oci.image.index.v1+json",
                index.as_bytes(),
            );
        }
        point_index(&oci, &desc);
        let blob = blobs.join(sha256_hex(layer));
        (dir, oci, blob)
    }

    fn point_index(oci: &Path, desc: &str) {
        let index = format!(r#"{{"schemaVersion":2,"manifests":[{desc}]}}"#);
        std::fs::write(oci.join("index.json"), index).unwrap();
    }

    /// A tar holding `files` as (path, bytes).
    fn tar_of(files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut b = tar::Builder::new(Vec::new());
        for (path, bytes) in files {
            let mut h = tar::Header::new_gnu();
            h.set_size(bytes.len() as u64);
            h.set_mode(0o644);
            h.set_cksum();
            b.append_data(&mut h, path, *bytes).unwrap();
        }
        b.into_inner().unwrap()
    }

    fn gzip(bytes: &[u8]) -> Vec<u8> {
        use std::io::Write;
        let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        e.write_all(bytes).unwrap();
        e.finish().unwrap()
    }

    #[test]
    fn oci_layouts_and_layers() {
        let mut t = Table::default();
        let readme = tar_of(&[("docs/README", b"dummy layer")]);
        let gguf: &[u8] = b"GGUF\x03\x00\x00\x00";
        let weights = safetensors(
            br#"{"w":{"dtype":"F32","shape":[2],"data_offsets":[0,8]}}"#,
            8,
        );
        let safe = tar_of(&[("models/m.safetensors", &weights), ("models/m.gguf", gguf)]);
        let pickle = tar_of(&[("models/model.pkl", b"\x80\x04pickle")]);
        let gzipped = gzip(&pickle);
        let mut contiguous = tar_of(&[("models/model.pkl", b"x")]);
        contiguous[156] = b'7'; // a contiguous file, read like a regular one
        let sum: u32 = contiguous[..148]
            .iter()
            .chain(&contiguous[156..512])
            .map(|b| u32::from(*b))
            .sum::<u32>()
            + 8 * 32;
        contiguous[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
        let bad_gguf = ruzstd::encoding::compress_to_vec(
            &tar_of(&[("models/m.gguf", b"NOPE\x03\x00\x00\x00")])[..],
            ruzstd::encoding::CompressionLevel::Fastest,
        );
        type Row<'a> = (&'a str, usize, &'a str, &'a [u8], &'a [&'a str]);
        let rows: Vec<Row> = vec![
            ("one manifest", 0, TAR, &readme, &[]),
            ("a manifest below two nested indexes", 2, TAR, &readme, &[]),
            ("indexes nested past the limit", 9, TAR, &readme, &["descriptor nesting deeper than 8 levels"]),
            ("a layer of safe weights", 0, TAR, &safe, &[]),
            ("a pickle in a gzip layer", 0, "application/vnd.oci.image.layer.v1.tar+gzip", &gzipped, &["layer[0] models/model.pkl: unsafe weights"]),
            ("a pickle as a contiguous entry", 0, TAR, &contiguous, &["layer[0] models/model.pkl: unsafe weights"]),
            ("a bad GGUF in a zstd layer", 0, "application/vnd.kitops.modelkit.model.v1.tar+zstd", &bad_gguf, &["layer[0] models/m.gguf: invalid GGUF magic"]),
            ("a compression nothing here reads", 0, "application/vnd.oci.image.layer.v1.tar+lz4", &safe, &["layer[0]: layer media type \"application/vnd.oci.image.layer.v1.tar+lz4\" uses an unsupported compression"]),
            ("a gzip layer that is not gzip", 0, "application/vnd.oci.image.layer.v1.tar+gzip", b"not gzip at all", &["layer[0]: layer tar is truncated or corrupt"]),
            ("a zstd layer that is not zstd", 0, "application/vnd.oci.image.layer.v1.tar+zstd", b"not zstd at all", &["layer[0]: layer is not valid zstd"]),
        ];
        for (name, nest, media, layer, want) in rows {
            let (dir, _, _) = layout(nest, media, layer);
            t.row(name, verdict(check(dir.path())), Ok(want));
        }

        // broken closures: `break_it` gets the layout directory and the layer's blob
        let blob = format!("layer[0]: blob sha256:{}", sha256_hex(&readme));
        let (tampered, dangling) = (
            format!("{blob} digest mismatch: content hashes to sha256:"),
            format!("{blob} not found"),
        );
        let (tampered, dangling) = ([tampered.as_str()], [dangling.as_str()]);
        type Break = fn(&Path, &Path);
        let rows: [(&str, usize, Break, &[&str]); 9] = [
            ("a manifest blob that is absent", 0, |oci, _| point_index(oci, &format!(r#"{{"mediaType":"{IMAGE}","digest":"sha256:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad","size":123}}"#)), &["index.json: manifests[0]: blob sha256:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad not found"]),
            ("a layer changed at the same size", 0, |_, layer| {
                let mut bytes = std::fs::read(layer).unwrap();
                let at = bytes.windows(5).position(|w| w == b"dummy").unwrap();
                bytes[at] = b'D';
                std::fs::write(layer, bytes).unwrap();
            }, &tampered),
            ("a layer of another size", 0, |_, layer| std::fs::write(layer, b"x").unwrap(), &["found 1 bytes"]),
            ("a layer gone two nested indexes down", 2, |_, layer| std::fs::remove_file(layer).unwrap(), &dangling),
            ("a digest that climbs out of blobs", 0, |oci, _| {
                std::fs::write(oci.join("../outside"), b"xx").unwrap();
                point_index(oci, &format!(r#"{{"mediaType":"{IMAGE}","digest":"sha256:../../../outside","size":2}}"#));
            }, &["manifests[0]: invalid digest format \"sha256:../../../outside\""]),
            ("a manifest that lists nothing", 0, |oci, _| {
                let empty = put_blob(&oci.join("blobs/sha256"), IMAGE, b"{}");
                point_index(oci, &empty);
            }, &["lists no 'layers' and no 'manifests', so nothing below it was checked"]),
            ("a layer without a media type", 0, |oci, layer| {
                let bytes = std::fs::read(layer).unwrap();
                let blobs = oci.join("blobs/sha256");
                let desc = put_blob(&blobs, "", &bytes).replace(r#""mediaType":"","#, "");
                let manifest = put_blob(&blobs, IMAGE, format!(r#"{{"layers":[{desc}]}}"#).as_bytes());
                point_index(oci, &manifest);
            }, &["layer[0]: missing string 'mediaType', so its contents were not scanned"]),
            ("an empty index", 0, |oci, _| point_index(oci, ""), &["'manifests' array is empty in index.json"]),
            ("no index", 0, |oci, _| std::fs::remove_file(oci.join("index.json")).unwrap(), &["modelkit: missing index.json in OCI layout"]),
        ];
        for (name, nest, break_it, want) in rows {
            let (dir, oci, layer) = layout(nest, TAR, &readme);
            break_it(&oci, &layer);
            let got = verdict(check(dir.path()));
            t.row(name, got, Ok(want));
        }
        t.finish();
    }
}

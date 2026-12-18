// AI-hint: Native Masker ported from automation/lib/masking.sh (add_mask, register_common_masks, mask_filter); the single audited redaction implementation.
// AI-related: automation/lib/masking.sh, automation/lib/test_masking.sh
pub const MASK: &str = "[MASKED]";

/// Environment variables whose values are always registered as secrets.
pub const COMMON_MASK_VARS: &[&str] = &[
    "GHCR_TOKEN",
    "GH_TOKEN",
    "GITHUB_TOKEN",
    "MIOS_PASSWORD",
    "MIOS_PASSWORD_HASH",
    "SIGNING_SECRET",
    "COSIGN_PASSWORD",
];

#[derive(Debug, Default, Clone)]
pub struct Masker {
    list: Vec<Vec<u8>>,
}

impl Masker {
    pub fn new() -> Self { Self::default() }

    /// Ignores empty and literal "null" secrets and duplicates (add_mask).
    pub fn add(&mut self, secret: &str) {
        if secret.is_empty() || secret == "null" { return; }
        let s = secret.as_bytes();
        if self.list.iter().any(|m| m == s) { return; }
        self.list.push(s.to_vec());
    }

    /// register_common_masks, with the environment lookup injected.
    pub fn register_common(&mut self, get: impl Fn(&str) -> Option<String>) {
        for v in COMMON_MASK_VARS {
            if let Some(val) = get(v) { self.add(&val); }
        }
    }

    pub fn len(&self) -> usize { self.list.len() }
    pub fn is_empty(&self) -> bool { self.list.is_empty() }

    /// mask_filter: literal (never regex) replacement, in registration order.
    /// With nothing registered the input passes through byte-identical.
    pub fn filter(&self, input: &[u8]) -> Vec<u8> {
        let mut out = input.to_vec();
        for secret in &self.list { out = replace_all(&out, secret, MASK.as_bytes()); }
        out
    }
}

fn replace_all(hay: &[u8], needle: &[u8], with: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(hay.len());
    let mut i = 0;
    while i < hay.len() {
        if hay[i..].starts_with(needle) {
            out.extend_from_slice(with);
            i += needle.len();
        } else {
            out.push(hay[i]);
            i += 1;
        }
    }
    out
}

/// Host an `Authorization` token may be sent to (scurl's GitHub-only rule).
pub fn is_github_host(url: &str) -> bool {
    let rest = match url.strip_prefix("https://").or_else(|| url.strip_prefix("http://")) {
        Some(r) => r,
        None => return false,
    };
    let auth = rest.split('/').next().unwrap_or("");
    if auth.contains('@') { return false; }
    let host = auth.split(':').next().unwrap_or("");
    ["github.com", "ghcr.io"].iter().any(|h| host == *h || host.ends_with(&format!(".{h}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    // test_binary_stream
    #[test]
    fn binary_stream_is_byte_identical() {
        let mut data = Vec::new();
        let mut x: u32 = 0x1234_5678;
        for _ in 0..1_048_576 { x = x.wrapping_mul(1664525).wrapping_add(1013904223); data.push((x >> 24) as u8); }
        let mut m = Masker::new();
        assert_eq!(m.filter(&data), data);
        m.add("super-secret-token-12345");
        assert_eq!(m.filter(&data).len() >= data.len() - 64, true);
    }

    // test_secret_masking
    #[test]
    fn secret_is_masked() {
        let mut m = Masker::new();
        m.add("super-secret-token-12345");
        let out = m.filter(b"Log output with super-secret-token-12345 included\n");
        assert_eq!(out, b"Log output with [MASKED] included\n");
    }

    #[test]
    fn empty_null_and_duplicates_ignored() {
        let mut m = Masker::new();
        m.add(""); m.add("null"); m.add("a.b"); m.add("a.b");
        assert_eq!(m.len(), 1);
        // regex metacharacters are literal
        assert_eq!(m.filter(b"a.b axb"), b"[MASKED] axb");
    }

    #[test]
    fn common_vars_registered_from_environment() {
        let mut m = Masker::new();
        m.register_common(|k| match k { "GH_TOKEN" => Some("tok1".into()), "COSIGN_PASSWORD" => Some(String::new()), _ => None });
        assert_eq!(m.len(), 1);
        assert_eq!(m.filter(b"x tok1 y"), b"x [MASKED] y");
    }

    // test_scurl_github_token host scoping
    #[test]
    fn github_host_scoping() {
        assert!(is_github_host("https://api.github.com/repos/o/r"));
        assert!(is_github_host("https://github.com/o/r/releases/download/v1/a"));
        assert!(is_github_host("https://ghcr.io:443/v2/"));
        assert!(!is_github_host("https://evil.example/?u=https://github.com/x"));
        assert!(!is_github_host("https://github.com.evil.example/x"));
        assert!(!is_github_host("https://github.com@evil.example/x"));
        assert!(!is_github_host("ftp://github.com/x"));
    }
}

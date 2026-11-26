// AI-hint: Resolve a stable per-host edge identity from SSOT or an explicit CLI value.
// AI-related: src/mios-rs/mios-node/src/main.rs, usr/share/mios/mios.toml [node]
use anyhow::{bail, Result};
use sha2::{Digest, Sha256};

pub fn resolve(explicit: Option<u32>, configured: &str, machine_id: &str) -> Result<u32> {
    let id = if let Some(id) = explicit {
        id
    } else if configured == "machine" {
        let machine = machine_id.trim();
        if machine.len() != 32
            || !machine.bytes().all(|c| c.is_ascii_hexdigit())
            || machine.bytes().all(|c| c == b'0')
        {
            bail!("node.id=machine requires a provisioned /etc/machine-id");
        }
        let digest = Sha256::digest(machine.to_ascii_lowercase().as_bytes());
        u32::from_be_bytes(digest[..4].try_into().expect("four-byte digest prefix")).max(1)
    } else {
        configured.parse::<u32>()?
    };
    if id == 0 {
        bail!("node identity zero is reserved");
    }
    Ok(id)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn host_ids_are_stable_and_distinct() {
        let a = resolve(None, "machine", "0102030405060708090a0b0c0d0e0f10").unwrap();
        assert_eq!(
            a,
            resolve(None, "machine", "0102030405060708090A0B0C0D0E0F10\n").unwrap()
        );
        assert_ne!(
            a,
            resolve(None, "machine", "1102030405060708090a0b0c0d0e0f10").unwrap()
        );
    }
    #[test]
    fn explicit_identity_wins_and_invalid_identity_fails() {
        assert_eq!(resolve(Some(47), "machine", "").unwrap(), 47);
        assert_eq!(resolve(None, "53", "").unwrap(), 53);
        for text in [
            "",
            "uninitialized",
            "00000000000000000000000000000000",
            "../machine-id",
        ] {
            assert!(resolve(None, "machine", text).is_err());
        }
        assert!(resolve(None, "0", "").is_err());
        assert!(resolve(Some(0), "machine", "").is_err());
        assert!(resolve(None, "4294967296", "").is_err());
    }
}

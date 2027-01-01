// AI-hint: Typed validation of [security.egress].allow for `mios-gen egress-firewall`: each entry parses as an IP address with an optional prefix, or is rejected with a miette diagnostic before any rule is built.
// AI-related: src/main.rs (run_egress_firewall), usr/share/mios/mios.toml [security.egress], automation/98-drift-checks.sh (check_egress_firewall)
//! Egress allow-list entries as real types.
//!
//! The allow syntax is `addr` or `addr/prefix` (IPv4 prefix <= 32, IPv6 prefix <= 128).
//! Ports are not part of the syntax: the ruleset matches destination networks only, so an
//! entry such as `10.0.0.0/8:443` is rejected rather than interpolated into an nft rule.

use miette::{Diagnostic, GraphicalReportHandler, GraphicalTheme};
use std::net::{Ipv4Addr, Ipv6Addr};
use thiserror::Error;

/// One validated allow entry. `text` is the trimmed SSOT spelling, kept so output stays byte-stable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AllowNet {
    V4 {
        addr: Ipv4Addr,
        prefix: Option<u8>,
        text: String,
    },
    V6 {
        addr: Ipv6Addr,
        prefix: Option<u8>,
        text: String,
    },
}

impl AllowNet {
    pub fn text(&self) -> &str {
        match self {
            AllowNet::V4 { text, .. } | AllowNet::V6 { text, .. } => text,
        }
    }
}

#[derive(Debug, Error, Diagnostic)]
#[error("invalid [security.egress].allow entry {value:?}: {reason}")]
#[diagnostic(
    code(mios::egress::invalid_allow),
    help("use an IPv4/IPv6 address with an optional /prefix (v4 <= 32, v6 <= 128), e.g. 10.0.0.0/8 or fd00::/8")
)]
pub struct InvalidAllow {
    pub value: String,
    pub reason: String,
}

pub fn parse_allow(raw: &str) -> Result<AllowNet, InvalidAllow> {
    let text = raw.trim();
    let bad = |reason: &str| InvalidAllow {
        value: text.to_string(),
        reason: reason.to_string(),
    };
    let (addr_s, prefix_s) = match text.split_once('/') {
        Some((a, p)) => (a, Some(p)),
        None => (text, None),
    };
    let prefix = |max: u8| -> Result<Option<u8>, InvalidAllow> {
        match prefix_s {
            None => Ok(None),
            Some(p) if !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()) => {
                match p.parse::<u8>() {
                    Ok(n) if n <= max => Ok(Some(n)),
                    _ => Err(bad(&format!("prefix length must be 0..={max}"))),
                }
            }
            Some(_) => Err(bad("prefix length must be a decimal number")),
        }
    };
    if addr_s.contains(':') {
        let addr = addr_s
            .parse::<Ipv6Addr>()
            .map_err(|_| bad("not a valid IPv6 address (ports are not allowed)"))?;
        Ok(AllowNet::V6 {
            addr,
            prefix: prefix(128)?,
            text: text.to_string(),
        })
    } else {
        let addr = addr_s
            .parse::<Ipv4Addr>()
            .map_err(|_| bad("not a valid IPv4 address"))?;
        Ok(AllowNet::V4 {
            addr,
            prefix: prefix(32)?,
            text: text.to_string(),
        })
    }
}

/// Parse every entry; on failure return one rendered miette report covering all bad entries.
pub fn parse_all(allow: &[String]) -> Result<Vec<AllowNet>, String> {
    let mut ok = Vec::new();
    let mut report = String::new();
    let handler = GraphicalReportHandler::new_themed(GraphicalTheme::none());
    for raw in allow {
        match parse_allow(raw) {
            Ok(n) => ok.push(n),
            Err(e) => {
                let _ = handler.render_report(&mut report, &e);
            }
        }
    }
    if report.is_empty() {
        Ok(ok)
    } else {
        Err(report)
    }
}

/// Sorted v4 and v6 spellings, as the ruleset interpolates them.
pub fn split_sorted(nets: &[AllowNet]) -> (Vec<&str>, Vec<&str>) {
    let mut v4: Vec<&str> = nets
        .iter()
        .filter(|n| matches!(n, AllowNet::V4 { .. }))
        .map(|n| n.text())
        .collect();
    let mut v6: Vec<&str> = nets
        .iter()
        .filter(|n| matches!(n, AllowNet::V6 { .. }))
        .map(|n| n.text())
        .collect();
    v4.sort_unstable();
    v6.sort_unstable();
    (v4, v6)
}

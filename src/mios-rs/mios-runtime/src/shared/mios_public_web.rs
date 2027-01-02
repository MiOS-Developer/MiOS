// AI-hint: Keeps the web readers (web_extract, crawl, web_scrape) on the public web: a page, a search result or a prompt can name an address inside this machine or its networks, and it is refused, also when a public name or a redirect leads there. [security].web_fetch_private_hosts names the exceptions.
// AI-related: src/mios-rs/mios-runtime/src/port/mios_web_extract.rs, src/mios-rs/mios-runtime/src/port/mios_cdp_fetch.rs, src/mios-rs/mios-runtime/src/port/mios_crash_parse.rs, src/mios-rs/mios-runtime/src/port/mios_firecrawl.rs, usr/share/mios/mios.toml
use crate::support::{self, repr, Outcome};
use std::{
    collections::BTreeSet,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, ToSocketAddrs},
    process::Command,
};
use url::{Host, Url};

/// The networks that Python's `ipaddress` calls not global, and multicast.
const INSIDE_V4: &[(Ipv4Addr, u32)] = &[
    (Ipv4Addr::new(0, 0, 0, 0), 8),
    (Ipv4Addr::new(10, 0, 0, 0), 8),
    (Ipv4Addr::new(100, 64, 0, 0), 10),
    (Ipv4Addr::new(127, 0, 0, 0), 8),
    (Ipv4Addr::new(169, 254, 0, 0), 16),
    (Ipv4Addr::new(172, 16, 0, 0), 12),
    (Ipv4Addr::new(192, 0, 0, 0), 24),
    (Ipv4Addr::new(192, 0, 2, 0), 24),
    (Ipv4Addr::new(192, 168, 0, 0), 16),
    (Ipv4Addr::new(198, 18, 0, 0), 15),
    (Ipv4Addr::new(198, 51, 100, 0), 24),
    (Ipv4Addr::new(203, 0, 113, 0), 24),
    (Ipv4Addr::new(224, 0, 0, 0), 4),
    (Ipv4Addr::new(240, 0, 0, 0), 4),
];
const GLOBAL_V4: &[(Ipv4Addr, u32)] = &[
    (Ipv4Addr::new(192, 0, 0, 9), 32),
    (Ipv4Addr::new(192, 0, 0, 10), 32),
];
const INSIDE_V6: &[(Ipv6Addr, u32)] = &[
    (Ipv6Addr::UNSPECIFIED, 127), // with ::1
    (Ipv6Addr::new(0x64, 0xff9b, 1, 0, 0, 0, 0, 0), 48),
    (Ipv6Addr::new(0x100, 0, 0, 0, 0, 0, 0, 0), 64),
    (Ipv6Addr::new(0x2001, 0, 0, 0, 0, 0, 0, 0), 23),
    (Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 0), 32),
    (Ipv6Addr::new(0x3fff, 0, 0, 0, 0, 0, 0, 0), 20),
    (Ipv6Addr::new(0xfc00, 0, 0, 0, 0, 0, 0, 0), 7),
    (Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, 0), 10),
    (Ipv6Addr::new(0xff00, 0, 0, 0, 0, 0, 0, 0), 8),
];
const GLOBAL_V6: &[(Ipv6Addr, u32)] = &[
    (Ipv6Addr::new(0x2001, 1, 0, 0, 0, 0, 0, 1), 128),
    (Ipv6Addr::new(0x2001, 1, 0, 0, 0, 0, 0, 2), 128),
    (Ipv6Addr::new(0x2001, 3, 0, 0, 0, 0, 0, 0), 32),
    (Ipv6Addr::new(0x2001, 4, 0x112, 0, 0, 0, 0, 0), 48),
    (Ipv6Addr::new(0x2001, 0x20, 0, 0, 0, 0, 0, 0), 28),
    (Ipv6Addr::new(0x2001, 0x30, 0, 0, 0, 0, 0, 0), 28),
];

/// `is_global and not is_multicast`; an IPv4 address inside an IPv6 one (mapped, NAT64, 6to4) is judged itself.
fn public(address: IpAddr) -> bool {
    let v4 = |ip: Ipv4Addr| {
        let within =
            |net: &(Ipv4Addr, u32)| (ip.to_bits() ^ net.0.to_bits()).leading_zeros() >= net.1;
        !INSIDE_V4.iter().any(within) || GLOBAL_V4.iter().any(within)
    };
    let ip = match address {
        IpAddr::V4(ip) => return v4(ip),
        IpAddr::V6(ip) => ip,
    };
    if let [0, 0, 0, 0, 0, 0xffff, high, low]
    | [0x64, 0xff9b, 0, 0, 0, 0, high, low]
    | [0x2002, high, low, ..] = ip.segments()
    {
        return v4(Ipv4Addr::from_bits(u32::from(high) << 16 | u32::from(low)));
    }
    let within = |net: &(Ipv6Addr, u32)| (ip.to_bits() ^ net.0.to_bits()).leading_zeros() >= net.1;
    !INSIDE_V6.iter().any(within) || GLOBAL_V6.iter().any(within)
}

/// What decides how a page is reached.
pub struct Web<'a> {
    /// The hosts that may be opened although they are inside, in lower case and without a dot at the end.
    pub exceptions: &'a dyn Fn() -> Vec<String>,
    /// The proxy for a URL.
    pub proxy: &'a dyn Fn(&str) -> Option<String>,
}

/// As the settings and the environment say; without readable settings there is no exception.
pub const WEB: Web = Web {
    exceptions: &|| support::config().map_or(Vec::new(), |settings| listed(&settings)),
    proxy: &support::proxy,
};

/// A host as `Web::exceptions` names it.
pub fn plain(host: &str) -> String {
    host.to_lowercase().trim_end_matches('.').to_owned()
}

fn listed(settings: &toml::Value) -> Vec<String> {
    let hosts = support::at(settings, "security.web_fetch_private_hosts");
    let hosts = hosts.and_then(toml::Value::as_array).into_iter().flatten();
    let hosts: BTreeSet<_> = hosts
        .filter_map(|host| Some(plain(host.as_str()?)))
        .collect();
    hosts.into_iter().collect()
}

/// The host and port of an http(s) URL, read as a browser reads it: `127.1` and `%3127.0.0.1` are 127.0.0.1.
fn target(url: &str) -> Outcome<(String, u16)> {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    let named = rest.trim_start_matches('/').split(['/', '?', '#']).next();
    if named.is_some_and(|named| named.contains('\\')) {
        // A browser ends the host there; other programs read on and find another host.
        return Err("a backslash in the host is not supported".into());
    }
    let parsed = Url::parse(url)?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(format!("unknown url type: {}", parsed.scheme()).into());
    }
    let host = match parsed.host().ok_or("no host given")? {
        Host::Domain(name) => name.to_owned(),
        Host::Ipv4(ip) => ip.to_string(),
        Host::Ipv6(ip) => ip.to_string(),
    };
    Ok((host, parsed.port_or_known_default().unwrap_or(443)))
}

/// `found`, what `host` resolves to, unless any of it is not public.
fn admitted(web: &Web, host: &str, found: Vec<SocketAddr>) -> Outcome<Vec<SocketAddr>> {
    if !found.iter().all(|at| public(at.ip())) && !(web.exceptions)().contains(&plain(host)) {
        return Err(format!(
            "{host} is an address inside this machine or its networks; the web reader opens only public pages \
             ([security].web_fetch_private_hosts names exceptions)"
        )
        .into());
    }
    Ok(found)
}

/// What `host` resolves to; a name is the same with and without the dot at its end. `localhost` and every name
/// below it are this machine: browsers open them there without asking the resolver, which may not know them.
fn lookup(host: &str, port: u16) -> std::io::Result<Vec<SocketAddr>> {
    let host = host.trim_end_matches('.');
    if host == "localhost" || host.ends_with(".localhost") {
        let own: [IpAddr; 2] = [Ipv4Addr::LOCALHOST.into(), Ipv6Addr::LOCALHOST.into()];
        return Ok(own.map(|ip| (ip, port).into()).into());
    }
    Ok((host, port).to_socket_addrs()?.collect())
}

/// For a page that another program opens. A name only that program can resolve is left to it. An address in which
/// programs can read different hosts is refused.
pub fn check(web: &Web, url: &str) -> Outcome<()> {
    let is_scheme = |start: &str| start.strip_suffix(':').is_some_and(|s| !s.contains(':'));
    let (_, rest) = url
        .split_once("//")
        .filter(|(start, _)| is_scheme(start))
        .unwrap_or_default();
    let named = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let host = named.rsplit('@').next().unwrap_or_default();
    let odd = |c: char| matches!(c, '\\' | '%' | '\0'..='\x1f') || c.is_whitespace();
    let web_scheme = url.trim_start().split_once(':').is_some_and(|(s, _)| {
        ["http", "https"]
            .iter()
            .any(|web| s.eq_ignore_ascii_case(web))
    });
    // A browser drops these characters wherever they stand.
    let broken = url.trim().contains(['\t', '\r', '\n']);
    if !web_scheme || broken || host.is_empty() || host.starts_with(':') || named.contains(odd) {
        let shown = repr(&url.chars().take(200).collect::<String>())?;
        return Err(format!("{shown} is no plain web address").into());
    }
    let (host, port) = target(url)?;
    match lookup(&host, port) {
        Ok(found) => admitted(web, &host, found).map(drop),
        Err(_) => Ok(()),
    }
}

/// Whether the address leads to this machine's own loopback or link, whose services ask nobody to sign in.
pub fn on_this_machine(web: &Web, url: &str) -> Outcome<bool> {
    let (host, port) = target(url)?;
    if (web.exceptions)().contains(&plain(&host)) {
        return Ok(false);
    }
    let found = lookup(&host, port).map_err(|error| format!("{host}: {error}"))?;
    Ok(found.iter().any(|at| match at.ip().to_canonical() {
        IpAddr::V4(ip) => ip.is_loopback() || ip.is_link_local() || ip.is_unspecified(),
        IpAddr::V6(ip) => ip.is_loopback() || ip.is_unicast_link_local() || ip.is_unspecified(),
    }))
}

/// curl's name for the checked addresses. Nobody can register it, so curl alone finds nothing under it.
const CHECKED: &str = "checked.invalid";

/// A curl that opens `url` only at the addresses checked here, whatever host it reads in the URL, or through the
/// configured proxy, which may be local while the page behind it may not. Not for a curl that follows redirects.
pub fn curl(web: &Web, url: &str) -> Outcome<Command> {
    let (host, port) = target(url)?;
    let mut curl = Command::new("curl");
    // Only as the first argument does it keep a .curlrc, which could follow redirects, unread.
    curl.arg("-q");
    if let Some(proxy) = (web.proxy)(url) {
        check(web, url)?;
        // In the environment, because a proxy's password must not show in the process list.
        let scheme = url.split(':').next().unwrap_or_default();
        curl.env(format!("{}_proxy", scheme.to_ascii_lowercase()), proxy);
        curl.args(["--noproxy", ""]);
        return Ok(curl);
    }
    let found = lookup(&host, port).map_err(|error| format!("{host}: {error}"))?;
    let found = admitted(web, &host, found)?;
    let found: Vec<_> = found
        .iter()
        .map(|at| match at.ip() {
            IpAddr::V4(ip) => ip.to_string(),
            IpAddr::V6(ip) => format!("[{ip}]"),
        })
        .collect();
    curl.args(["--noproxy", "*", "--connect-to"])
        .arg(format!("::{CHECKED}:{port}"))
        .arg("--resolve")
        .arg(format!("{CHECKED}:{port}:{}", found.join(",")));
    Ok(curl)
}

/// curl's error text with the host it was asked for.
pub fn error_text(url: &str, stderr: &[u8]) -> String {
    let host = target(url).map_or(String::new(), |(host, _)| host);
    String::from_utf8_lossy(stderr)
        .trim()
        .replace(CHECKED, &host)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_public_addresses_and_listed_hosts_are_open() {
        // What Python's ipaddress says of the first and last address of each of its networks and of their neighbours.
        let open = "1.0.0.0 9.255.255.255 11.0.0.0 100.63.255.255 100.128.0.0 126.255.255.255 128.0.0.0 \
             169.253.255.255 169.255.0.0 172.15.255.255 172.32.0.0 191.255.255.255 192.0.0.9 192.0.0.10 \
             192.0.1.0 192.0.1.255 192.0.3.0 192.167.255.255 192.169.0.0 198.17.255.255 198.20.0.0 \
             198.51.99.255 198.51.101.0 203.0.112.255 203.0.114.0 223.255.255.255 ::2 ::fffe:ffff:ffff \
             ::1:0:0:0 64:ff9a:ffff:ffff:ffff:ffff:ffff:ffff 64:ff9b::1:0:0 \
             64:ff9b:0:ffff:ffff:ffff:ffff:ffff 64:ff9b:2:: ff:ffff:ffff:ffff:ffff:ffff:ffff:ffff \
             100:0:0:1:: 2000:ffff:ffff:ffff:ffff:ffff:ffff:ffff 2001:1::1 2001:1::2 2001:3:: \
             2001:3:ffff:ffff:ffff:ffff:ffff:ffff 2001:4:112:: 2001:4:112:ffff:ffff:ffff:ffff:ffff 2001:20:: \
             2001:2f:ffff:ffff:ffff:ffff:ffff:ffff 2001:30:: 2001:3f:ffff:ffff:ffff:ffff:ffff:ffff \
             2001:200:: 2001:db7:ffff:ffff:ffff:ffff:ffff:ffff 2001:db9:: \
             2001:ffff:ffff:ffff:ffff:ffff:ffff:ffff 2003:: 3ffe:ffff:ffff:ffff:ffff:ffff:ffff:ffff \
             3fff:1000:: fbff:ffff:ffff:ffff:ffff:ffff:ffff:ffff fe00:: \
             fe7f:ffff:ffff:ffff:ffff:ffff:ffff:ffff fec0:: feff:ffff:ffff:ffff:ffff:ffff:ffff:ffff 1.1.1.1 \
             2606:4700:4700::1111 ::ffff:1.1.1.1 64:ff9b::101:101 2002:101:101::";
        let shut = "0.0.0.0 0.255.255.255 10.0.0.0 10.255.255.255 100.64.0.0 100.127.255.255 127.0.0.0 \
             127.255.255.255 169.254.0.0 169.254.255.255 172.16.0.0 172.31.255.255 192.0.0.0 192.0.0.8 \
             192.0.0.11 192.0.0.169 192.0.0.170 192.0.0.171 192.0.0.172 192.0.0.255 192.0.2.0 192.0.2.255 \
             192.168.0.0 192.168.255.255 198.18.0.0 198.19.255.255 198.51.100.0 198.51.100.255 203.0.113.0 \
             203.0.113.255 224.0.0.0 239.255.255.255 240.0.0.0 255.255.255.254 255.255.255.255 :: ::1 \
             ::ffff:0.0.0.0 ::ffff:255.255.255.255 64:ff9b:: 64:ff9b::ffff:ffff 64:ff9b:1:: \
             64:ff9b:1:ffff:ffff:ffff:ffff:ffff 100:: 100::ffff:ffff:ffff:ffff 2001:: 2001:1:: 2001:1::3 \
             2001:2:ffff:ffff:ffff:ffff:ffff:ffff 2001:4:: 2001:4:111:ffff:ffff:ffff:ffff:ffff 2001:4:113:: \
             2001:1f:ffff:ffff:ffff:ffff:ffff:ffff 2001:40:: 2001:1ff:ffff:ffff:ffff:ffff:ffff:ffff \
             2001:db8:: 2001:db8:ffff:ffff:ffff:ffff:ffff:ffff 2002:: \
             2002:ffff:ffff:ffff:ffff:ffff:ffff:ffff 3fff:: 3fff:fff:ffff:ffff:ffff:ffff:ffff:ffff fc00:: \
             fdff:ffff:ffff:ffff:ffff:ffff:ffff:ffff fe80:: febf:ffff:ffff:ffff:ffff:ffff:ffff:ffff ff00:: \
             ffff:ffff:ffff:ffff:ffff:ffff:ffff:ffff 192.168.1.1 169.254.169.254 ::ffff:10.0.0.1 \
             ::ffff:224.0.0.1 64:ff9b::a00:1 2002:a00:1:: 2002:7f00:1::1";
        for (list, expected) in [(open, true), (shut, false)] {
            for address in list.split(' ') {
                assert_eq!(public(address.parse().unwrap()), expected, "{address}");
            }
        }

        let refusal = "is an address inside this machine or its networks";
        let odd = "is no plain web address";
        for (url, expected) in [
            ("http://1.1.1.1/", ""),
            ("https://[2606:4700:4700::1111]:8443/", ""),
            // Left to the program that opens the page.
            ("http://nowhere.invalid/", ""),
            ("http://named.example@localhost/", ""),
            ("http://10.0.0.1:1/", refusal),
            ("http://[::1]/", refusal),
            ("http://[::ffff:169.254.169.254]/", refusal),
            // Spellings that a browser reads as 127.0.0.1.
            ("http://127.1/", refusal),
            ("http://2130706433/", refusal),
            ("http://0x7f.1/", refusal),
            ("http://127.0.0.1./", refusal),
            ("http://127.0.0.1../", refusal),
            ("http://localhost./", ""),
            ("http://foo.localhost:8700/", refusal),
            ("http://a.b.LOCALHOST./", refusal),
            ("http://foolocalhost.invalid/", ""),
            ("http://\u{ff11}27\u{3002}0.0.1/", refusal),
            // A browser and other programs read different hosts.
            (
                "http://127.0.0.1\\@1.1.1.1/",
                r"'http://127.0.0.1\\@1.1.1.1/' is no plain web address",
            ),
            ("http://1.1.1.1\\@127.0.0.1/", odd),
            ("http:///1.1.1.1\\@127.0.0.1/", odd),
            ("http:/\t/127.0.0.1\\@1.1.1.1/", odd),
            ("http://%3127.0.0.1/", odd),
            ("http://1.1.1.1%2f@2.2.2.2/", odd),
            ("http://1.1.1.1 /", odd),
            ("http://1.1.1.1\u{a0}/", odd),
            (
                "http://1.1.\t1.1/",
                r"'http://1.1.\t1.1/' is no plain web address",
            ),
            ("http://1.1.1.1\x1f/", odd),
            ("http:///127.0.0.1/", odd),
            ("http:/a//1.1.1.1/", odd),
            ("http:x://1.1.1.1/", odd),
            ("http:1.1.1.1", odd),
            ("http://u@:80/", odd),
            ("http://?//1.1.1.1/", odd),
            ("about:blank", "'about:blank' is no plain web address"),
            ("", "'' is no plain web address"),
            (
                &format!("http:///{}", "é".repeat(200)),
                &format!("'http:///{}' is no plain", "é".repeat(192)),
            ),
            ("http://1.1.1.1/a\\b%20c d?c\\d", ""),
            ("http://1.1.1.1/a\tb", odd),
            ("http://1.1.1.1/?a\nb", odd),
            ("http://1.1.1.1/#a\rb", odd),
            ("http://1.1.1.1/a \r\n", ""),
            ("https://1.1.1.1/a%20b?c=\\d", ""),
            ("http://1.1.1.1?a%20\\", ""),
            ("http://1.1.1.1#a%20\\", ""),
            ("http://1.1.1.1./", ""),
            ("http://h:99999/", "invalid port number"),
            ("ftp://1.1.1.1/", odd),
            ("HTTP://1.1.1.1/", ""),
        ] {
            let web = Web {
                exceptions: &|| vec!["localhost".into()],
                ..WEB
            };
            let error = check(&web, url).map_or_else(|error| error.to_string(), |()| String::new());
            assert!(
                error.contains(expected) && error.is_empty() == expected.is_empty(),
                "{url}: {error}"
            );
        }

        for (url, expected) in [
            ("http://127.0.0.1:8700/v1", Some(true)),
            ("http://localhost./", Some(true)),
            ("http://x.localhost/", Some(true)),
            ("http://2130706433/", Some(true)),
            ("http://169.254.169.254/", Some(true)),
            ("http://0.0.0.0/", Some(true)),
            ("http://[::1]/", Some(true)),
            ("http://[::]/", Some(true)),
            ("http://[fe80::1]/", Some(true)),
            ("http://[::ffff:127.0.0.1]/", Some(true)),
            ("http://127.0.0.9/", Some(false)), // excepted
            ("http://100.64.0.9/", Some(false)),
            ("http://192.168.1.5:8123/", Some(false)),
            ("http://[fd7a:115c:a1e0::1]/", Some(false)),
            ("https://1.1.1.1/", Some(false)),
            ("http://nowhere.invalid/", None),
            ("http://1.1.1.1\\@127.0.0.1/", None),
            ("http://", None),
        ] {
            let web = Web {
                exceptions: &|| vec!["127.0.0.9".into()],
                ..WEB
            };
            assert_eq!(on_this_machine(&web, url).ok(), expected, "{url}");
        }

        for proxy in [None, Some("http://127.0.0.1:1")] {
            let web = Web {
                proxy: &|_| proxy.map(str::to_owned),
                ..WEB
            };
            let curl = curl(&web, "http://1.1.1.1/").unwrap();
            assert_eq!(curl.get_args().next().unwrap(), "-q", "{proxy:?}");
        }

        for (settings, expected) in [
            (
                "security.web_fetch_private_hosts = ['nas.lan', 'a', 'NAS.lan.', 5]",
                &["a", "nas.lan"][..],
            ),
            ("security.web_fetch_private_hosts = []", &[]),
            ("security.web_fetch_private_hosts = 'a'", &[]),
            ("", &[]),
        ] {
            let table = toml::from_str(settings).unwrap();
            assert_eq!(listed(&table), expected, "{settings}");
        }
        for (host, open) in [
            ("nas.LAN", true),
            ("NAS.lan.", true),
            ("x.nas.lan", false),
            ("lan", false),
        ] {
            let web = Web {
                exceptions: &|| vec!["nas.lan".into()],
                ..WEB
            };
            let found = vec![SocketAddr::from(([10, 0, 0, 1], 80))];
            assert_eq!(admitted(&web, host, found).is_ok(), open, "{host}");
        }
    }
}

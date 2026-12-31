// AI-hint: Keeps the web readers (web_extract, crawl, web_scrape) on the public web: a page, a search result or a prompt can name an address inside this machine or its networks, and it is refused, also when a public name or a redirect leads there. [security].web_fetch_private_hosts names the exceptions.
// AI-related: src/mios-rs/mios-runtime/src/port/mios_web_extract.rs, src/mios-rs/mios-runtime/src/port/mios_crash_parse.rs, src/mios-rs/mios-runtime/src/port/mios_firecrawl.rs, src/mios-rs/mios-runtime/src/port/mios_cdp_fetch.rs, usr/share/mios/mios.toml
use crate::support::{self, Outcome};
use std::{
    collections::BTreeSet,
    future::Future,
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
    /// Whether a host may be opened although it is inside.
    pub excepted: &'a dyn Fn(&str) -> bool,
    /// The proxy for a URL.
    pub proxy: &'a dyn Fn(&str) -> Option<String>,
}

/// As the settings and the environment say; without readable settings there is no exception.
pub const WEB: Web = Web {
    excepted: &|host| exceptions().contains(&plain(host)),
    proxy: &support::proxy,
};

fn plain(host: &str) -> String {
    host.to_lowercase().trim_end_matches('.').to_owned()
}

/// The hosts that may be opened although they are inside.
pub fn exceptions() -> Vec<String> {
    support::config().map_or(Vec::new(), |settings| listed(&settings))
}

fn listed(settings: &toml::Value) -> Vec<String> {
    let hosts = support::at(settings, "security.web_fetch_private_hosts");
    let hosts = hosts.and_then(toml::Value::as_array).into_iter().flatten();
    let hosts: BTreeSet<_> = hosts.filter_map(toml::Value::as_str).map(plain).collect();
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

/// What a host resolves to. A dot at its end changes nothing for a browser, but can hide a name from the lookup.
fn addresses(host: &str, port: u16) -> std::io::Result<Vec<SocketAddr>> {
    let host = host.trim_end_matches('.');
    Ok((host, port).to_socket_addrs()?.collect())
}

/// Why `host` may not be opened at the addresses `found`.
fn refusal(web: &Web, host: &str, found: &[SocketAddr]) -> Option<String> {
    let closed = !found.iter().all(|at| public(at.ip())) && !(web.excepted)(host);
    closed.then(|| {
        format!(
            "{host} is an address inside this machine or its networks; the web reader opens only public pages \
             ([security].web_fetch_private_hosts names exceptions)"
        )
    })
}

/// Whether the URL names its host in letters that every program reads alike.
fn names_plain_host(url: &str) -> bool {
    let rest = url.split_once(':').map_or("", |(_, rest)| rest);
    let named = rest.strip_prefix("//").unwrap_or_default();
    let named = named.split(['/', '?', '#']).next().unwrap_or_default();
    let odd = |c: char| matches!(c, '\\' | '%' | '\0'..='\x1f') || c.is_whitespace();
    !named.is_empty() && !named.contains(odd)
}

/// Why a readable URL may not be opened.
fn refused(web: &Web, url: &str) -> Outcome<Option<String>> {
    if !names_plain_host(url) {
        let shown: String = url.chars().take(200).collect();
        return Ok(Some(format!(
            "'{}' names no plain host",
            shown.escape_debug()
        )));
    }
    let (host, port) = target(url)?;
    let found = addresses(&host, port);
    Ok(found.map_or(None, |found| refusal(web, &host, &found)))
}

/// For a page that another program opens. A name only that program can resolve is left to it. An address that a
/// browser reads in another way than other programs is refused.
pub fn check(web: &Web, url: &str) -> Outcome<()> {
    refused(web, url)?.map_or(Ok(()), |why| Err(why.into()))
}

/// Whether the address leads to this machine's own loopback or link, whose services ask nobody to sign in.
pub fn on_this_machine(web: &Web, url: &str) -> Outcome<bool> {
    let (host, port) = target(url)?;
    if (web.excepted)(&host) {
        return Ok(false);
    }
    let found = addresses(&host, port).map_err(|error| format!("{host}: {error}"))?;
    Ok(found.iter().any(|at| match at.ip().to_canonical() {
        IpAddr::V4(ip) => ip.is_loopback() || ip.is_link_local() || ip.is_unspecified(),
        IpAddr::V6(ip) => ip.is_loopback() || ip.is_unicast_link_local() || ip.is_unspecified(),
    }))
}

/// Follows redirects: `get` opens one address and gives its answer and where that redirects to, if it does. Only an
/// address inside this machine or its networks may lead to another one there: a public page may not. Gives the last
/// answer and whether it came from inside.
pub async fn get_following<A, F>(url: &str, mut get: impl FnMut(String) -> F) -> Outcome<(A, bool)>
where
    F: Future<Output = Outcome<(A, Option<String>)>>,
{
    let (mut url, mut inside) = (url.to_owned(), false);
    for hop in 0..10 {
        let asked = url.clone();
        let why = tokio::task::spawn_blocking(move || refused(&WEB, &asked)).await??;
        match why {
            Some(why) if hop > 0 && !inside => return Err(why.into()),
            why => inside = why.is_some(),
        }
        let next = match get(url.clone()).await? {
            (answer, None) => return Ok((answer, inside)),
            (_, Some(next)) => next,
        };
        url = Url::parse(&url)?.join(&next)?.into();
    }
    Err("too many redirects".into())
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
    let found = addresses(&host, port).map_err(|error| format!("{host}: {error}"))?;
    if let Some(why) = refusal(web, &host, &found) {
        return Err(why.into());
    }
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
        let odd = " names no plain host";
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
            ("http://\u{ff11}27\u{3002}0.0.1/", refusal),
            // A browser drops a dot at the end.
            ("http://127.0.0.1./", refusal),
            ("http://127.0.0.1../", refusal),
            ("http://localhost.:1/", refusal),
            ("http://1.1.1.1./", ""),
            // A browser and other programs read different hosts.
            ("http://%3127.0.0.1/", odd),
            ("http://127.0.0.1\\@1.1.1.1/", odd),
            ("http://1.1.1.1\\@127.0.0.1/", odd),
            ("http:///127.0.0.1/", odd),
            ("http:/127.0.0.1/", odd),
            ("http:127.0.0.1//1.1.1.1/", odd),
            (
                "http://127.0.\n0.1/",
                "'http://127.0.\\n0.1/' names no plain host",
            ),
            ("http://1.1.1.1 /", odd),
            ("about:blank", odd),
            ("", odd),
            ("https://1.1.1.1/a%20b?c=\\d", ""),
            ("http://h:99999/", "invalid port number"),
            ("ftp://1.1.1.1/", "unknown url type: ftp"),
        ] {
            let web = Web {
                excepted: &|host| host == "localhost",
                ..WEB
            };
            let error = check(&web, url).map_or_else(|error| error.to_string(), |()| String::new());
            assert!(
                error.contains(expected) && error.is_empty() == expected.is_empty(),
                "{url}: {error}"
            );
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
                "security.web_fetch_private_hosts = ['b', 'NAS.lan.', 'nas.LAN', 1]",
                &["b", "nas.lan"][..],
            ),
            ("security.web_fetch_private_hosts = []", &[]),
            ("security.web_fetch_private_hosts = 'a'", &[]),
            ("", &[]),
        ] {
            assert_eq!(
                listed(&toml::from_str(settings).unwrap()),
                expected,
                "{settings}"
            );
        }

        for (url, expected) in [
            ("http://127.0.0.1:8700/v1", Some(true)),
            ("http://named.example@127.1/", Some(true)),
            ("http://localhost./", Some(true)),
            ("http://169.254.169.254/", Some(true)),
            ("http://0.0.0.0/", Some(true)),
            ("http://[::ffff:127.0.0.1]/", Some(true)),
            ("http://[fe80::1]/", Some(true)),
            // The hosts of the mesh and the home network may be told.
            ("http://100.64.0.9/", Some(false)),
            ("http://10.0.0.1/", Some(false)),
            ("https://1.1.1.1/", Some(false)),
            ("http://excepted.invalid/", Some(false)),
            ("http://nowhere.invalid/", None),
            ("http://127.0.0.1\\@1.1.1.1/", None),
        ] {
            let web = Web {
                excepted: &|host| host == "excepted.invalid",
                ..WEB
            };
            assert_eq!(on_this_machine(&web, url).ok(), expected, "{url}");
        }
    }

    #[tokio::test]
    async fn only_an_inside_address_leads_inside() {
        let refusal = "is an address inside this machine or its networks";
        for (url, expected, asked) in [
            ("https://1.1.1.1/in", Err(refusal), 1),
            ("https://1.1.1.1/odd", Err(refusal), 1),
            (
                "https://1.1.1.1/dir/moved",
                Ok(("https://1.1.1.1/end", false)),
                2,
            ),
            // The person's own picture server.
            ("http://10.0.0.5/a", Ok(("http://10.0.0.6/b", true)), 2),
            ("http://10.0.0.5/out", Ok(("https://1.1.1.1/end", false)), 2),
            ("http://10.0.0.5/out-and-in", Err(refusal), 2),
            ("https://1.1.1.1/loop", Err("too many redirects"), 10),
            ("ftp://1.1.1.1/", Err("unknown url type: ftp"), 0),
        ] {
            let mut seen = 0;
            let done = get_following(url, |url| {
                seen += 1;
                let next = match url.as_str() {
                    "https://1.1.1.1/in" => Some("http://127.0.0.1:8700/x"),
                    "https://1.1.1.1/odd" => Some("http://%3127.0.0.1\\@1.1.1.1/"),
                    "https://1.1.1.1/dir/moved" => Some("../end"),
                    "http://10.0.0.5/a" => Some("http://10.0.0.6/b"),
                    "http://10.0.0.5/out" => Some("https://1.1.1.1/end"),
                    "http://10.0.0.5/out-and-in" => Some("https://1.1.1.1/in"),
                    "https://1.1.1.1/loop" => Some("/loop"),
                    "https://1.1.1.1/end" | "http://10.0.0.6/b" => None,
                    other => panic!("{other}"),
                };
                async move { Ok((url, next.map(str::to_owned))) }
            });
            let done = done.await.map_err(|error| error.to_string());
            match (&done, expected) {
                (Ok((url, inside)), Ok(expected)) => assert_eq!((&**url, *inside), expected),
                (Err(error), Err(expected)) => assert!(error.contains(expected), "{url}: {error}"),
                _ => panic!("{url}: {done:?}"),
            }
            assert_eq!(seen, asked, "{url}");
        }
    }
}

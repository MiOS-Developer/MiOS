# AI-hint: Keeps the web readers (web_extract, crawl, web_scrape) on the public web: a page, a search result or a prompt can name an address inside this machine or its networks, and it is refused, also when a public name or a redirect leads there. [security].web_fetch_private_hosts names the exceptions.
# AI-related: usr/libexec/mios/mios-web-extract, usr/libexec/mios/mios-crawl, usr/libexec/mios/mios-firecrawl, usr/share/mios/mios.toml
# AI-functions: addresses, check, get_following, on_this_machine, open_public
"""Fetch from the public web only."""
import http.client
import ipaddress
import re
import socket
import urllib.parse
import urllib.request

_NAT64 = ipaddress.ip_network("64:ff9b::/96")


def _public(address: str) -> bool:
    ip = ipaddress.ip_address(address.split("%")[0])
    if ip.version == 6:
        inner = ip.ipv4_mapped or ip.sixtofour or (
            ipaddress.ip_address(int(ip) & 0xFFFFFFFF) if ip in _NAT64 else None)
        if inner is not None:
            ip = inner
    return ip.is_global and not ip.is_multicast


def exceptions() -> list:
    try:
        import mios_toml
        hosts = mios_toml.section(mios_toml.load_merged(), "security").get("web_fetch_private_hosts") or []
        return sorted({str(h).lower().rstrip(".") for h in hosts})
    except Exception:  # noqa: BLE001 -- without readable settings there is no exception
        return []


def _excepted(host: str) -> bool:
    return host.lower().rstrip(".") in exceptions()


def addresses(host: str, port: int) -> list:
    """What `host` resolves to, for connecting to exactly that. PermissionError when any of it is not public."""
    own = _excepted(host)
    # a browser opens any *.localhost on this machine without asking for the name
    found = [] if host.lower().rstrip(".").endswith(".localhost") and not own else socket.getaddrinfo(
        host.rstrip("."), port, type=socket.SOCK_STREAM)
    if not own and not (found and all(_public(row[4][0]) for row in found)):
        raise PermissionError(f"{host} is an address inside this machine or its networks; the web reader opens only "
                              "public pages ([security].web_fetch_private_hosts names exceptions)")
    return found


class Malformed(PermissionError):
    """An address that a browser may read in another way than Python."""


def check(url: str) -> None:
    """For a page that another program opens. A name only that program can resolve is left to it. An address that a browser
    reads in another way than Python is refused."""
    parts = urllib.parse.urlsplit(url)
    if parts.scheme not in ("http", "https") or not parts.hostname or re.search(r"[\t\r\n]", url.strip()) \
            or re.search(r"[\\%\s\x00-\x1f]", re.split(r"[/?#]", url.partition("//")[2])[0]):
        raise Malformed(f"{url[:200]!r} is no plain web address")
    try:
        addresses(parts.hostname or "", parts.port or 443)
    except socket.gaierror:
        pass


def on_this_machine(url: str) -> bool:
    """Whether the address leads to this machine's own loopback or link, whose services ask nobody to sign in."""
    parts = urllib.parse.urlsplit(url)
    if not parts.hostname or _excepted(parts.hostname):
        return not parts.hostname
    for row in socket.getaddrinfo(parts.hostname.rstrip("."), parts.port or 443, type=socket.SOCK_STREAM):
        ip = ipaddress.ip_address(row[4][0].split("%")[0])
        ip = getattr(ip, "ipv4_mapped", None) or ip
        if ip.is_loopback or ip.is_link_local or ip.is_unspecified:
            return True
    return False


async def get_following(client, url: str, hops: int = 10, **options):
    """GET with an httpx client, following redirects. Only an address inside this machine or its networks may lead to
    another one there: a public page may not."""
    import asyncio
    inside = False
    for hop in range(hops):
        try:
            await asyncio.to_thread(check, url)
            inside = False
        except Malformed:
            raise
        except PermissionError:
            if hop and not inside:
                raise
            inside = True
        answer = await client.get(url, follow_redirects=False, **options)
        if not answer.is_redirect:
            return answer, inside
        url = str(answer.url.join(answer.headers["location"]))
    raise PermissionError("too many redirects")


def _connect(address, timeout=None, source_address=None):
    error = None
    for family, kind, proto, _name, target in addresses(*address):
        sock = socket.socket(family, kind, proto)
        try:
            if isinstance(timeout, (int, float)):
                sock.settimeout(timeout)
            sock.connect(target)
            return sock
        except OSError as exc:
            sock.close()
            error = exc
    raise error or OSError("no address")


def _connection(kind, request):
    def make(host, **options):
        connection = kind(host, **options)
        if request.has_proxy() or request._tunnel_host:      # the configured proxy may be local; the page behind it may not
            check(request.full_url)
        else:
            connection._create_connection = _connect
        return connection
    return make


class _Http(urllib.request.HTTPHandler):
    def http_open(self, req):
        return self.do_open(_connection(http.client.HTTPConnection, req), req)


class _Https(urllib.request.HTTPSHandler):
    def https_open(self, req):
        return self.do_open(_connection(http.client.HTTPSConnection, req), req, context=self._context)


def open_public(request, timeout: float):
    """urlopen for public pages. A redirect is checked like the first address, and only http(s) is followed."""
    opener = urllib.request.OpenerDirector()
    for handler in (urllib.request.ProxyHandler, _Http, _Https, urllib.request.HTTPRedirectHandler,
                    urllib.request.HTTPDefaultErrorHandler, urllib.request.HTTPErrorProcessor,
                    urllib.request.UnknownHandler):
        opener.add_handler(handler())
    return opener.open(request, timeout=timeout)

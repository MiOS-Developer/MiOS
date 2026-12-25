# AI-hint: Configures Tailscale's `serve` functionality on Windows to expose internal WSL2 MiOS services via tailnet-only HTTPS/TCP URLs by mapping local ...
# AI-doc: usr/share/doc/mios/manual/windows.md
<#
  mios-tailscale-serve.ps1  --  stand up tailnet-only pretty-HTTPS URLs for the
  LIVE user-facing MiOS services, idempotently.

  WHY THIS LIVES ON WINDOWS
  -------------------------
  Tailscale runs on the Windows HOST (there is no tailscaled in the WSL2 VM).
  The MiOS services run IN the VM but are reachable here at 127.0.0.1:<port> via
  WSL2 localhost-forwarding. So `tailscale serve` on the host can proxy them onto
  the tailnet. The script serves ONLY ports that are actually LISTENING, so a
  service that isn't running is skipped (no dead mappings).

  METHOD (-Method)
  ----------------
    tcp   (default) -- `--tls-terminated-tcp=<port> tcp://127.0.0.1:<port>`.
                       TLS terminates at Tailscale; raw TCP forwards to the local
                       service. Works on ANY port (the operator's prior, verified
                       approach -- `--https` arbitrary-port support has been flaky
                       across versions).
    https           -- `--https=<port> http://127.0.0.1:<port>`. HTTP-aware proxy.
                       Use if you prefer it / if your version allows any HTTPS port.

  PREREQS (operator does these; this script does NOT bring Tailscale up)
  ---------------------------------------------------------------------
    1. Tailscale UP with the SAFE flags (these prevent the host-wide DNS freeze):
         tailscale up --accept-dns=false --accept-routes=false
    2. In the admin console enable HTTPS certificates + MagicDNS:
         https://login.tailscale.com/admin/dns
    3. Clients reaching the URLs need MagicDNS on (same tailnet).

  SSOT ROUTES ([tailscale.serve.routes.*])
  ----------------------------------------
    Every enabled route of mios.toml is applied as a PROXY to [network].loopback:<[ports].upstream>,
    the same plan mios-tailscale-sync renders on Linux nodes: an https route listens at its
    upstream's port (or, with front_door = true, at [ports].tailnet_https) under its path; a tcp
    route forwards the port raw. This script OWNS only what it added: each route it sets is
    recorded in a ledger (-StateFile, default %ProgramData%\MiOS\tailscale-serve-owned.json), a
    route held by something else is a conflict and left alone, and -Off removes only the ledger's
    routes. It never runs `tailscale serve reset`: hand-made routes and the Tailscale Services
    (svc:<name>, advertised by mios-tailscale-sync) are never touched.

  USAGE
    pwsh -File mios-tailscale-serve.ps1               # (re)serve the SSOT routes + all live services
    pwsh -File mios-tailscale-serve.ps1 -DryRun       # show what it WOULD do, change nothing
    pwsh -File mios-tailscale-serve.ps1 -Method https # use --https instead of --tls-terminated-tcp
    pwsh -File mios-tailscale-serve.ps1 -Off          # remove only the routes this script added
#>
[CmdletBinding()]
param(
    [ValidateSet('tcp','https')] [string] $Method = 'tcp',
    [switch] $DryRun,
    [switch] $Off,
    [string] $SsotToml = '',
    [string] $StateFile = ''
)

$ts = "C:\Program Files\Tailscale\tailscale.exe"
if (-not (Test-Path $ts)) { $ts = (Get-Command tailscale.exe -ErrorAction SilentlyContinue).Source }
if (-not $ts) { throw "tailscale.exe not found (install Tailscale for Windows)" }

# Dot-source mios-common.ps1 if Get-MiosSsotValue isn't available yet
if (-not (Get-Command Get-MiosSsotValue -ErrorAction SilentlyContinue)) {
    $commonScript = Join-Path $PSScriptRoot '..\..\..\installation\mios-common.ps1'
    if (Test-Path $commonScript) { . $commonScript }
}

function Get-PortFromSsot([string]$envVar, [string]$key, [int]$default) {
    $envVal = [System.Environment]::GetEnvironmentVariable($envVar)
    if ($envVal -and $envVal -match '^\d+$') { return [int]$envVal }
    if (Get-Command Get-MiosSsotValue -ErrorAction SilentlyContinue) {
        $ssotVal = Get-MiosSsotValue -Section 'ports' -Key $key -Default $default
        if ($ssotVal -and $ssotVal -match '^\d+$') { return [int]$ssotVal }
    }
    return $default
}

# Last-resort defaults MUST equal mios.toml [ports]; check_ps_port_fallback_ssot
# in 98-drift-checks.sh fails the gate if any literal here drifts from the SSOT.
$openWebuiPort = Get-PortFromSsot 'MIOS_PORTS_OPEN_WEBUI' 'open_webui' 8200
# Where agent-pipe asks for the Portal login. Its own port asks this machine's programs for none: never served.
$portalPort    = Get-PortFromSsot 'MIOS_PORTS_PORTAL_TAILNET' 'portal_tailnet' 8730
$hermesDashPort= Get-PortFromSsot 'MIOS_PORTS_HERMES_DASHBOARD' 'hermes_dashboard' 8210
$forgePort     = Get-PortFromSsot 'MIOS_PORTS_FORGE_HTTP' 'forge_http' 8400
$cockpitPort   = Get-PortFromSsot 'MIOS_PORTS_COCKPIT' 'cockpit' 8110
$adguardPort   = Get-PortFromSsot 'MIOS_PORTS_ADGUARD_UI' 'adguard_ui' 8050
$guacPort      = Get-PortFromSsot 'MIOS_PORTS_GUACAMOLE_WEB' 'guacamole_web' 8220
$codePort      = Get-PortFromSsot 'MIOS_PORTS_CODE_SERVER' 'code_server' 8900
$ttydBashPort  = Get-PortFromSsot 'MIOS_PORTS_TTYD_BASH' 'ttyd_bash' 8310
$ttydPwshPort  = Get-PortFromSsot 'MIOS_PORTS_TTYD_POWERSHELL' 'ttyd_powershell' 8320
$cephPort      = Get-PortFromSsot 'MIOS_PORTS_CEPH_DASHBOARD' 'ceph_dashboard' 8460

# SearXNG is named, never served: its one listener is loopback-only, and
# serving a loopback-only VM socket to the tailnet is unverified. Its port is
# the one [ports].searxng (MIOS_PORTS_SEARXNG, then the layered reader loaded
# from <root>\installation in a child scope); 0 means unresolved.
$searxngPort   = & {
    if (-not (Get-Command Get-MiosSsotValue -ErrorAction SilentlyContinue)) {
        $c = Join-Path $PSScriptRoot '..\..\..\..\installation\mios-common.ps1'
        if (Test-Path $c) { try { . $c } catch {} }
    }
    Get-PortFromSsot 'MIOS_PORTS_SEARXNG' 'searxng'
}
if ($searxngPort -lt 1 -or $searxngPort -gt 65535) {
    $searxngPort = $null
    Write-Warning 'mios.toml [ports].searxng does not resolve from any layer; SearXNG is not served'
}

$SERVICES = @(
    @{ port=$openWebuiPort;  name='open-webui';  label='Open WebUI' }
    @{ port=$hermesDashPort; name='hermes-dash'; label='Hermes Dashboard' }
    @{ port=$forgePort;      name='forgejo';     label='Forgejo (git web)' }
    @{ port=$cockpitPort;    name='cockpit';     label='Cockpit (host console)' }
    @{ port=$adguardPort;    name='adguard';     label='AdGuard Home UI' }
    @{ port=$guacPort;       name='guacamole';   label='Guacamole (browser desktop)' }
    @{ port=$codePort;       name='code-server'; label='code-server (VS Code)' }
    @{ port=$ttydBashPort;   name='ttyd-bash';   label='ttyd (bash)' }
    @{ port=$ttydPwshPort;   name='ttyd-pwsh';   label='ttyd (PowerShell)' }
    @{ port=$cephPort;       name='ceph';        label='Ceph dashboard' }
)

$DISTRO = if (Get-Command Resolve-MiosDistro -ErrorAction SilentlyContinue) { Resolve-MiosDistro } else { 'podman-MiOS-DEV' }

# Liveness is checked IN THE VM, not on Windows 127.0.0.1. The services run in the
# WSL2 VM; a Windows-side TCP probe false-positives when a Windows process shadows
# a port (e.g. http.sys holds :8443, so a Windows probe "sees" it but it forwards to
# nothing real). We count only ports the VM binds on 0.0.0.0 / * / [::] (loopback-
# only VM ports aren't WSL-forwarded to Windows, so Tailscale can't reach them).
function Get-VmServedPorts {
    try {
        # No awk (its $4 mangles through PS->wsl->bash quoting) -- parse in PowerShell.
        $raw = & wsl.exe -d $DISTRO -u root -- bash -lc 'ss -ltn' 2>$null
        $set = @{}
        foreach ($line in $raw) {
            # local address column comes first; match a non-loopback bind + its port.
            if ($line -match '(?:0\.0\.0\.0|\*|\[::\]):(\d+)\b') { $set[[int]$matches[1]] = $true }
        }
        if ($set.Count -gt 0) { return $set }
    } catch {}
    return $null
}
$VmPorts = Get-VmServedPorts
function Test-WinReachable([int]$p) {
    try {
        $c = [Net.Sockets.TcpClient]::new()
        $h = $c.BeginConnect('127.0.0.1', $p, $null, $null)
        $ok = $h.AsyncWaitHandle.WaitOne(800)
        if ($ok) { $c.EndConnect($h) }
        $c.Close(); return $ok
    } catch { return $false }
}
function Test-Port([int]$p) {
    # Serve only if BOTH: a real VM service (not a Windows shadow like http.sys:8443
    # or a stale :9119) AND reachable from Windows 127.0.0.1 (where tailscale serve
    # forwards; some VM ports like AdGuard :3053 aren't WSL-forwarded). Either alone
    # serves a dead mapping. If the VM probe is unavailable, fall back to Win-only.
    if ($null -ne $VmPorts -and -not $VmPorts.ContainsKey($p)) { return $false }
    return (Test-WinReachable $p)
}

# Serve needs Tailscale connected. We never bring it up ourselves.
$state = (& $ts status 2>&1) -join "`n"
if ($state -match 'Tailscale is stopped|NoState|Logged out') {
    Write-Host "Tailscale is not connected. First run (SAFE flags -- won't freeze the net):" -ForegroundColor Yellow
    Write-Host "  tailscale up --accept-dns=false --accept-routes=false"
    Write-Host "Then re-run this script." -ForegroundColor Yellow
    return
}

# ---- SSOT route plan + ownership ledger (mirrors mios-tailscale-sync render_routes / plan_serve) ----
# The ledger holds only routes THIS script added: key "<proto>:<port>:<path>" -> target. A route
# not in it is never removed or replaced; `tailscale serve reset` is never run.
if (-not $StateFile) {
    $pd = if ($env:ProgramData) { $env:ProgramData } else { [IO.Path]::GetTempPath() }
    $StateFile = Join-Path (Join-Path $pd 'MiOS') 'tailscale-serve-owned.json'
}
function Read-Owned {
    $o = @{}
    if (Test-Path -LiteralPath $StateFile) {
        try { $j = Get-Content -Raw -LiteralPath $StateFile | ConvertFrom-Json
              foreach ($p in $j.PSObject.Properties) { $o[$p.Name] = [string]$p.Value } } catch {}
    }
    return $o
}
function Write-Owned($o) {
    $dir = Split-Path -Parent $StateFile
    if ($dir -and -not (Test-Path -LiteralPath $dir)) { New-Item -ItemType Directory -Path $dir -Force | Out-Null }
    ($o | ConvertTo-Json) | Set-Content -LiteralPath $StateFile -Encoding ascii
}
if (-not (Get-Command Get-MiosSsotValue -ErrorAction SilentlyContinue)) {
    $c = Join-Path $PSScriptRoot '../../../../installation/mios-common.ps1'   # the repo / deployed root, either separator
    if (Test-Path $c) { try { . $c } catch {} }
}
function Get-SsotRoutePlan {
    # Desired routes: @{ name; proto; port; path; target } for every enabled [tailscale.serve.routes.<name>].
    if (-not (Get-Command Get-MiosSsotValue -ErrorAction SilentlyContinue)) {
        Write-Warning 'mios-common.ps1 did not load; no [tailscale.serve.routes.*] is read'; return @()
    }
    $v = { param($sec, $key, $def) if ($SsotToml) { Get-MiosSsotValue -Section $sec -Key $key -Default $def -TomlPath $SsotToml }
                                    else          { Get-MiosSsotValue -Section $sec -Key $key -Default $def } }
    if ((& $v 'tailscale.serve' 'enabled' 'false') -ne 'true') { return @() }
    # Every layer may name routes: a user layer without any must not hide the shipped ones.
    $candidates = if ($SsotToml) { @($SsotToml) } else { @((Join-Path $env:USERPROFILE '.config\mios\mios.toml'), 'C:\ProgramData\MiOS\mios.toml',
        'C:\MiOS\usr\share\mios\mios.toml', 'M:\etc\mios\mios.toml', 'M:\usr\share\mios\mios.toml',
        (Join-Path (Split-Path -Parent $PSScriptRoot) 'mios.toml'), '/usr/share/mios/mios.toml') }
    $names = @($candidates | Where-Object { $_ -and (Test-Path -LiteralPath $_) } | ForEach-Object {
        [regex]::Matches("$(Get-Content -Raw -LiteralPath $_)", '(?m)^\[tailscale\.serve\.routes\.([a-z0-9_]+)\]') |
            ForEach-Object { $_.Groups[1].Value } } | Select-Object -Unique)
    $loop  = & $v 'network' 'loopback' '127.0.0.1'
    $front = [int](& $v 'ports' 'tailnet_https' '0')
    $proto0 = & $v 'tailscale.serve.defaults' 'proto' ''
    $path0  = & $v 'tailscale.serve.defaults' 'path' '/'
    $plan = @()
    foreach ($n in $names) {
        $sec = "tailscale.serve.routes.$n"
        if ((& $v $sec 'enabled' 'false') -ne 'true') { continue }
        $proto = & $v $sec 'proto' $proto0
        $up = [int](& $v 'ports' (& $v $sec 'upstream' '') '0')
        if (@('https','tcp') -notcontains $proto -or $up -lt 1 -or $up -gt 65535) { Write-Warning "route ${n}: proto must be https|tcp and upstream a [ports] key"; continue }
        $path = if ($proto -eq 'tcp') { '' } else { & $v $sec 'path' $path0 }
        if ($proto -eq 'https' -and $path -notmatch '^/([A-Za-z0-9._~-]+/)*$') { Write-Warning "route ${n}: path must be / or /segment/"; continue }
        $port = $up
        if ((& $v $sec 'front_door' 'false') -eq 'true') {
            if ($proto -ne 'https' -or $front -lt 1) { Write-Warning "route ${n}: a front_door route is https on [ports].tailnet_https"; continue }
            $port = $front
        }
        $auth = if ($loop.Contains(':')) { "[$loop]:$up" } else { "${loop}:$up" }
        $target = if ($proto -eq 'tcp') { "tcp://$auth" }
                  else { $sch = if ((& $v $sec 'tls' 'false') -eq 'true') { 'https+insecure' } else { 'http' }
                         "${sch}://$auth" + (& $v $sec 'target_path' '') }
        $plan += @{ name = $n; proto = $proto; port = $port; path = $path; target = $target }
    }
    # One listener is one tcp route or https routes with distinct paths; a collision drops both.
    $bad = @{}
    foreach ($a in $plan) { foreach ($b in $plan) {
        if ($a.name -lt $b.name -and $a.port -eq $b.port -and ($a.proto -eq 'tcp' -or $b.proto -eq 'tcp' -or $a.path -eq $b.path)) {
            Write-Warning ("route {0}: listener {1}{2} collides with {3}" -f $a.name, $a.port, $a.path, $b.name); $bad[$a.name] = $true; $bad[$b.name] = $true } } }
    return @($plan | Where-Object { -not $bad.ContainsKey($_.name) })
}
function Get-RouteKey($r) { "{0}:{1}:{2}" -f $r.proto, $r.port, $r.path }
function Get-RouteArgs($proto, $port, $path) {
    if ($proto -eq 'tcp') { return @("--tcp=$port") }
    if ($proto -eq 'tls') { return @("--tls-terminated-tcp=$port") }
    return @("--https=$port", "--set-path=$path")
}
function Get-LiveRoutes {
    # key -> target of every route tailscaled serves now (best effort; empty when status is unreadable).
    # Property reads go through PSObject: mios-common.ps1 turns StrictMode on, so a missing member throws.
    $live = @{}
    $prop = { param($o, $n) if ($o -and $o.PSObject.Properties[$n]) { $o.PSObject.Properties[$n].Value } }
    try {
        $st  = & $ts serve status --json 2>$null | ConvertFrom-Json
        $tcp = & $prop $st 'TCP'; $web = & $prop $st 'Web'
        $webPorts = @{}
        if ($web) { foreach ($w in $web.PSObject.Properties) {
            $port = ($w.Name -split ':')[-1]; $webPorts[$port] = $true
            $hs = & $prop $w.Value 'Handlers'
            if ($hs) { foreach ($h in $hs.PSObject.Properties) {
                $px = & $prop $h.Value 'Proxy'
                if ($px) { $live["https:${port}:$($h.Name)"] = [string]$px } } } } }
        if ($tcp) { foreach ($p in $tcp.PSObject.Properties) {
            $fw = & $prop $p.Value 'TCPForward'
            if ($fw -and -not $webPorts.ContainsKey($p.Name)) { $live["tcp:$($p.Name):"] = "tcp://$fw" } } }
    } catch {}
    return $live
}
function Remove-Route($key) {
    $proto, $port, $path = $key -split ':', 3
    $a = @('serve') + (Get-RouteArgs $proto $port $path) + @('off')
    if ($DryRun) { Write-Host ("  WOULD  tailscale {0}" -f ($a -join ' ')) -ForegroundColor Yellow; return $true }
    $o = (& $ts @a 2>&1) -join ' '
    if ($LASTEXITCODE -ne 0) { Write-Host ("  FAIL   off {0} -> {1}" -f $key, $o) -ForegroundColor Red; return $false }
    return $true
}

if ($Off) {
    $owned = Read-Owned
    Write-Host ("Removing the {0} route(s) this script added (nothing else is touched).." -f $owned.Count)
    foreach ($k in @($owned.Keys)) {
        if (Remove-Route $k) { $owned.Remove($k) }
    }
    if (-not $DryRun) { Write-Owned $owned }
    return
}

$dns = ''
try { $dns = ((& $ts status --json 2>$null | ConvertFrom-Json).Self.DNSName).TrimEnd('.') } catch {}
if (-not $dns) { $dns = '<your-node>.<tailnet>.ts.net' }

Write-Host "Idempotent rebuild: applying the SSOT routes; only routes this script owns are replaced..." -ForegroundColor Cyan
$owned = Read-Owned
$routes = @(Get-SsotRoutePlan)
$live = Get-LiveRoutes
$routePorts = @{}
foreach ($r in $routes) { $routePorts[[int]$r.port] = $true }
# Legacy node-port entries this script added earlier are re-added below: drop them first.
foreach ($k in @($owned.Keys | Where-Object { $_ -like 'tls:*' })) {
    if ((Remove-Route $k) -and -not $DryRun) { $owned.Remove($k) }
}
$want = @{}
foreach ($r in $routes) { $want[(Get-RouteKey $r)] = $r }
# Without the reader the plan is unknown, not empty: keep every owned route.
$planned = [bool](Get-Command Get-MiosSsotValue -ErrorAction SilentlyContinue)
foreach ($k in @($owned.Keys | Where-Object { $planned -and -not $want.ContainsKey($_) -and $_ -notlike 'https:443:/' })) {
    # an owned route the SSOT no longer asks for (disabled or removed)
    if (Remove-Route $k) { if (-not $DryRun) { $owned.Remove($k) }; Write-Host ("  off    {0}" -f $k) -ForegroundColor DarkGray }
}
foreach ($r in $routes) {
    $k = Get-RouteKey $r
    if ($live.ContainsKey($k) -and -not $owned.ContainsKey($k) -and $live[$k] -ne $r.target) {
        Write-Host ("  skip   {0,-14} {1} (held by a route this script did not add)" -f $r.name, $k) -ForegroundColor DarkYellow; continue
    }
    if ($live.ContainsKey($k) -and $live[$k] -eq $r.target) {
        if (-not $owned.ContainsKey($k) -and -not $DryRun) { $owned[$k] = $r.target }
        Write-Host ("  keep   {0,-14} {1}" -f $r.name, $k) -ForegroundColor DarkGray; continue
    }
    $a = @('serve', '--bg') + (Get-RouteArgs $r.proto $r.port $r.path) + @($r.target)
    if ($DryRun) { Write-Host ("  WOULD  tailscale {0}" -f ($a -join ' ')) -ForegroundColor Yellow; continue }
    $o = (& $ts @a 2>&1) -join ' '
    if ($LASTEXITCODE -eq 0) {
        $owned[$k] = $r.target
        Write-Host ("  serve  {0,-14} {1} -> {2}" -f $r.name, $k, $r.target) -ForegroundColor Green
    } else { Write-Host ("  FAIL   {0,-14} {1} -> {2}" -f $r.name, $k, $o) -ForegroundColor Red }
}
# A port an SSOT route holds is not also served the legacy way.
$SERVICES = @($SERVICES | Where-Object { -not $routePorts.ContainsKey([int]$_.port) })

$served = @()
if ($null -ne $searxngPort) {
    Write-Host ("  skip   {0,-14} :{1,-5} (loopback-only listener, mios.toml [ports].searxng; tailnet serve unsupported)" -f 'searxng', $searxngPort) -ForegroundColor DarkGray
}
foreach ($s in $SERVICES) {
    if (-not (Test-Port $s.port)) {
        Write-Host ("  skip   {0,-14} :{1,-5} (not listening)" -f $s.name, $s.port) -ForegroundColor DarkGray
        continue
    }
    if ($Method -eq 'https') { $args = @('serve','--bg',"--https=$($s.port)","http://127.0.0.1:$($s.port)") }
    else                     { $args = @('serve','--bg',"--tls-terminated-tcp=$($s.port)","tcp://127.0.0.1:$($s.port)") }

    if ($DryRun) {
        Write-Host ("  WOULD  tailscale {0}" -f ($args -join ' ')) -ForegroundColor Yellow
        $served += $s; continue
    }
    $out = (& $ts @args 2>&1) -join ' '
    if ($LASTEXITCODE -eq 0) {
        Write-Host ("  serve  {0,-14} https://{1}:{2}" -f $s.name, $dns, $s.port) -ForegroundColor Green
        $served += $s
    } else {
        Write-Host ("  FAIL   {0,-14} :{1}  -> {2}" -f $s.name, $s.port, $out) -ForegroundColor Red
        Write-Host ("         (if it's a port-restriction error, re-run with -Method https, or vice-versa)") -ForegroundColor DarkYellow
    }
}

if (-not $DryRun) {
    foreach ($s in $served) { if ($s.port -ne 443) { $owned["tls:$($s.port):"] = "tcp://127.0.0.1:$($s.port)" } }
}

# Portal FRONT DOOR at the BARE address (https://<node>, no port) -> agent-pipe ($portalPort),
# which serves the MiOS Portal at GET / (password-gated -> /login). Uses --https (port
# 443 is allowed for --https; HTTP-aware so it forwards X-Forwarded-Proto and the
# portal's login cookie + 303->/login redirect work, unlike raw tls-terminated-tcp).
if ($routePorts.ContainsKey(443)) {
    Write-Host '  skip   portal         (the [tailscale.serve.routes] front door holds :443)' -ForegroundColor DarkGray
} elseif (Test-Port $portalPort) {
    if ($DryRun) {
        Write-Host ("  WOULD  tailscale serve --bg --https=443 http://127.0.0.1:{0}   (Portal root)" -f $portalPort) -ForegroundColor Yellow
    } else {
        $o = (& $ts serve --bg --https=443 ("http://127.0.0.1:{0}" -f $portalPort) 2>&1) -join ' '
        if ($LASTEXITCODE -eq 0) {
            Write-Host ("  serve  {0,-14} https://{1}   (Portal front door)" -f 'portal', $dns) -ForegroundColor Green
            $served = @(@{ label='MiOS Portal (root)'; port=443 }) + $served
            $owned['https:443:/'] = "http://127.0.0.1:$portalPort"
        } else {
            Write-Host ("  FAIL   portal :443 -> {0}" -f $o) -ForegroundColor Red
        }
    }
} else {
    Write-Host ("  skip   portal         (agent-pipe :{0} not reachable)" -f $portalPort) -ForegroundColor DarkGray
}

if (-not $DryRun) { Write-Owned $owned }

Write-Host "`n=== tailscale serve status ===" -ForegroundColor Cyan
& $ts serve status 2>&1

Write-Host "`n=== MiOS pretty URLs (tailnet-only; clients need MagicDNS on) ===" -ForegroundColor Cyan
foreach ($s in $served) {
    $u = if ($s.port -eq 443) { "https://$dns" } else { "https://${dns}:$($s.port)" }
    Write-Host ("  {0,-28} {1}" -f $s.label, $u)
}
if (-not $served) { Write-Host "  (none served)" -ForegroundColor DarkGray }

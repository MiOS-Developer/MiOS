# AI-hint: Drives mios-gpu-driver.ps1 through every outcome with the devices, the vendors' sites, signatures and installers replaced by stand-ins; only a loopback server is contacted. Fixture of the Rust row "the GPU driver step".
# AI-related: src/mios-rs/mios-tests/src/xbox.rs, usr/share/mios/windows/xbox/mios-gpu-driver.ps1
param([string]$Script, [string]$Spec, [string]$Root, [string]$Server)
$ErrorActionPreference = 'Stop'
$at = @{ Script = $Script; Spec = $Spec; Root = $Root; Server = $Server }   # the script's own parameters overwrite these
. $Script -LibraryOnly
$count = 0; $bad = 0
function Check([string]$Name, [bool]$Ok, $Seen = '') {
    $script:count++
    if (-not $Ok) { $script:bad++; "FAIL $Name  $Seen" }
}
function Get-Sha([string]$Kind, [byte[]]$Data) {
    [Convert]::ToHexString([Security.Cryptography.HashAlgorithm]::Create($Kind).ComputeHash($Data)).ToLowerInvariant()
}
$base = Get-Content -LiteralPath $at.Spec -Raw
$gpu = ($base | ConvertFrom-Json).windows.xbox.gpu
$nvidia, $amd = $gpu.vendors.nvidia, $gpu.vendors.amd

# ---- helpers ----
foreach ($row in @(
    @((ConvertTo-MiOSNvidiaVersion '32.0.16.1742'), '617.42'), @((ConvertTo-MiOSNvidiaVersion '32.0.15.6142'), '561.42'),
    @((ConvertTo-MiOSIntelVersion '32.0.101.9150'), '101.9150'),
    @((Test-MiOSAllowedUrl 'https://us.download.nvidia.com/a.exe' $nvidia.download_hosts), $true),
    @((Test-MiOSAllowedUrl 'https://us.download.nvidia.com.evil.example/a.exe' $nvidia.download_hosts), $false),
    @((Test-MiOSAllowedUrl 'http://us.download.nvidia.com/a.exe' $nvidia.download_hosts), $false)
)) { Check "helper gives $($row[1])" ($row[0] -ceq $row[1]) $row[0] }
foreach ($row in @(
    @($amd, 'CN="Advanced Micro Devices, Inc.", O="Advanced Micro Devices, Inc.", L=Santa Clara, C=US', $true),
    @($nvidia, 'CN=NVIDIA Corporation, O=Evil NVIDIA Corporation Ltd', $false), @($nvidia, 'CN=NVIDIA Corporation, O=Someone Else', $false),
    @($nvidia, 'CN=Nvidia Corporation, O=nvidia corporation', $false)
)) { Check "signer $($row[1])" ((Test-MiOSSigner ([pscustomobject]@{ Status = 'Valid'; Subject = $row[1] }) $row[0].signer_org_regex) -eq $row[2]) }

# A redirect is followed on the loopback server, where only 127.0.0.1 is an allowed host.
$allowed = ${function:Test-MiOSAllowedUrl}
function Test-MiOSAllowedUrl([string]$Url, $Hosts) { ([Uri]$Url).Host -in $Hosts }
foreach ($row in @(@('/file', '/file'), @('/moved', '/file'), @('/away', 'is not on an allowed host'))) {
    $got = try { Resolve-MiOSRedirectUrl "$($at.Server)$($row[0])" @('127.0.0.1') } catch { $_.Exception.Message }
    Check "redirect $($row[0])" $got.EndsWith($row[1]) $got
}
$got = try { Resolve-MiOSRedirectUrl 'https://evil.example/x.exe' @('127.0.0.1') } catch { $_.Exception.Message }
Check 'a first URL elsewhere is refused' $got.Contains('is not an allowed host') $got
${function:Test-MiOSAllowedUrl} = $allowed

# ---- the shapes of a spec ----
foreach ($shape in @{ spec = @{ gpu = $gpu; drivers = @{ gpu = 'detect' } } }, @{ gpu = $gpu; drivers = @{ gpu = 'detect' } }) {
    $shape | ConvertTo-Json -Depth 12 | Set-Content -LiteralPath "$Root/shape.json"
    $read = Read-MiOSGpuSpec "$Root/shape.json"
    Check 'a spec shape is read' ($read.Mode -eq 'detect' -and $read.Gpu.task_name -eq $gpu.task_name)
}
foreach ($text in '{"windows":{"xbox":{"drivers":{"gpu":"detect"}}}}', '{"spec":{"drivers":{"gpu":"detect"}}}') {
    Set-Content -LiteralPath "$Root/shape.json" $text
    $got = try { Invoke-MiOSGpuDriver "$Root/shape.json" } catch { $_.Exception.Message }
    Check 'a spec without the GPU table is refused' ("$got" -match 'windows.xbox.gpu missing') $got
}

# ---- stand-ins; the vendors' answers are trimmed from recorded lookups ----
$payload = [Text.Encoding]::ASCII.GetBytes('MZ fake vendor package for tests')
$package = 'Windows/617.42/617.42-desktop-win10-win11-64bit-international-dch-whql'
$nvJson = @"
{"criteria":{"overallState":"true","IsSupported":{"state":"true","DeviceID":"2684","Vendor":"10de"},"IsDispDriverNewer":{"state":"true","latestDispDriverVersion":"617.42"}},
 "DriverAttributes":{"ID":280103,"Name":"GeForce Game Ready Driver","Version":"617.42","IsWHQL":1,"IsBeta":0,"IsDC":1,
  "DownloadURL":"https://international-gfe.download.nvidia.com/$package-g.exe","DownloadURLAdmin":"https://us.download.nvidia.com/$package.exe"}}
"@
$amdHtml = @'
<div>AMD Software: Adrenalin Edition Revision Number <span>Adrenalin 26.8.1 (WHQL Recommended)</span> File Size 849 MB
<a href="https://drivers.amd.com/drivers/whql-amd-software-adrenalin-edition-26.8.1-win11-b.exe">Download</a></div>
<div>Revision Number Adrenalin 26.9.2 WHQL (Optional) <a href="https://drivers.amd.com/drivers/whql-amd-software-adrenalin-edition-26.9.2-win11-b.exe">Download</a>
<a href="https://drivers.amd.com/drivers/installer/26.10/whql/amd-software-adrenalin-edition-26.8.1-minimalsetup-260818_web.exe">auto-detect</a></div>
'@
$intelHtml = '<h1>Intel Arc Graphics - Windows</h1><a data-href="x">Download gfx_win_101.9150.exe</a> <a href="https://downloadmirror.intel.com/930514/readme.txt">readme</a> SHA512: '
function Get-MiOSPciDisplayDevices { $script:now.devices }
function Get-MiOSDeviceDriver([string]$InstanceId) { $script:now.bound }
function Get-MiOSOsBuild { '26100' }
function Resolve-MiOSRedirectUrl([string]$Url) { $Url }
function Invoke-MiOSHttpGet([string]$Uri) {
    $script:http += $Uri
    if ($Uri.StartsWith($nvidia.lookup_url)) { return $script:now.nvidia }
    if ($Uri -like 'https://www.amd.com/*') { return $amdHtml }
    if ($Uri -like 'https://www.intel.com/*') { return $intelHtml + $script:now.sha512 }
    throw "unexpected request: $Uri"
}
function Get-MiOSRemoteLength { $script:now.length }
function Save-MiOSDownload([string]$Uri, [string]$OutFile) { $script:downloads += $Uri; [IO.File]::WriteAllBytes($OutFile, $payload) }
function Get-MiOSSignature([string]$Path) {
    $script:signed += $Path
    [pscustomobject]@{ Status = $script:now.signature; Subject = "CN=x, O=$($script:now.signer), C=US"; Thumbprint = 'AA' }
}
function Expand-MiOSPackage([string]$Path, [string]$Destination) {
    New-Item -ItemType Directory -Force -Path $Destination | Out-Null
    [IO.File]::WriteAllBytes("$Destination/Setup.exe", $payload)
}
function Invoke-MiOSInstaller([string]$FilePath, [string[]]$Arguments) {
    $script:installs += "$FilePath $Arguments"
    if ($script:now.after) { $script:now.bound = $script:now.after }
    $script:now.exit
}
function New-Device([string]$Id, [string]$Name = 'Microsoft Basic Display Adapter') {
    [pscustomobject]@{ InstanceId = "PCI\VEN_$($Id.Replace(':', '&DEV_'))&SUBSYS_0&REV_00\4&1&0&$((++$script:slot))"; Name = $Name }
}
function New-Driver([string]$Version, [string]$Provider) { [pscustomobject]@{ DriverVersion = $Version; Provider = $Provider; InfName = 'oem7.inf' } }

# Runs the driver step over a new state changed by $Set, then compares what it did and recorded with $Want.
# An array counts or matches one by one, a scriptblock must be true. $record and $device are the record's.
function Case([string]$Name, [string[]]$Ids, [hashtable]$Set, [hashtable]$Want) {
    if (-not $Set.again) {
        $script:now = @{ nvidia = $nvJson; exit = 0; length = [long]$payload.Length; signature = 'Valid'; signer = 'NVIDIA Corporation'
            sha512 = (Get-Sha SHA512 $payload); bound = $null; after = $null; mode = 'detect'; channel = 'latest' }
        $now.devices = @($Ids | ForEach-Object { New-Device $_ })
        $script:folder = "$Root/case-$((++$script:slot))"
    }
    foreach ($key in $Set.Keys) { $now[$key] = $Set[$key] }
    $script:http = @(); $script:downloads = @(); $script:signed = @(); $script:installs = @()
    $script:MiOSGpuLog = New-Object System.Collections.Generic.List[string]
    $spec = $base | ConvertFrom-Json
    $spec.windows.xbox.drivers.gpu = $now.mode
    $spec.windows.xbox.gpu.vendors.amd.channel = $now.channel
    $spec.windows.xbox.gpu.record_path = "$folder/gpu-driver.json"; $spec.windows.xbox.gpu.work_dir = "$folder/work"
    $spec | ConvertTo-Json -Depth 12 | Set-Content -LiteralPath "$folder.json"
    $code = Invoke-MiOSGpuDriver "$folder.json" 6>$null
    $record = Get-Content -LiteralPath "$folder/gpu-driver.json" -Raw | ConvertFrom-Json
    $device = @($record.devices)[0]
    $seen = @{ code = $code; http = $http.Count; downloads = $downloads.Count; signed = $signed.Count; installs = $installs.Count
        status = $record.status; device = $device.status; version = $device.version; from = "$downloads"; ran = "$installs"; error = $device.error }
    foreach ($key in $Want.Keys) {
        $ok = if ($Want[$key] -is [scriptblock]) { & $Want[$key] } elseif ($key -in 'from', 'ran', 'error') { $seen[$key] -match $Want[$key] } else { "$($seen[$key])" -ceq "$($Want[$key])" }
        Check "${Name}: $key is $($Want[$key])" ([bool]$ok) $seen[$key]
    }
}
$new = New-Driver '32.0.16.1742' 'NVIDIA'
$radeon = @{ signer = 'Advanced Micro Devices INC.'; after = (New-Driver '32.0.22029.1019' 'Advanced Micro Devices, Inc.') }
$arc = @{ signer = 'Intel Corporation'; after = (New-Driver '32.0.101.9150' 'Intel Corporation') }
$none = @{ downloads = 0; installs = 0 }

# Two functions of one card beside two virtual displays.
Case 'NVIDIA' '1B36:0100', '1AF4:1050', '10DE:2684', '10DE:2684' @{ after = $new } @{
    code = 0; http = 1; downloads = 1; signed = 1; installs = 1; status = 'ok'; device = 'installed'; version = '617.42'
    from = "^https://us\.download\.nvidia\.com/$([regex]::Escape($package))\.exe$"
    ran = '617\.42-desktop.*-whql\.exe -s -n Display\.Driver -log:\S+ -loglevel:6$'
    lookup = { [Uri]::UnescapeDataString($http[0]) -match '"dIDa":\["2684_10de"\]' }
    package = { $signed[0] -like '*617.42-desktop-win10-win11-64bit-international-dch-whql.exe' }
    ids = { "$($device.vendor) $($device.vendor_id) $($device.device_id)" -ceq 'nvidia 10DE 2684' }
    origin = { $device.sha256 -eq (Get-Sha SHA256 $payload) -and $device.source_url -eq "$downloads" -and $device.signer -like '*O=NVIDIA Corporation*' -and $device.installed_driver_version -eq '32.0.16.1742' }
    skipped = { @($record.skipped | Where-Object { $_.vendor_id -in '1B36', '1AF4' -and $_.reason -like 'virtual display*' }).Count -eq 2 }
    atomic = { -not (Get-ChildItem -LiteralPath $folder -Filter '*.tmp' -Force) }
}
Case 'NVIDIA is current' '10DE:2684' @{ bound = $new } ($none + @{ code = 0; device = 'current'; version = '617.42' })
Case 'NVIDIA is older' '10DE:2684' @{ bound = (New-Driver '32.0.15.6142' 'NVIDIA'); after = $new } @{ code = 0; installs = 1 }
Case 'NVIDIA asks for a restart' '10DE:2684' @{ exit = 1 } @{ code = 0; device = 'reboot-pending' }
Case 'AMD latest' '1002:744C' $radeon @{ code = 0; signed = 2; device = 'installed'; from = 'adrenalin-edition-26\.9\.2-win11-b\.exe$'
    ran = 'Setup\.exe -INSTALL'; setup = { $signed[1] -like '*Setup.exe' }; hash = { $device.published_hash_verified -eq $false } }
Case 'AMD again' @() @{ again = $true } @{ code = 0; installs = 0; device = 'current' }
Case 'AMD recommended' '1002:744C' ($radeon + @{ channel = 'recommended' }) @{ code = 0; from = 'adrenalin-edition-26\.8\.1-win11-b\.exe$' }
Case 'Intel' '8086:E20B' $arc @{ code = 0; device = 'installed'; from = '^https://downloadmirror\.intel\.com/930514/gfx_win_101\.9150\.exe$'
    hash = { $device.published_hash_verified -eq $true } }

Case 'no GPU' '1B36:0100', '1AF4:1050', '1234:1111' @{} ($none + @{ code = 0; http = 0; status = 'no-gpu'; none = { -not @($record.devices).Count } })
Case 'an unknown vendor' '1A03:2000', '1B36:0100' @{} ($none + @{ code = 0; http = 0
    named = { @($record.skipped | Where-Object { $_.vendor_id -eq '1A03' -and $_.reason -like 'unknown vendor*' }).Count -eq 1 }
    logged = { "$($record.log)" -match 'no MiOS resolver for PCI vendor 1A03' } })
Case 'the step is off' '10DE:2684' @{ mode = 'none' } ($none + @{ code = 0; http = 0; status = 'disabled' })
foreach ($row in @(
    @('a changed package', '10DE:2684', @{ signature = 'HashMismatch' }, 'Authenticode', 1, 1),
    @('another publisher', '10DE:2684', @{ signer = 'Contoso Ltd' }, 'Authenticode', 1, 1),
    @('a look-alike host', '10DE:2684', @{ nvidia = $nvJson.Replace('//us.download.nvidia.com/', '//us.download.nvidia.com.evil.example/') }, 'allowed host', 0, 0),
    @('plain HTTP', '10DE:2684', @{ nvidia = $nvJson.Replace('https://us.', 'http://us.') }, 'allowed host', 0, 0),
    @('an unsupported device', '10DE:2684', @{ nvidia = '{"criteria":{"overallState":"false","IsSupported":{"state":"false"}},"DriverAttributes":null}' }, 'not supported', 0, 0),
    @('a cut download', '10DE:2684', @{ length = [long]990853168 }, 'server announced', 1, 0),
    @('a wrong published hash', '8086:E20B', ($arc + @{ sha512 = '0' * 128 }), 'SHA512 mismatch', 1, 0)
)) { Case $row[0] $row[1] $row[2] @{ code = 1; status = 'failed'; error = $row[3]; downloads = $row[4]; signed = $row[5]; installs = 0 } }
Case 'a failed installer' '10DE:2684' @{ exit = 2 } @{ code = 1; device = 'failed'; error = 'exit code 2' }
Case 'the old driver is still bound' '10DE:2684' @{ after = (New-Driver '10.0.26100.1' 'Microsoft') } @{ code = 1; error = 'bound to' }

"$count checks"
if ($bad) { exit 1 }

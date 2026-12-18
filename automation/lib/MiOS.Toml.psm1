# AI-hint: The ONE mios.toml regex reader for every PowerShell entrypoint (Get-MiOS.ps1, build-mios.ps1, installation/mios-common.ps1).
# AI-doc: usr/share/doc/mios/manual/installation.md
# Layer order is the mios_toml.py order, highest precedence first: user > host > vendor.
# Layer SOURCING (operator file, checkout, remote raw fetch) stays with the caller, which registers one provider
# scriptblock via Set-MiosTomlLayerProvider; it returns objects with Path, Text and Tier ('user'|'host'|'vendor').
# Parsing lives only here: no entrypoint carries its own copy.


$script:MiosTomlLayerProvider = $null

function Set-MiosTomlLayerProvider {
    param([Parameter(Mandatory)][scriptblock]$Provider)
    $script:MiosTomlLayerProvider = $Provider
}

function Get-MiosTomlLayers {
    # Provider layers, highest precedence first. -SourcePath keeps one layer, -VendorOnly keeps the system SSOT alone
    # (values an elevated step trusts never come from the operator layer).
    param([string]$SourcePath = '', [switch]$VendorOnly)
    if (-not $script:MiosTomlLayerProvider) { throw 'No mios.toml layer provider registered (Set-MiosTomlLayerProvider).' }
    $layers = @(& $script:MiosTomlLayerProvider)
    if ($SourcePath) { $layers = @($layers | Where-Object { $_.Path -eq $SourcePath }) }
    if ($VendorOnly) { $layers = @($layers | Where-Object { $_.Tier -eq 'vendor' }) }
    return , $layers
}

function Resolve-MiosTomlText {
    # Text of the highest-precedence layer. -OperatorOnly skips vendor layers: '' when no operator file exists.
    param([switch]$OperatorOnly)
    foreach ($l in @(Get-MiosTomlLayers)) {
        if ($OperatorOnly -and $l.Tier -eq 'vendor') { continue }
        return [string]$l.Text
    }
    return ''
}

function Get-MiosTomlValue {
    param(
        [Parameter(Mandatory)][string]$Section,
        [Parameter(Mandatory)][string]$Key,
        [Parameter(Mandatory)][AllowEmptyString()]$Default,
        [string]$SourcePath = '',
        [switch]$VendorOnly
    )
    $texts = @(Get-MiosTomlLayers -SourcePath $SourcePath -VendorOnly:$VendorOnly | ForEach-Object { $_.Text })
    return Get-MiosTomlValueFromLayers -Layers $texts -Section $Section -Key $Key -Default $Default
}

function Get-MiosTomlValueFromLayers {
    # The ONE regex reader for mios.toml text. Layers are TOML texts ordered
    # highest precedence first (user > host > vendor, the mios_toml.py order);
    # the first layer carrying a valid [Section].Key wins, an empty or
    # non-coercible hit falls through to the next layer, then $Default.
    # Coercion follows the type of $Default: int, bool, double, array
    # (int[] aware), else string with TOML basic/literal unquoting.
    # Layer sourcing (operator file, bootstrap checkout, remote raw fetch)
    # stays with the caller; parsing lives only here.
    param(
        [AllowNull()][AllowEmptyString()][string[]]$Layers,
        [Parameter(Mandatory)][string]$Section,
        [Parameter(Mandatory)][string]$Key,
        [Parameter(Mandatory)][AllowEmptyString()]$Default
    )
    foreach ($txt in @($Layers)) {
        if (-not $txt) { continue }
        $rxSec = '(?ms)^\[' + [regex]::Escape($Section) + '\][ \t]*\r?\n(?<body>.*?)(?=^\[[^\]]+\]|\z)'
        $mSec  = [regex]::Match($txt, $rxSec)
        if (-not $mSec.Success) { continue }
        $rxKey = '(?m)^[ \t]*' + [regex]::Escape($Key) + '[ \t]*=[ \t]*(?<val>.+?)[ \t]*(?:#.*)?$'
        $mKey  = [regex]::Match($mSec.Groups['body'].Value, $rxKey)
        if (-not $mKey.Success) { continue }
        $raw = $mKey.Groups['val'].Value.Trim()
        if ($Default -is [int]) {
            $n = 0
            if ([int]::TryParse(($raw -replace '_',''), [ref]$n)) { return $n }
            continue
        }
        if ($Default -is [bool]) {
            if ($raw -match '^(?i)true$')  { return $true }
            if ($raw -match '^(?i)false$') { return $false }
            continue
        }
        if ($Default -is [double] -or $Default -is [single]) {
            $d = 0.0
            if ([double]::TryParse($raw, [ref]$d)) { return $d }
            continue
        }
        if ($Default -is [array]) {
            if ($raw -match '^\[(.*)\]$') {
                $items = @($Matches[1] -split ',' | ForEach-Object {
                    $s = $_.Trim().Trim('"', "'", ' ', "`t", "`r", "`n")
                    if ($s) { $s }
                })
                if ($Default.Length -gt 0 -and $Default[0] -is [int]) {
                    $coerced = @()
                    foreach ($it in $items) {
                        $n = 0
                        if ([int]::TryParse($it, [ref]$n)) { $coerced += $n } else { $coerced = $null; break }
                    }
                    if ($null -ne $coerced) { return $coerced }
                    continue
                }
                return $items
            }
            continue
        }
        if ($raw.Length -ge 2) {
            $first = $raw[0]; $last = $raw[$raw.Length - 1]
            if ($first -eq '"' -and $last -eq '"') {
                # PS 5.1-safe sentinel; `u{0001} is PS 7-only.
                $bs = [string][char]0x01 + 'BS' + [string][char]0x01
                $inner = $raw.Substring(1, $raw.Length - 2)
                $inner = $inner -replace '\\\\', $bs
                $inner = $inner -replace '\\"', '"'
                $inner = $inner -replace '\\n', "`n"
                $inner = $inner -replace '\\t', "`t"
                $inner = $inner -replace '\\r', "`r"
                $inner = $inner -replace [regex]::Escape($bs), '\'
                if (-not [string]::IsNullOrWhiteSpace($inner)) { return $inner }
                continue
            }
            if ($first -eq "'" -and $last -eq "'") {
                $inner = $raw.Substring(1, $raw.Length - 2)
                if (-not [string]::IsNullOrWhiteSpace($inner)) { return $inner }
                continue
            }
        }
        if (-not [string]::IsNullOrWhiteSpace($raw)) { return $raw }
    }
    return $Default
}

Export-ModuleMember -Function Set-MiosTomlLayerProvider, Get-MiosTomlLayers, Resolve-MiosTomlText, Get-MiosTomlValue, Get-MiosTomlValueFromLayers

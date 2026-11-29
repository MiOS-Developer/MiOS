# Temporary operator helper (not part of the OS tree): enables Windows OpenSSH
# Server on this Blade for remote headless conversion, reachable from tailnet
# addresses only, and authorizes one session key. Idempotent; safe to re-run.
# Undo: Stop-Service sshd; Set-Service sshd -StartupType Disabled;
#       Remove-NetFirewallRule -Name mios-sshd-tailnet; remove the key line.
$ErrorActionPreference = 'Stop'
$Port = 2222
$Key  = 'ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIA1F8niosz/mFnc5GpYiQzUSGrW15QvLFArO4QHfjtIf mios-cloud-headless-session'

$id = [Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()
if (-not $id.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
    throw 'Run this in an elevated PowerShell (Run as administrator).'
}

Write-Host '--- what currently listens on port 22 ---'
Get-NetTCPConnection -LocalPort 22 -State Listen -ErrorAction SilentlyContinue |
    ForEach-Object { Get-Process -Id $_.OwningProcess -ErrorAction SilentlyContinue | Select-Object Id, Name, Path } |
    Format-Table -AutoSize | Out-String | Write-Host

if (-not (Get-Service sshd -ErrorAction SilentlyContinue)) {
    Write-Host 'Installing OpenSSH Server capability...'
    Add-WindowsCapability -Online -Name 'OpenSSH.Server~~~~0.0.1.0' | Out-Null
}
# First start generates host keys and the default sshd_config.
Start-Service sshd; Stop-Service sshd

$cfg = Join-Path $env:ProgramData 'ssh\sshd_config'
$lines = Get-Content $cfg
if ($lines -match '^\s*#?\s*Port\s') { $lines = $lines -replace '^\s*#?\s*Port\s.*', "Port $Port" }
else { $lines = @("Port $Port") + $lines }
Set-Content -Path $cfg -Value $lines -Encoding ascii

$ak = Join-Path $env:ProgramData 'ssh\administrators_authorized_keys'
if (-not (Test-Path $ak) -or -not (Select-String -Path $ak -SimpleMatch $Key -Quiet)) {
    Add-Content -Path $ak -Value $Key -Encoding ascii
}
icacls $ak /inheritance:r /grant 'Administrators:F' /grant 'SYSTEM:F' | Out-Null

if (-not (Get-NetFirewallRule -Name 'mios-sshd-tailnet' -ErrorAction SilentlyContinue)) {
    New-NetFirewallRule -Name 'mios-sshd-tailnet' -DisplayName 'MiOS sshd (tailnet only)' -Direction Inbound `
        -Protocol TCP -LocalPort $Port -RemoteAddress '100.64.0.0/10' -Action Allow | Out-Null
}

Set-Service sshd -StartupType Automatic
Start-Service sshd
Get-Service sshd | Format-Table Name, Status, StartType -AutoSize | Out-String | Write-Host
$ip = (Get-NetIPAddress -AddressFamily IPv4 -ErrorAction SilentlyContinue | Where-Object { $_.IPAddress -like '100.*' } | Select-Object -First 1).IPAddress
Write-Host ("READY: {0} is reachable as {1}@{2} on port {3}" -f $env:COMPUTERNAME, $env:USERNAME, $ip, $Port)

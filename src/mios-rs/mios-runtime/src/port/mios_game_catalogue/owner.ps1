# AI-hint: Answers OK when only this Windows account, the system and the administrators can change a file. enroll.rs fills in __SID__ and __PATH__ and runs it.
# AI-related: src/mios-rs/mios-runtime/src/port/mios_game_catalogue/enroll.rs
$ErrorActionPreference='Stop'
$current=[Security.Principal.WindowsIdentity]::GetCurrent().User.Value
if ($current -ne '__SID__') {exit 6}
$path='__PATH__'
$acl=Get-Acl -LiteralPath $path
$trusted=@($current,'S-1-5-18','S-1-5-32-544')
$owner=$acl.GetOwner([Security.Principal.SecurityIdentifier]).Value
if ($owner -notin $trusted) {exit 7}
foreach($r in $acl.GetAccessRules($true,$true,[Security.Principal.SecurityIdentifier])) {
 if ($r.AccessControlType -eq 'Allow' -and $r.IdentityReference.Value -notin $trusted -and
      ([int]$r.FileSystemRights -band 852310)) {exit 8}
}
'OK'

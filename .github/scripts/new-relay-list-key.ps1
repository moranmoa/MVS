# Creates the relay-list signing key (Q8): the key that signs the public
# relay list our relays serve on /mvs/relays/1. Run by the OWNER, on the
# offline machine, once (and again only for a rotation). CI and agents never
# run this and never see the secret key.
#
#   .\.github\scripts\new-relay-list-key.ps1 [-OutDir <folder>] [-Updater <path to updater.exe>] [-WhatIf]
#
# Writes <OutDir>\relay-list.key (secret, readable by you only) and
# relay-list.pub (public). OutDir defaults to $env:USERPROFILE\mvs-keys and
# must be outside any git checkout and any cloud-synced folder.
# Then it prints the public key to paste into
# core/updater/trust/relay-list-keys.json (a PR, reviewed by the tech lead and
# the security lead). Backup and rotation: docs/security/relay-list-key.md.
[CmdletBinding(SupportsShouldProcess)]
param(
  [string]$OutDir = (Join-Path $env:USERPROFILE 'mvs-keys'),
  [string]$Updater = 'updater',
  [ValidatePattern('^[a-z0-9_-]+$')][string]$Name = 'relay-list'
)
$ErrorActionPreference = 'Stop'

if (-not (Get-Command $Updater -ErrorAction SilentlyContinue)) {
  throw "updater CLI not found ('$Updater'): build it from a reviewed commit (cargo build --release -p updater) and pass -Updater <path>"
}

$full = [IO.Path]::GetFullPath($OutDir)
# Cloud-synced folders upload the secret key as soon as it is written.
$synced = @($env:OneDrive, $env:OneDriveConsumer, $env:OneDriveCommercial) | Where-Object { $_ }
foreach ($s in $synced) {
  if ($full.StartsWith([IO.Path]::GetFullPath($s), [StringComparison]::OrdinalIgnoreCase)) {
    throw "$full is inside the OneDrive folder ${s}: pick a folder that is not synced to the cloud"
  }
}
foreach ($marker in @('Dropbox', 'Google Drive', 'iCloudDrive')) {
  if ($full -match [regex]::Escape("\$marker\")) { throw "$full looks like a cloud-synced folder ($marker): pick another" }
}
$key = Join-Path $full "$Name.key"
$pub = Join-Path $full "$Name.pub"
if (Test-Path $key) { throw "$key already exists: not overwriting a key (for a rotation, use a new -Name, e.g. relay-list-2)" }

if (-not $PSCmdlet.ShouldProcess($full, "create the relay-list key $Name.key and $Name.pub")) { return }

if (-not (Test-Path $full)) { New-Item -ItemType Directory -Path $full | Out-Null }
# The updater refuses a folder inside a git checkout, never overwrites, and
# restricts the .key file to the current user before writing it.
& $Updater keygen --out $full --name $Name
if ($LASTEXITCODE -ne 0) { throw "updater keygen failed" }

$hex = (Get-Content -Raw $pub).Trim()
''
'Relay-list key created.'
"  secret: $key  (keep it offline; back it up now, see docs/security/relay-list-key.md)"
"  public: $hex"
''
'Paste the public key into core/updater/trust/relay-list-keys.json:'
''
'  {'
'    "keys": ['
"      `"$hex`""
'    ]'
'  }'
''
'During a rotation the file holds two keys: the current one and the next one.'

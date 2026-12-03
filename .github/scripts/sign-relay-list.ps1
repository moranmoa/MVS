# Signs the public relay list (Q8) with the relay-list key. Run by the OWNER
# with the key's drive mounted for this run only. CI and agents never hold the
# key.
#
#   .\.github\scripts\sign-relay-list.ps1 -Relays .\relays.json [-Key <relay-list.key>] [-Days 30] [-Out <signed.json>] [-WhatIf]
#
# relays.json is the list to publish, for example:
#
#   [ { "peer": "12D3KooW...", "addrs": [ "/dns4/relay.example.org/tcp/4001" ] } ]
#
# -WhatIf checks the list and shows what would be signed, without reading the
# key. Otherwise the list is signed (issuedAt now, valid -Days, at most 90),
# then verified with the key's .pub, and the script warns when that public key
# is not the one this checkout pins (core/updater/trust/relay-list-keys.json):
# clients only accept lists signed by a pinned key.
# Re-sign before the list expires. Where the signed file goes: our relays serve
# it on /mvs/relays/1 (relay side: devops). Docs: docs/security/relay-list-key.md.
[CmdletBinding(SupportsShouldProcess)]
param(
  [Parameter(Mandatory)][string]$Relays,
  [string]$Key = (Join-Path (Join-Path $env:USERPROFILE 'mvs-keys') 'relay-list.key'),
  [ValidateRange(1, 90)][int]$Days = 30,
  [string]$Out = ("relays-signed-{0}.json" -f (Get-Date -Format 'yyyyMMdd-HHmmss')),
  [string]$Updater = 'updater'
)
$ErrorActionPreference = 'Stop'

if (-not (Get-Command $Updater -ErrorAction SilentlyContinue)) {
  throw "updater CLI not found ('$Updater'): build it from a reviewed commit (cargo build --release -p updater) and pass -Updater <path>"
}
if (-not (Test-Path $Relays)) { throw "relay list not found: $Relays" }
if (Test-Path $Out) { throw "$Out already exists: pick another -Out" }

# The format rules, with no key involved.
& $Updater check-relays --relays $Relays --days $Days
if ($LASTEXITCODE -ne 0) { throw "the relay list does not pass the format rules: nothing signed" }

if (-not $PSCmdlet.ShouldProcess($Out, "sign $Relays with $Key, valid $Days days")) { return }

if (-not (Test-Path $Key)) { throw "key not found: $Key (mount the key's drive, or pass -Key)" }
$pub = [IO.Path]::ChangeExtension($Key, '.pub')
if (-not (Test-Path $pub)) { throw "public key not found next to the key: $pub" }

# The updater refuses a key inside a git checkout and never overwrites -Out.
& $Updater sign-relays --key $Key --relays $Relays --days $Days --out $Out
if ($LASTEXITCODE -ne 0) { throw "updater sign-relays failed" }
& $Updater verify-relays --list $Out --pub $pub
if ($LASTEXITCODE -ne 0) { throw "updater verify-relays failed on the list just signed: do not publish $Out" }

$hex = (Get-Content -Raw $pub).Trim()
$pinnedFile = Join-Path $PSScriptRoot '..\..\core\updater\trust\relay-list-keys.json'
if (Test-Path $pinnedFile) {
  $pinned = @((Get-Content -Raw $pinnedFile | ConvertFrom-Json).keys)
  if ($pinned -notcontains $hex) {
    Write-Warning "this key ($hex) is not in core/updater/trust/relay-list-keys.json: clients built from this checkout will refuse the list"
  }
}
"signed: $Out (valid $Days days; re-sign before it expires)"

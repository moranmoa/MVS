# One command for the OWNER to sign and publish a release to installed apps:
# steps 3-6 of docs/release/RELEASING.md. Run locally, never in CI: it is the
# only place the update root key is used.
#
#   .\.github\scripts\publish-release.ps1 -Tag v0.3.1 [-Channels alpha,beta] [-Key <path>] [-RequireFrom 0.3.1 | -NotRequired] [-WhatIf]
#
# Every release is REQUIRED by default (docs/design/always-required-update.md
# §1): it revokes every published version below its own, as if
# -RequireFrom <its version> were given. -NotRequired is only for publishing
# the version that is already live again; for a new version it stops. The
# script also stops when a platform that has an artifact in the live manifest
# has none in this release, since its users would be revoked with nothing
# to update to. Re-signing the live release (the re-sign duty,
# docs/release/RELEASING.md) is a plain re-run with the same -Tag.
#
# Channels: both by default, signed in one key-drive session. The app's
# "stable" setting reads the **alpha** manifest (core/api/src/update.rs:
# Stable -> "alpha"), "beta" reads beta; a release published to beta only
# never reaches stable users. -Channels beta publishes one channel only.
#
# The key comes from -Key or $env:MVS_ROOT_KEY, on an encrypted removable
# drive that is connected only while signing (core/updater/SECURITY.md). This
# script never prints, copies or uploads it, and refuses a key inside the
# repository or in a synced folder.
#
# 1. Downloads the tag's draft or pre-release and checks every file against
#    SHA256SUMS, and the channel's manifest body against both.
# 2. Restamps the body when it is older than -RestampAfterHours.
# 3. Builds `updater` from the tag's own source (git archive of the tag, which
#    must be on origin/main). Never a downloaded binary.
# 4. Shows a summary and asks you to type the version to go on.
# 5. Only now: asks you to connect the key drive, checks the key, signs, and
#    runs `updater verify` against the tag's core/updater/trust/root.json,
#    the payloads included. Then asks you to remove the drive.
# 6. Publishes the release (--draft=false --prerelease), then runs
#    publish-update.ps1 for the channel.
# Any failure stops it before anything is signed or uploaded.
#
# -WhatIf does all of the checks and the build, then stops before signing
# and uploading (no key needed, no confirmation asked).
param(
  [Parameter(Mandatory)][ValidatePattern('^v\d+\.\d+\.\d+$')][string]$Tag,
  [Alias('Channel')][ValidateSet('beta', 'alpha')][string[]]$Channels = @('alpha', 'beta'),
  [string]$Key,
  # Root rotations (root-2.json, ...), oldest first; passed to verify and
  # uploaded by publish-update.ps1. Read while the key drive is connected.
  [string[]]$Roots = @(),
  [int]$RestampAfterHours = 48,
  # A REQUIRED release (docs/design/required-update.md): revoke every
  # published version below this one, on each channel (manifest-body.mjs
  # --require-from). The default is this release's own version. The summary
  # lists what is revoked before you sign.
  [ValidatePattern('^\d+\.\d+\.\d+$')][string]$RequireFrom,
  # Not required: only when this version is already the live one on every
  # channel (a re-publish). Never for a new version.
  [switch]$NotRequired,
  [switch]$WhatIf,
  [string]$Repo = 'moranmoa/MVS'
)
# Read the key's path once, then drop it from the environment before any
# native command runs: git, gh, cargo (build scripts) and node never see it.
if (-not $Key) { $Key = $env:MVS_ROOT_KEY }
Remove-Item Env:\MVS_ROOT_KEY -ErrorAction SilentlyContinue
$ErrorActionPreference = 'Stop'
# UTF-8 output (notes, and older Hebrew notes).
[Console]::OutputEncoding = [Text.Encoding]::UTF8
$version = $Tag.Substring(1)

function Fail([string]$why) {
  Write-Host "STOPPED: $why" -ForegroundColor Red
  Write-Host 'No step after this one ran.' -ForegroundColor Red
  exit 1
}
function Step([string]$what) { Write-Host "`n== $what" -ForegroundColor Cyan }
function Ok([string]$what) { Write-Host "ok: $what" }
# A native command that must succeed. Judged by its exit code only: under
# 'Stop', Windows PowerShell 5.1 turns a redirected stderr line of a native
# program into a terminating error, even on success (publish-update.ps1).
function Run([string]$what, [scriptblock]$cmd) {
  $prev = $ErrorActionPreference
  $ErrorActionPreference = 'Continue'
  try { & $cmd } finally { $ErrorActionPreference = $prev }
  if ($LASTEXITCODE -ne 0) { Fail "$what (exit code $LASTEXITCODE)" }
}
$Channels = @($Channels | Select-Object -Unique)
if ($NotRequired -and $RequireFrom) { Fail 'give -RequireFrom or -NotRequired, not both' }
# Required by default (always-required-update.md §1).
if (-not $NotRequired -and -not $RequireFrom) { $RequireFrom = $version }

# The manifest installed apps read now on update-<channel>, or $null when
# that channel was never published. Only for the checks below (platforms,
# -NotRequired), never trusted: what is signed comes from this release.
function Get-LiveBody([string]$Channel, [string]$Into) {
  $prev = $ErrorActionPreference
  $ErrorActionPreference = 'Continue'
  try { $out = (gh api "repos/$Repo/releases/tags/update-$Channel" 2>&1 | Out-String) } finally { $ErrorActionPreference = $prev }
  if ($LASTEXITCODE -ne 0) {
    if ($out -match 'HTTP 404') { return $null }
    Fail "can't read update-$Channel on $Repo (network?): the platform check needs it"
  }
  New-Item -ItemType Directory -Force $Into | Out-Null
  Run "downloading the live $Channel manifest" { gh release download "update-$Channel" --repo $Repo --pattern manifest.json --dir $Into --clobber }
  $file = Join-Path $Into 'manifest.json'
  if (-not (Test-Path $file)) { return $null }
  try { return ((Get-Content -Raw -Encoding UTF8 $file | ConvertFrom-Json).signed | ConvertFrom-Json) }
  catch { Fail "the live $Channel manifest isn't readable: $_" }
}

# --- 0. Preconditions -------------------------------------------------------
Step 'Checks before starting'
foreach ($tool in 'git', 'gh', 'cargo', 'node', 'tar') {
  if (-not (Get-Command $tool -ErrorAction SilentlyContinue)) { Fail "'$tool' is not installed or not on PATH" }
}
if ($env:CI -or $env:GITHUB_ACTIONS) { Fail 'this script is for the owner''s own PC, never CI' }
$repoRoot = (git -C $PSScriptRoot rev-parse --show-toplevel)
if ($LASTEXITCODE -ne 0 -or -not $repoRoot) { Fail 'run it from a checkout of the repository' }
$repoRoot = [IO.Path]::GetFullPath($repoRoot)

Run 'gh is not logged in (gh auth login)' { gh auth status *> $null }
# Only that a key is named; the drive is connected later, for signing only.
if (-not $WhatIf -and -not $Key) { Fail 'no signing key: pass -Key <path> or set $env:MVS_ROOT_KEY' }

$work = Join-Path ([IO.Path]::GetTempPath()) ("mvs-release-$version-" + [Guid]::NewGuid().ToString('N').Substring(0, 8))
New-Item -ItemType Directory $work | Out-Null
$dl = Join-Path $work 'release'
$src = Join-Path $work 'src'
New-Item -ItemType Directory $dl, $src | Out-Null
Ok "working folder $work"

# --- 1. The tag's source ----------------------------------------------------
Step "Source of $Tag"
Run "git fetch of $Tag and main from origin (is the tag pushed?)" { git -C $repoRoot fetch --quiet origin main "refs/tags/${Tag}:refs/tags/$Tag" }
$commit = (git -C $repoRoot rev-parse --verify --quiet "$Tag^{commit}")
if ($LASTEXITCODE -ne 0 -or -not $commit) { Fail "tag $Tag not found" }
git -C $repoRoot merge-base --is-ancestor $commit origin/main
if ($LASTEXITCODE -ne 0) { Fail "$Tag ($commit) is not on origin/main: only a reviewed commit is released" }
$tarball = Join-Path $work 'src.tar'
Run 'git archive of the tag' { git -C $repoRoot archive --format=tar -o $tarball $commit core .github/scripts }
Run 'unpacking the tag''s source' { tar -xf $tarball -C $src }
Ok "$Tag is $commit, on origin/main"

# --- 2. Release files and checksums -----------------------------------------
Step "Release $Tag"
$relJson = (gh release view $Tag --repo $Repo --json isDraft,isPrerelease,tagName)
if ($LASTEXITCODE -ne 0) { Fail "no release for $Tag on $Repo" }
$rel = $relJson | ConvertFrom-Json
if (-not $rel.isDraft -and -not $rel.isPrerelease) { Fail "$Tag is already published as a full release; this script only handles drafts and pre-releases" }
Run 'downloading the release files' { gh release download $Tag --repo $Repo --dir $dl }

$sumsFile = Join-Path $dl 'SHA256SUMS'
if (-not (Test-Path $sumsFile)) { Fail 'the release has no SHA256SUMS' }
$sums = @{}
foreach ($line in Get-Content $sumsFile) {
  if (-not $line.Trim()) { continue }
  if ($line -notmatch '^([0-9a-f]{64}) [ *]?(\S+)$') { Fail "bad SHA256SUMS line: $line" }
  $sum = $Matches[1]; $file = $Matches[2]
  if ($file -match '[\\/]') { Fail "SHA256SUMS names a path, not a file: $file" }
  $path = Join-Path $dl $file
  if (-not (Test-Path -PathType Leaf $path)) { Fail "$file is in SHA256SUMS but not in the release" }
  if ((Get-FileHash $path -Algorithm SHA256).Hash.ToLower() -ne $sum) { Fail "$file does not match SHA256SUMS" }
  $sums[$file] = $sum
}
Ok "$($sums.Count) files match SHA256SUMS"

# --- 3. Each channel's manifest body ----------------------------------------
$now = [DateTimeOffset]::UtcNow.ToUnixTimeSeconds()
$plans = @()
foreach ($Channel in $Channels) {
  Step "Manifest body for $Channel"
  $bodyFile = Join-Path $dl "manifest-body-$Channel.json"
  if (-not (Test-Path $bodyFile)) { Fail "the release has no manifest-body-$Channel.json" }
  $body = Get-Content -Raw -Encoding UTF8 $bodyFile | ConvertFrom-Json
  if ($body.version -ne $version) { Fail "$Channel body version is '$($body.version)', not $version" }
  if ($body.channel -ne $Channel) { Fail "body channel is '$($body.channel)', not $Channel" }
  $platforms = @($body.artifacts.PSObject.Properties)
  if ($platforms.Count -eq 0) { Fail "the $Channel body lists no artifacts" }
  $payloads = @()
  foreach ($p in $platforms) {
    # The updater fetches only mvs-<version>-<platform>.zip (publish-update.ps1).
    $name = "mvs-$version-$($p.Name).zip"
    if (-not $sums.ContainsKey($name)) { Fail "$name is not in SHA256SUMS" }
    if ($p.Value.sha256 -ne $sums[$name]) { Fail "the $Channel body's sha256 for $name differs from SHA256SUMS" }
    if ((Get-Item (Join-Path $dl $name)).Length -ne $p.Value.size) { Fail "the $Channel body's size for $name differs from the file" }
    $payloads += [pscustomobject]@{ Platform = $p.Name; File = (Join-Path $dl $name); Name = $name; Sha256 = $p.Value.sha256; Size = $p.Value.size }
  }
  Ok "the $Channel body's artifacts match SHA256SUMS and the files"

  # Never strand a platform (always-required-update.md §1): this release
  # revokes the live one, so every platform the live one serves needs an
  # artifact here. A hard stop, also for -NotRequired.
  $live = Get-LiveBody $Channel (Join-Path $work "live-$Channel")
  if ($live) {
    # Never publish over a newer live version (TL on #713): that would serve
    # an older build, and every client already past it would see nothing
    # (G1 anti-rollback). Re-publishing the live one itself is fine.
    $liveV = $null
    if (-not [version]::TryParse([string]$live.version, [ref]$liveV)) {
      Fail "the live $Channel manifest has a version this script can't read: '$($live.version)'"
    }
    if ($liveV -gt [version]$version) {
      Fail "the live $Channel version is $($live.version), newer than $Tag ($version): publish a newer tag, never an older one"
    }
    $have = @($platforms | ForEach-Object { $_.Name })
    $stranded = @($live.artifacts.PSObject.Properties | ForEach-Object { $_.Name } | Where-Object { $have -notcontains $_ })
    if ($stranded.Count) {
      Fail "the live $Channel manifest ($($live.version)) serves $($stranded -join ', '), but $Tag has no artifact for it: those users would be required to update with nothing to update to"
    }
    Ok "every platform the live $Channel manifest ($($live.version)) serves has an artifact"
  } else {
    Ok "nothing live on update-$Channel yet (first publish): no platform to keep"
  }
  if ($NotRequired -and (-not $live -or $live.version -ne $version)) {
    Fail "-NotRequired is only for re-publishing the live version; the live $Channel version is $(if ($live) { $live.version } else { 'none' }), not $version. Every new release is required (always-required-update.md §1)"
  }

  $restamped = $false
  if ($RequireFrom) {
    Run "making the $Channel body a required release (below $RequireFrom)" { node (Join-Path $src '.github/scripts/manifest-body.mjs') --restamp $bodyFile --days 14 --require-from $RequireFrom }
    $body = Get-Content -Raw -Encoding UTF8 $bodyFile | ConvertFrom-Json
    $restamped = $true
    Ok "$Channel body revokes $(@($body.revoked).Count) version(s), restamped for 14 days (hashes untouched)"
  } elseif ($now - [int64]$body.issued_at -gt $RestampAfterHours * 3600) {
    Run "restamping the $Channel body" { node (Join-Path $src '.github/scripts/manifest-body.mjs') --restamp $bodyFile --days 14 }
    $body = Get-Content -Raw -Encoding UTF8 $bodyFile | ConvertFrom-Json
    $restamped = $true
    Ok "$Channel body restamped: valid 14 days from now (hashes untouched)"
  }
  if ([int64]$body.expires_at -le $now) { Fail "the $Channel body has already expired" }
  $plans += [pscustomobject]@{ Channel = $Channel; BodyFile = $bodyFile; Body = $body; Payloads = $payloads; Restamped = $restamped; Manifest = (Join-Path $work "manifest-$Channel.json") }
}

# --- 4. The updater, built from the tag -------------------------------------
Step "Building updater from $Tag (not a downloaded binary)"
$target = Join-Path $work 'target'
Run 'cargo build of updater' { cargo build --release --locked -p updater --manifest-path (Join-Path $src 'core/Cargo.toml') --target-dir $target }
$exeName = 'updater'
if ($env:OS -eq 'Windows_NT') { $exeName = 'updater.exe' }
$updater = Join-Path $target "release/$exeName"
if (-not (Test-Path $updater)) { Fail "the build produced no $exeName" }
$root = Join-Path $src 'core/updater/trust/root.json'
if (-not (Test-Path $root)) { Fail "$Tag has no core/updater/trust/root.json" }
Ok "updater built; root.json from $Tag"

# --- 5. Summary and the one confirmation ------------------------------------
Step 'Summary'
$utc = { param($t) [DateTimeOffset]::FromUnixTimeSeconds([int64]$t).UtcDateTime.ToString('yyyy-MM-dd HH:mm') + ' UTC' }
$state = 'pre-release'
if ($rel.isDraft) { $state = 'draft' }
Write-Host "  version   $version   ($Tag, $state, commit $($commit.Substring(0, 10)))"
foreach ($pl in $plans) {
  $label = $pl.Channel
  if ($pl.Channel -eq 'alpha') { $label = 'alpha (the app''s "stable")' }
  Write-Host "  channel   $label  -> update-$($pl.Channel)"
  Write-Host "    issued  $(& $utc $pl.Body.issued_at)$(if ($pl.Restamped) { '  (restamped now)' })"
  Write-Host "    expires $(& $utc $pl.Body.expires_at)"
  foreach ($p in $pl.Payloads) { Write-Host ("    {0,-16} {1}  {2} bytes  {3}" -f $p.Platform, $p.Sha256, $p.Size, $p.Name) }
  if ($pl.Body.revoked -and @($pl.Body.revoked).Count) { Write-Host "    revokes $(@($pl.Body.revoked) -join ', ')" -ForegroundColor Yellow }
}
if ($NotRequired) { Write-Host '  NOT required: a re-publish of the live version (-NotRequired)' -ForegroundColor Yellow }
else { Write-Host "  required  every version below $RequireFrom must update (the default)" }
if (-not ($Channels -contains 'alpha')) { Write-Host '  note: not publishing to alpha, so users on "stable" will not get this update' -ForegroundColor Yellow }
$body = $plans[0].Body
# The notes once: English (from 0.4.1 every locale carries the same text),
# else whichever locale the body has.
$noteProps = @()
if ($body.notes) { $noteProps = @($body.notes.PSObject.Properties) }
$shown = $noteProps | Where-Object { $_.Name -eq 'en' } | Select-Object -First 1
if (-not $shown) { $shown = $noteProps | Select-Object -First 1 }
if ($shown) {
  Write-Host '  notes'
  $lines = @(($shown.Value -split "`n") | Where-Object { $_.Trim() } | Select-Object -First 3)
  foreach ($l in $lines) { if ($l.Length -gt 110) { $l = $l.Substring(0, 110) + '...' }; Write-Host "    | $l" }
} else { Write-Host '  notes     (none)' -ForegroundColor Yellow }
if ($Roots.Count) { Write-Host "  rotations $(($Roots | ForEach-Object { Split-Path -Leaf $_ }) -join ', ')" }

if ($WhatIf) {
  Step 'WhatIf: stopping before signing and uploading'
  Write-Host "  would ask you to connect the key drive once, check the key, and sign $(($plans | ForEach-Object { "manifest-body-$($_.Channel).json" }) -join ' and ')"
  Write-Host "  would run: updater verify --root <tag>/core/updater/trust/root.json, for each channel and payload"
  if ($rel.isDraft) { Write-Host "  would run: gh release edit $Tag --draft=false --prerelease" }
  foreach ($pl in $plans) { Write-Host "  would run: publish-update.ps1 -Tag $Tag -Channel $($pl.Channel)  (creates update-$($pl.Channel) if it doesn't exist)" }
  Write-Host "  checked files are in $work"
  exit 0
}

$answer = Read-Host "`nType the version ($version) to sign and publish it to $($Channels -join ' and '), anything else to stop"
if ($answer.Trim() -ne $version) { Fail 'not confirmed' }

# --- 6. Key drive, sign and verify ------------------------------------------
# Everything that needs the network or runs third-party code is done. The
# key's path is never printed: messages say "the key" only.
Step 'Key drive'
if (-not $Key) { Fail 'no signing key: pass -Key <path> or set $env:MVS_ROOT_KEY' }
[void](Read-Host 'Connect the key drive now, then press Enter')
if (-not (Test-Path -PathType Leaf -LiteralPath $Key)) { Fail 'the signing key (-Key / MVS_ROOT_KEY) is not a file that exists: is the drive connected?' }
$keyPath = (Resolve-Path -LiteralPath $Key).ProviderPath
$sep = [IO.Path]::DirectorySeparatorChar
if ($keyPath.StartsWith($repoRoot + $sep, [StringComparison]::OrdinalIgnoreCase)) {
  Fail 'the signing key is inside the repository checkout; keep it on an encrypted removable drive'
}
# Synced folders upload the key: OneDrive (any of its variables), Dropbox,
# Google Drive, iCloud Drive.
$synced = @($env:OneDrive, $env:OneDriveConsumer, $env:OneDriveCommercial) | Where-Object { $_ }
foreach ($s in $synced) {
  if ($keyPath.StartsWith([IO.Path]::GetFullPath($s).TrimEnd($sep) + $sep, [StringComparison]::OrdinalIgnoreCase)) {
    Fail 'the signing key is in a OneDrive folder; keep it on an encrypted removable drive'
  }
}
if ($keyPath -match '(?i)[\\/](OneDrive[^\\/]*|Dropbox|Google Drive|GoogleDrive|My Drive|iCloudDrive|iCloud Drive)[\\/]') {
  Fail 'the signing key is in a cloud-synced folder (OneDrive, Dropbox, Google Drive or iCloud): it would be uploaded. Keep it on an encrypted removable drive'
}
$keyRoot = [IO.Path]::GetPathRoot($keyPath)
$driveType = $null
try { $driveType = ([IO.DriveInfo]::new($keyRoot)).DriveType } catch { }
if ("$driveType" -ne 'Removable') {
  Write-Host "warning: the key is not on a removable drive ($(if ($driveType) { $driveType } else { 'unknown type' })). SECURITY.md wants an encrypted removable drive, connected only while signing." -ForegroundColor Yellow
}
Ok 'signing key found (path not shown)'
# Root rotations are public; copy them now so the drive can go before the upload.
$rotations = @()
foreach ($r in $Roots) {
  if (-not (Test-Path -PathType Leaf -LiteralPath $r)) { Fail "root rotation file not found: $r" }
  $copy = Join-Path $work (Split-Path -Leaf $r)
  Copy-Item -LiteralPath $r $copy
  $rotations += $copy
}
$Roots = $rotations

# Every channel is signed and verified while the drive is connected, once.
foreach ($pl in $plans) {
  Step "Signing $($pl.Channel)"
  $prev = $ErrorActionPreference
  $ErrorActionPreference = 'Continue'
  $out = & $updater sign-manifest --key $keyPath --body $pl.BodyFile --out $pl.Manifest 2>&1 | Out-String
  $code = $LASTEXITCODE
  $ErrorActionPreference = $prev
  # The updater names the key file in its errors; never echo the path.
  Write-Host ($out.Replace($keyPath, '<key>'))
  if ($code -ne 0) { Fail "updater sign-manifest failed ($($pl.Channel))" }

  Step "Verifying $($pl.Channel)"
  foreach ($p in $pl.Payloads) {
    $verifyArgs = @('verify', '--manifest', $pl.Manifest, '--root', $root, '--artifact', $p.File, '--platform', $p.Platform)
    foreach ($r in $Roots) { $verifyArgs += @('--root-update', $r) }
    Run "updater verify ($($pl.Channel), $($p.Platform))" { & $updater @verifyArgs }
  }
  Ok "$($pl.Channel): signature, root chain, expiry and payload hashes verified"
}
$keyPath = $null
$Key = $null
[void](Read-Host "`nRemove the key drive now, then press Enter to upload")

# --- 7. Publish -------------------------------------------------------------
Step 'Publishing'
if ($rel.isDraft) {
  Run 'publishing the release' { gh release edit $Tag --repo $Repo --draft=false --prerelease }
  Ok "$Tag published as a pre-release"
}
foreach ($pl in $plans) {
  $publishArgs = @{ Tag = $Tag; Channel = $pl.Channel; Manifest = $pl.Manifest; Root = $root; Updater = $updater; Repo = $Repo }
  if ($Roots.Count) { $publishArgs.Roots = $Roots }
  try { & (Join-Path $PSScriptRoot 'publish-update.ps1') @publishArgs }
  catch { Fail "publish-update.ps1 ($($pl.Channel)): $_ (the release and any channel above may already be published; re-run with -Channels $($pl.Channel) to retry this one)" }
  Ok "$version is on update-$($pl.Channel)"
}
Write-Host "`nDone: $version is on $(($plans | ForEach-Object { "update-$($_.Channel)" }) -join ' and '). Installed apps pick it up at their next check (6 h ± 30 min, or on restart): ""stable"" reads alpha, ""beta"" reads beta." -ForegroundColor Green
Write-Host "Signed manifests kept in $work"

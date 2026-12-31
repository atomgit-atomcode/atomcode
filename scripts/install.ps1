# AtomCode installer for Windows - PowerShell
#
#   irm https://raw.atomgit.com/atomgit_atomcode/atomcode/raw/main/scripts/install.ps1 | iex
#
# Env overrides:
#   $env:ATOMCODE_VERSION   release tag to install (default: latest release,
#                             auto-detected from the AtomGit API or release manifest)
#   $env:ATOMCODE_PREFIX    install dir (default: %LOCALAPPDATA%\AtomCode)
# IMPORTANT: when changing install paths, registry edits, or filenames here,
# also update scripts/uninstall.ps1 AND
# crates/atomcode-cli/src/uninstall/paths.rs. The CI parity test guards
# the manifest, but binary path / PATH edit are not checked.

param(
  [string]$Invite = ""
)

# `irm ... | iex` runs this in the person's own PowerShell: an `exit` here would close
# their window together with the message that says why. Failures `throw` instead.
$ErrorActionPreference = "Stop"

# The user PATH as it is stored. Read or written through [Environment], entries such as
# %JAVA_HOME%\bin come back expanded and are kept that way for good.
function Get-UserPath {
    $Key = [Microsoft.Win32.Registry]::CurrentUser.OpenSubKey("Environment")
    if (-not $Key) { return "" }
    try { return [string]$Key.GetValue("Path", "", "DoNotExpandEnvironmentNames") }
    finally { $Key.Close() }
}
function Set-UserPath([string]$Value) {
    $Key = [Microsoft.Win32.Registry]::CurrentUser.CreateSubKey("Environment")
    try {
        $Kind = "ExpandString"
        if ($Key.GetValueNames() -contains "Path") { $Kind = $Key.GetValueKind("Path") }
        $Key.SetValue("Path", $Value, $Kind)
    } finally { $Key.Close() }
    # Setting any variable through .NET tells running programs that the environment
    # changed; removing one that never existed changes nothing else.
    [Environment]::SetEnvironmentVariable("AtomCodePathChanged", $null, "User")
}

# --- referral invite argument fallback ---
if (-not $Invite) {
  $Invite = $env:ATOMCODE_INVITE
}

$RepoBase = "https://atomgit.com/atomgit_atomcode/atomcode/releases/download"
$RepoLatestApi = "https://api.atomgit.com/api/v5/repos/atomgit_atomcode/atomcode/releases/latest"
$RepoLatestReleaseManifest = "$RepoBase/latest/latest.json"
$RepoLatestManifest = "https://raw.atomgit.com/atomgit_atomcode/atomcode/raw/main/latest.json"

# --- detect arch ---
# Prefer PROCESSOR_ARCHITEW6432 (set only when a 32-bit process runs on a 64-bit
# OS - it holds the real OS arch). Fall back to PROCESSOR_ARCHITECTURE.
# Avoids RuntimeInformation::OSArchitecture which is empty on older PS 5.1/.NET.
$RealArch = if ($env:PROCESSOR_ARCHITEW6432) {
    $env:PROCESSOR_ARCHITEW6432
} else {
    $env:PROCESSOR_ARCHITECTURE
}

switch ($RealArch) {
    "AMD64" { $ArchTag = "x64" }
    "ARM64" { $ArchTag = "arm64" }
    default {
        Write-Host "Unsupported architecture: $RealArch (supported: AMD64, ARM64)" -ForegroundColor Red
        throw "AtomCode was not installed."
    }
}

# --- resolve version ---
# Honor $env:ATOMCODE_VERSION if set; otherwise auto-detect the latest release
# tag from the API, then the published manifest. Never silently pin an old release.
if ($env:ATOMCODE_VERSION) {
    $Version = $env:ATOMCODE_VERSION
} else {
    Write-Host "==> Detecting latest version"
    try {
        [Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12
        $ProgressPreference = 'SilentlyContinue'
        $Latest = Invoke-RestMethod -Uri $RepoLatestApi -UseBasicParsing -TimeoutSec 10
        $Version = $Latest.tag_name
        if ($Version -isnot [string] -or $Version -cnotmatch '^v[0-9]+\.[0-9]+\.[0-9]+(-[A-Za-z0-9.-]+)?(\+[A-Za-z0-9.-]+)?\z') { $Version = $null }
    } catch {
        $Version = $null
    }
    if (-not $Version) {
        Write-Host "==> Release API unavailable; checking release manifest"
        try {
            $Manifest = Invoke-RestMethod -Uri $RepoLatestReleaseManifest -UseBasicParsing -TimeoutSec 10
            $Version = $Manifest.version
            if ($Version -isnot [string] -or $Version -cnotmatch '^v[0-9]+\.[0-9]+\.[0-9]+(-[A-Za-z0-9.-]+)?(\+[A-Za-z0-9.-]+)?\z') { $Version = $null }
        } catch {
            $Version = $null
        }
    }
    if (-not $Version) {
        Write-Host "==> Release manifest unavailable; checking main manifest"
        try {
            $Manifest = Invoke-RestMethod -Uri $RepoLatestManifest -UseBasicParsing -TimeoutSec 10
            $Version = $Manifest.version
            if ($Version -isnot [string] -or $Version -cnotmatch '^v[0-9]+\.[0-9]+\.[0-9]+(-[A-Za-z0-9.-]+)?(\+[A-Za-z0-9.-]+)?\z') { $Version = $null }
        } catch {
            $Version = $null
        }
    }
    if (-not $Version) {
        throw "Could not determine the latest release. Retry or set ATOMCODE_VERSION to a release tag."
    }
}

$BinName = "atomcode-$Version-windows-$ArchTag.exe"
$Url = "$RepoBase/$Version/$BinName"

# --- pick install dir ---
$Prefix = if ($env:ATOMCODE_PREFIX) {
    $env:ATOMCODE_PREFIX
} else {
    Join-Path $env:LOCALAPPDATA "AtomCode"
}

if (-not (Test-Path $Prefix)) {
    New-Item -ItemType Directory -Path $Prefix -Force | Out-Null
}

# --- referral invite code handling ---
if ($Invite) {
  if ($Invite -match '^[A-Za-z0-9]{8}$') {
    $AtomcodeDir = if ($env:ATOMCODE_HOME) {
      $env:ATOMCODE_HOME
    } else {
      Join-Path $env:USERPROFILE ".atomcode"
    }

    New-Item -ItemType Directory -Force -Path $AtomcodeDir | Out-Null

    $InstallUuid = [guid]::NewGuid().ToString()

    $pendingInvite = @"
invite_code=$Invite
install_uuid=$InstallUuid
attempted_at=$([DateTimeOffset]::UtcNow.ToUnixTimeSeconds())
"@

    Set-Content -Path (Join-Path $AtomcodeDir "pending_invite") -Value $pendingInvite
  } else {
    Write-Warning "Invalid invite code format, skipping referral"
  }
}
# --- end referral handling ---

# --- download ---
$Dest = Join-Path $Prefix "atomcode.exe"
$TmpFile = Join-Path $env:TEMP "atomcode-download.exe"

# The sha256 the release publishes for this asset, or $null when no manifest has one.
# A manifest that could not be fetched is not one without a digest: it is asked for
# again, and what it would have said is reported in $script:DigestUnknown.
$script:DigestUnknown = $null
function Get-PublishedDigest {
    foreach ($ManifestUrl in @("$RepoBase/$Version/latest.json", $RepoLatestManifest)) {
        foreach ($Attempt in 1..3) {
            try {
                $Published = Invoke-RestMethod -Uri $ManifestUrl -UseBasicParsing -TimeoutSec 10
                if ($Published.version -eq $Version) {
                    $Digest = $Published.binaries."windows-$ArchTag".sha256
                    if ($Digest) {
                        $script:DigestUnknown = $null
                        return $Digest
                    }
                }
                break
            } catch {
                $Status = $_.Exception.Response.StatusCode
                if ($Status -and [int]$Status -eq 404) { break }
                if ($Attempt -eq 3) { $script:DigestUnknown = "$ManifestUrl ($($_.Exception.Message))" }
                else { Start-Sleep -Seconds $Attempt }
            }
        }
    }
    return $null
}

# Try the release's "<asset>.tar.gz" (about a third of the size), leaving the
# unpacked binary at $OutFile. Returns $false on any failure: the archive is only
# a smaller way to the same bytes, and not every release publishes one. It is used
# only when the unpacked binary matches $Digest, the one published for the asset.
function Get-BinaryFromArchive($AssetUrl, $OutFile, $Digest) {
    if (-not $Digest) { return $false }
    # Windows 10 1803+ ships tar.exe. Named in full: a tar from Git or MSYS that
    # comes first on PATH reads "C:" as a remote host.
    $Tar = Join-Path $env:SystemRoot "System32\tar.exe"
    if (-not (Test-Path $Tar)) { return $false }
    $Work = Join-Path $env:TEMP ("atomcode-download-" + [guid]::NewGuid().ToString("N"))
    try {
        $Unpacked = Join-Path $Work "unpacked"
        New-Item -ItemType Directory -Path $Unpacked -Force | Out-Null
        $Archive = Join-Path $Work "archive.tar.gz"
        Invoke-WebRequest -Uri "$AssetUrl.tar.gz" -OutFile $Archive -UseBasicParsing
        & $Tar -xzf $Archive -C $Unpacked | Out-Null
        if ($LASTEXITCODE -ne 0) { return $false }
        $Files = @(Get-ChildItem -Path $Unpacked -File)
        if ($Files.Count -ne 1) { return $false }
        if ((Get-FileHash -Path $Files[0].FullName -Algorithm SHA256).Hash -ne $Digest) { return $false }
        Move-Item -Path $Files[0].FullName -Destination $OutFile -Force
        return $true
    } catch {
        return $false
    } finally {
        Remove-Item $Work -Recurse -Force -ErrorAction SilentlyContinue
    }
}

Write-Host "==> Downloading $BinName"
Write-Host "    from $Url"

try {
    [Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12
    $ProgressPreference = 'SilentlyContinue'
    $PublishedDigest = Get-PublishedDigest
    if (-not (Get-BinaryFromArchive $Url $TmpFile $PublishedDigest)) {
        Write-Host "==> No usable compressed download; fetching the uncompressed binary"
        Invoke-WebRequest -Uri $Url -OutFile $TmpFile -UseBasicParsing
    }
} catch {
    Write-Host "Error: download failed." -ForegroundColor Red
    Write-Host "       $_" -ForegroundColor Red
    Write-Host "       URL: $Url" -ForegroundColor Red
    throw "AtomCode was not installed."
}

# Sanity check: must not be an HTML page
$Header = [System.IO.File]::ReadAllBytes($TmpFile)[0..3]
if ([char]$Header[0] -eq '<') {
    Write-Host "Error: download looks like an HTML page, not a binary." -ForegroundColor Red
    Write-Host "       The release may not exist, or the URL is wrong." -ForegroundColor Red
    Write-Host "       URL: $Url" -ForegroundColor Red
    Remove-Item $TmpFile -Force -ErrorAction SilentlyContinue
    throw "AtomCode was not installed."
}

# The archive was checked as it was unpacked; this covers the uncompressed binary.
if ($PublishedDigest) {
    $ActualDigest = (Get-FileHash -Path $TmpFile -Algorithm SHA256).Hash
    if ($ActualDigest -ne $PublishedDigest) {
        Write-Host "Error: $BinName does not match its published sha256." -ForegroundColor Red
        Write-Host "       expected: $PublishedDigest" -ForegroundColor Red
        Write-Host "       got:      $ActualDigest" -ForegroundColor Red
        Write-Host "       The download is not the release; refusing to install." -ForegroundColor Red
        Remove-Item $TmpFile -Force -ErrorAction SilentlyContinue
        throw "AtomCode was not installed."
    }
} elseif ($script:DigestUnknown) {
    Write-Host "Error: could not fetch the published sha256 of ${Version}: $script:DigestUnknown" -ForegroundColor Red
    Write-Host "       The download cannot be verified; refusing to install. Try again in a moment." -ForegroundColor Red
    Remove-Item $TmpFile -Force -ErrorAction SilentlyContinue
    throw "AtomCode was not installed."
} else {
    Write-Warning "No published sha256 for $Version; the download could not be verified."
}

# --- install ---
# Move-Item -Force is unreliable on Windows PowerShell 5.1 when the destination
# already exists (see: fails with "Cannot create a file when that file already exists"). Do an explicit
# Remove-Item first, and surface a clear message if the old binary is locked
# (atomcode.exe still running in another terminal).
Write-Host "==> Installing to $Dest"
# Onto the target's drive before the old one goes: a copy that a full disk cuts short
# then leaves the installed program where it was.
$NewFile = Join-Path $Prefix ".atomcode.download"
try {
    Move-Item -Path $TmpFile -Destination $NewFile -Force
} catch {
    Remove-Item $NewFile, $TmpFile -Force -ErrorAction SilentlyContinue
    throw
}
if (Test-Path $Dest) {
    try {
        Remove-Item $Dest -Force -ErrorAction Stop
    } catch {
        Write-Host "Error: cannot replace existing $Dest" -ForegroundColor Red
        Write-Host "       It may be in use. Close any running atomcode.exe and re-run this installer." -ForegroundColor Red
        Write-Host "       $_" -ForegroundColor Red
        Remove-Item $NewFile -Force -ErrorAction SilentlyContinue
        throw "AtomCode was not installed."
    }
}
Move-Item -Path $NewFile -Destination $Dest

# --- add to PATH ---
$UserPath = Get-UserPath
# Compare COMPLETE, normalized PATH entries - never a substring of the raw string.
# A raw `-like "*$Prefix*"` false-positives when another entry merely CONTAINS the
# prefix (e.g. "...\AtomCodeBackup" for prefix "...\AtomCode"), silently skipping the
# real add so atomcode isn't on PATH in a new terminal. Split on ';', trim trailing
# '\' + whitespace, match case-insensitively (Windows paths are case-insensitive).
# Also avoids `-like` treating the prefix as a wildcard pattern (e.g. a literal '[').
$PrefixNorm = $Prefix.TrimEnd('\').Trim()
$InPath = $false
if ($UserPath) {
    foreach ($entry in ($UserPath -split ';')) {
        $entry = [Environment]::ExpandEnvironmentVariables($entry)
        if ($entry.TrimEnd('\').Trim() -ieq $PrefixNorm) { $InPath = $true; break }
    }
}
if (-not $InPath) {
    $NewPath = if ($UserPath) { "$Prefix;$UserPath" } else { $Prefix }
    Set-UserPath $NewPath
    # Also update current session so user can use it immediately
    $env:Path = "$Prefix;$env:Path"
    Write-Host ""
    Write-Host "Added $Prefix to user PATH." -ForegroundColor Green
    Write-Host "New terminal windows will pick it up automatically."
}

# --- done ---
Write-Host ""
Write-Host "Installed: $Dest" -ForegroundColor Green
try {
    & $Dest --version
} catch {
    # ignore
}

Write-Host ""
Write-Host "Run 'atomcode' to get started." -ForegroundColor Cyan

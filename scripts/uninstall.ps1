# AtomCode uninstaller - PowerShell
#
#   irm https://atomgit.com/atomgit_atomcode/atomcode/raw/main/uninstall.ps1 | iex
#
# Flags (pass via param):
#   -Yes              skip prompts; use defaults (G1=yes, G2=no, G3=yes)
#   -Purge            delete everything including %USERPROFILE%\.atomcode
#   -KeepData         only delete binary + PATH entry
#   -DryRun           print plan, do nothing
#   -PrintManifest    emit manifest used for parity tests, exit
param(
    [switch]$Yes,
    [switch]$Purge,
    [switch]$KeepData,
    [switch]$DryRun,
    [switch]$PrintManifest
)

# Takes $InstallDir out of the user PATH as it is stored under $Name. Through
# [Environment], entries such as %JAVA_HOME%\bin come back expanded and are kept that
# way for good.
function Remove-FromUserPath([string]$InstallDir, [string]$Name = "Environment") {
    $Key = [Microsoft.Win32.Registry]::CurrentUser.OpenSubKey($Name, $true)
    if (-not $Key) { return $false }
    try {
        if ($Key.GetValueNames() -notcontains "Path") { return $false }
        $Own = @($InstallDir, (Join-Path $env:LOCALAPPDATA "AtomCode")) |
            ForEach-Object { $_.TrimEnd('\').ToLower() }
        $Entries = [string]$Key.GetValue("Path", "", "DoNotExpandEnvironmentNames") -split ';'
        $Kept = @($Entries | Where-Object {
            $Own -notcontains [Environment]::ExpandEnvironmentVariables($_).Trim().TrimEnd('\').ToLower()
        })
        if ($Kept.Count -eq $Entries.Count) { return $false }
        $Key.SetValue("Path", ($Kept -join ';'), $Key.GetValueKind("Path"))
    } finally { $Key.Close() }
    # Setting any variable through .NET tells running programs that the environment
    # changed; removing one that never existed changes nothing else.
    [Environment]::SetEnvironmentVariable("AtomCodePathChanged", $null, "User")
    return $true
}

# In a function, and left with `return`: `irm ... | iex` runs this in the person's own
# PowerShell, where an `exit` would close their window with the message in it.
function Invoke-AtomCodeUninstall {
    $ErrorActionPreference = "Stop"
    $script:UninstallExit = 0

    $Group2Files = @("auth.toml","mcp_auth.toml","grape-auth.json","mcp.json","mcp_trust.json","project_trust.json","directory_trust.json","config.toml","ATOMCODE.md","auth/ssh-keys.json","auth/ssh-keys.lock")
    $Group3Files = @("history","input_history.txt","recent_dirs.txt","codingplan_sync.json","device_id")
    $Group3Dirs  = @("staged","telemetry","plugins","commands","skills")
    $Group3Prefixes = @("notice.")

    if ($PrintManifest) {
        Write-Output ("group2_files=" + ($Group2Files -join " "))
        Write-Output ("group3_files=" + ($Group3Files -join " "))
        Write-Output ("group3_dirs="  + ($Group3Dirs  -join " "))
        Write-Output ("group3_prefixes=" + ($Group3Prefixes -join " "))
        return
    }

    if ($Purge -and $KeepData) {
        Write-Host "-Purge conflicts with -KeepData" -ForegroundColor Red
        $script:UninstallExit = 2
        return
    }

    # locate install dir
    $InstallDir = if ($env:ATOMCODE_PREFIX) { $env:ATOMCODE_PREFIX } else { Join-Path $env:LOCALAPPDATA "AtomCode" }
    $Binary = Join-Path $InstallDir "atomcode.exe"

    $DataDir = if ($env:ATOMCODE_HOME) { $env:ATOMCODE_HOME } else { Join-Path $env:USERPROFILE ".atomcode" }
    # A folder named otherwise, chosen with ATOMCODE_HOME, may hold more than AtomCode's.
    $OwnDataDir = (Split-Path -Leaf $DataDir) -eq ".atomcode"

    # What the installer and the updater put beside the program, and nothing else: the
    # folder may be one that other programs are in too.
    $Leftovers = @()
    if (Test-Path $InstallDir) {
        $Leftovers = @(Get-ChildItem -LiteralPath $InstallDir -Force -File | Where-Object {
            @("atomcode.exe.bak",".atomcode.download",".atomcode.writable-probe") -contains $_.Name -or
            $_.Name -match '^\.atomcode\.rolling(-\d+)?$'
        } | ForEach-Object { $_.FullName })
    }

    # plan
    Write-Host "Will remove (Group 1):"
    if (Test-Path $Binary) { Write-Host "  $Binary" }
    foreach ($p in $Leftovers) { Write-Host "  $p" }

    if (-not $KeepData) {
        Write-Host ""
        Write-Host "Will consider (Group 2 - credentials):"
        foreach ($f in $Group2Files) { $p = Join-Path $DataDir $f; if (Test-Path $p) { Write-Host "  $p" } }
        Write-Host ""
        Write-Host "Will remove (Group 3 - state):"
        foreach ($f in $Group3Files) { $p = Join-Path $DataDir $f; if (Test-Path $p) { Write-Host "  $p" } }
        foreach ($d in $Group3Dirs)  { $p = Join-Path $DataDir $d; if (Test-Path $p) { Write-Host "  $p" } }
        foreach ($pre in $Group3Prefixes) {
            Get-ChildItem -Path $DataDir -Filter "$pre*" -ErrorAction SilentlyContinue |
                ForEach-Object { Write-Host "  $($_.FullName)" }
        }
        if ($Purge -and $OwnDataDir -and (Test-Path $DataDir)) {
            Write-Host ""
            Write-Host "Will remove everything else in $DataDir, conversations included"
        }
    }

    if ($DryRun) { return }

    # resolve decisions
    $DoG2 = $false; $DoG3 = $true
    if ($Purge)        { $DoG2 = $true;  $DoG3 = $true }
    elseif ($KeepData) { $DoG2 = $false; $DoG3 = $false }
    elseif (-not $Yes) {
        if (-not [Environment]::UserInteractive) {
            Write-Host "refusing to run interactively without an interactive session; pass -Yes / -Purge / -KeepData / -DryRun" -ForegroundColor Red
            $script:UninstallExit = 2
            return
        }
        $a = Read-Host "[Group 1] Remove binary and PATH edit? [Y/n]"
        if ($a -match '^(n|no)$') { Write-Host "aborted"; $script:UninstallExit = 1; return }
        $a = Read-Host "[Group 2] Remove credentials and global config? [y/N]"
        if ($a -match '^(y|yes)$') { $DoG2 = $true }
        $a = Read-Host "[Group 3] Remove local state and extensions? [Y/n]"
        if ($a -match '^(n|no)$') { $DoG3 = $false }
        $a = Read-Host "Continue? [y/N]"
        if (-not ($a -match '^(y|yes)$')) { Write-Host "aborted"; $script:UninstallExit = 1; return }
    }

    # execute (state -> credentials -> rc -> binary)
    if ($DoG3) {
        foreach ($f in $Group3Files) { Remove-Item -Force -ErrorAction SilentlyContinue (Join-Path $DataDir $f) }
        foreach ($d in $Group3Dirs)  { Remove-Tree (Join-Path $DataDir $d) }
        foreach ($pre in $Group3Prefixes) {
            Get-ChildItem -Path $DataDir -Filter "$pre*" -ErrorAction SilentlyContinue |
                ForEach-Object { Remove-Item -Force -ErrorAction SilentlyContinue $_.FullName }
        }
    }
    if ($DoG2) { foreach ($f in $Group2Files) { Remove-Item -Force -ErrorAction SilentlyContinue (Join-Path $DataDir $f) } }
    if ($Purge -and (Test-Path $DataDir)) {
        if ($OwnDataDir) {
            Get-ChildItem -LiteralPath $DataDir -Force | ForEach-Object { Remove-Tree $_.FullName }
        } else {
            Write-Host "kept what else is in $DataDir; remove it by hand if nothing of yours is there"
        }
    }
    Remove-EmptyFolder $DataDir

    # Windows User PATH cleanup
    if (Remove-FromUserPath $InstallDir) { Write-Host "removed $InstallDir from User PATH" }

    # binary + install dir
    try {
        foreach ($p in @($Leftovers) + $Binary) {
            if (Test-Path -LiteralPath $p) { Remove-Item -LiteralPath $p -Force }
        }
    } catch {
        Write-Host "could not remove $p - close any running atomcode.exe and re-run." -ForegroundColor Red
        $script:UninstallExit = 4
        return
    }
    Remove-EmptyFolder $InstallDir

    Write-Host "uninstall complete."
}

# A linked skill or plugin is a link here, and what it points to is not ours to delete:
# Windows PowerShell's own -Recurse may go through one.
function Remove-Tree([string]$Path) {
    $Item = Get-Item -LiteralPath $Path -Force -ErrorAction SilentlyContinue
    if (-not $Item) { return }
    try {
        if ($Item.PSIsContainer) {
            if (-not ($Item.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
                foreach ($Child in @(Get-ChildItem -LiteralPath $Path -Force)) { Remove-Tree $Child.FullName }
            }
            [IO.Directory]::Delete($Item.FullName)
        } else {
            # Git keeps its objects read-only.
            if ($Item.IsReadOnly) { $Item.IsReadOnly = $false }
            $Item.Delete()
        }
    } catch {
        Write-Host "could not remove $Path" -ForegroundColor Yellow
    }
}

# Remove-Item does not refuse a folder with something in it: it asks whether to delete
# that as well, and Enter means yes.
function Remove-EmptyFolder([string]$Folder) {
    if ((Test-Path -LiteralPath $Folder) -and -not (Get-ChildItem -LiteralPath $Folder -Force | Select-Object -First 1)) {
        Remove-Item -LiteralPath $Folder -Force -ErrorAction SilentlyContinue
    }
}

Invoke-AtomCodeUninstall
# Only a script that was started as a file has an exit code of its own to give.
if ($PSCommandPath) { exit $script:UninstallExit }

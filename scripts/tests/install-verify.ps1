# Exercise the published installer's download and verification, with no real network or install.
$ErrorActionPreference = 'Stop'
$Root = Split-Path (Split-Path $PSScriptRoot -Parent) -Parent
$Source = Get-Content (Join-Path $Root 'scripts/install.ps1') -Raw
$Start = $Source.IndexOf('# The sha256 the release publishes for this asset')
$End = $Source.IndexOf('# --- install ---')
if ($Start -lt 0 -or $End -le $Start) { throw 'Missing installer verification block' }
$Sandbox = Join-Path ([IO.Path]::GetTempPath()) ('atomcode-verify-' + [guid]::NewGuid().ToString('N'))
$OriginalAllow = $env:ATOMCODE_ALLOW_UNVERIFIED
$OriginalRoot = $env:SystemRoot
$OriginalTemp = $env:TEMP
$Version = 'v9.9.9'
$ArchTag = 'x64'
$BinName = "atomcode-$Version-windows-$ArchTag.exe"
$RepoBase = 'https://example.invalid/download'
$RepoLatestManifest = 'https://example.invalid/latest.json'
$Url = "$RepoBase/$Version/$BinName"
$Payload = 'test binary'

function Invoke-RestMethod {
    param($Uri, [switch]$UseBasicParsing, $TimeoutSec)
    $Calls.Add($Uri)
    if ($Uri -eq "$RepoBase/$Version/checksums-windows.txt") { return $Case.Windows }
    if ($Uri -eq "$RepoBase/$Version/checksums.txt") { return $Case.Legacy }
    if ($Uri -notin @("$RepoBase/$Version/latest.json", $RepoLatestManifest)) { throw "Unexpected URL $Uri" }
    if ($Case.Offline) { throw 'simulated network failure' }
    $Tag = if ($Case.Stale) { 'v1.0.0' } else { $Version }
    return @{ version=$Tag; binaries=@{ 'windows-x64'=$Case.Entry } }
}
function Start-Sleep { }
function Invoke-WebRequest {
    param($Uri, $OutFile, [switch]$UseBasicParsing)
    if ($Uri -eq "$Url.tar.gz") { throw 'archive unavailable' }
    if ($Uri -ne $Url) { throw "Unexpected URL $Uri" }
    [IO.File]::WriteAllText($OutFile, $Payload)
}

try {
    New-Item -ItemType Directory -Path $Sandbox | Out-Null
    $env:TEMP = $Sandbox
    $env:SystemRoot = $Sandbox # skip tar; install-archive.ps1 exercises the archive path
    $TmpFile = Join-Path $Sandbox 'payload.exe'
    [IO.File]::WriteAllText($TmpFile, $Payload)
    $Sha = (Get-FileHash $TmpFile -Algorithm SHA256).Hash.ToLower()
    $Bytes = (Get-Item $TmpFile).Length
    $Block = Join-Path $Sandbox 'check.ps1'
    [IO.File]::WriteAllText($Block, $Source.Substring($Start, $End - $Start) + "`nexit 0")
    $Good = "$Sha  $BinName"
    $Other = "$Sha  $BinName.tar.gz`r`n$Sha  atomcode-$Version-windows-arm64.exe"
    $Cases = @(
        @{ Name='manifest'; Entry=@{sha256=$Sha;size=$Bytes}; Requests=1 },
        @{ Name='digest only'; Entry=@{sha256=$Sha}; Requests=1 },
        @{ Name='digest mismatch'; Entry=@{sha256=('0' * 64)}; Requests=1; Fail=1; Allow='1' },
        @{ Name='size mismatch'; Entry=@{sha256=$Sha;size=999}; Requests=1; Fail=1; Allow='true' },
        @{ Name='bad size'; Entry=@{sha256=$Sha;size='oops'}; Requests=1; Fail=1 },
        @{ Name='bad digest'; Entry=@{sha256='oops'}; Requests=1; Fail=1 },
        @{ Name='windows fallback'; Entry=@{size=$Bytes}; Windows="$Other`r`n$Good"; Requests=3 },
        @{ Name='fallback size mismatch'; Entry=@{size=999}; Windows=$Good; Requests=3; Fail=1 },
        @{ Name='stale manifest'; Stale=1; Entry=@{sha256=('0' * 64)}; Windows=$Other; Legacy="$Sha *$BinName"; Requests=4 },
        @{ Name='no exact match'; Windows=$Other; Requests=4; Fail=1 },
        @{ Name='old opt-out'; Allow='1'; Requests=4 },
        @{ Name='manifest offline'; Offline=1; Windows=$Good; Requests=7 },
        @{ Name='unknown digest'; Offline=1; Allow='1'; Requests=8; Fail=1 }
    )
    foreach ($Case in $Cases) {
        $Calls = New-Object 'System.Collections.Generic.List[string]'
        $env:ATOMCODE_ALLOW_UNVERIFIED = $Case.Allow
        Remove-Item -LiteralPath $TmpFile -Force -ErrorAction SilentlyContinue
        & $Block
        if ($LASTEXITCODE -ne [int]$Case.Fail) { throw "$($Case.Name): unexpected exit $LASTEXITCODE" }
        if ($Calls.Count -ne $Case.Requests) { throw "$($Case.Name): unexpected requests $Calls" }
        if ((Test-Path -LiteralPath $TmpFile) -eq [bool]$Case.Fail) { throw "$($Case.Name): unexpected file state" }
    }
    Write-Host "$($Cases.Count) installer verification scenarios passed."
} finally {
    $env:ATOMCODE_ALLOW_UNVERIFIED = $OriginalAllow
    $env:TEMP = $OriginalTemp
    $env:SystemRoot = $OriginalRoot
    Remove-Item -LiteralPath $Sandbox -Recurse -Force -ErrorAction SilentlyContinue
}

# Run with: powershell -File scripts/tests/install-archive.ps1
# Execute the installer's download step with mocked HTTP; never install a binary.
$ErrorActionPreference = 'Stop'
$Root = Split-Path (Split-Path $PSScriptRoot -Parent) -Parent
$Source = Get-Content (Join-Path $Root 'scripts/install.ps1') -Raw
$Start = $Source.IndexOf('# The sha256 the release publishes for this asset')
$Download = [scriptblock]::Create($Source.Substring($Start, $Source.IndexOf('# Sanity check: must not be an HTML page') - $Start))
$Tar = Join-Path $env:SystemRoot 'System32\tar.exe'
$OriginalTemp = $env:TEMP
$Sandbox = Join-Path $OriginalTemp ('atomcode-test-' + [guid]::NewGuid().ToString('N'))

function Invoke-RestMethod {
    param($Uri, [switch]$UseBasicParsing, $TimeoutSec)
    if ($script:Digest) {
        return [pscustomobject]@{ version = 'v9.9.9'; binaries = [pscustomobject]@{ 'windows-x64' = [pscustomobject]@{ sha256 = $script:Digest } } }
    }
    throw 'mock manifest failure'
}
function Invoke-WebRequest {
    param($Uri, $OutFile, [switch]$UseBasicParsing)
    $script:Requests.Add(($Uri -split '/')[-1])
    $Served = if ($Uri -like '*.tar.gz') { $script:Archive } else { $script:Binary }
    if (-not $Served) { throw 'mock 404' }
    Copy-Item $Served $OutFile -Force
}
function Start-Sleep { }
function New-Archive($Name, $Text) {
    $Dir = Join-Path $Sandbox ([guid]::NewGuid().ToString('N'))
    New-Item -ItemType Directory $Dir | Out-Null
    [IO.File]::WriteAllText((Join-Path $Dir $Name), $Text)
    & $Tar -czf "$Dir.tar.gz" -C $Dir $Name
    return "$Dir.tar.gz"
}
try {
    New-Item -ItemType Directory (Join-Path $Sandbox 'temp') -Force | Out-Null
    $env:TEMP = Join-Path $Sandbox 'temp'
    $Binary = Join-Path $Sandbox 'binary'
    [IO.File]::WriteAllText($Binary, 'the binary')
    $Sha = (Get-FileHash $Binary -Algorithm SHA256).Hash.ToLower()
    $Html = Join-Path $Sandbox 'html'
    [IO.File]::WriteAllText($Html, '<html>not found</html>')
    $BinName = 'atomcode-v9.9.9-windows-x64.exe'
    $Both = "$BinName.tar.gz,$BinName"
    $Cases = @(
        @{ Name='archive used'; Archive=(New-Archive 'atomcode.exe' 'the binary'); Digest=$Sha; Requests="$BinName.tar.gz" },
        @{ Name='release-named member'; Archive=(New-Archive $BinName 'the binary'); Digest=$Sha; Requests="$BinName.tar.gz" },
        @{ Name='archive missing'; Digest=$Sha; Requests=$Both },
        @{ Name='html page'; Archive=$Html; Digest=$Sha; Requests=$Both },
        @{ Name='other content'; Archive=(New-Archive 'atomcode.exe' 'other'); Digest=$Sha; Requests=$Both },
        @{ Name='no digest'; Archive=(New-Archive 'atomcode.exe' 'the binary'); Requests=$BinName }
    )
    foreach ($Case in $Cases) {
        $script:Requests = New-Object 'System.Collections.Generic.List[string]'
        $script:Archive = $Case.Archive
        $script:Digest = $Case.Digest
        $RepoBase = 'https://example.invalid/download'
        $RepoLatestManifest = 'https://example.invalid/latest.json'
        $Version = 'v9.9.9'
        $ArchTag = 'x64'
        $Url = "$RepoBase/$Version/$BinName"
        $TmpFile = Join-Path $env:TEMP 'atomcode-download.exe'
        & $Download
        if (($script:Requests -join ',') -ne $Case.Requests) { throw "$($Case.Name): requested $($script:Requests -join ',')" }
        # A manifest nobody could read is not a release without one.
        if ([bool]$script:DigestUnknown -ne (-not $Case.Digest)) { throw "$($Case.Name): unread manifest not reported" }
        if ([IO.File]::ReadAllText($TmpFile) -ne 'the binary') { throw "$($Case.Name): wrong file" }
        Remove-Item $TmpFile
        if (@(Get-ChildItem $env:TEMP).Count -ne 0) { throw "$($Case.Name): left files behind" }
    }
    Write-Host "$($Cases.Count) installer archive scenarios passed."
} finally {
    $env:TEMP = $OriginalTemp
    Remove-Item $Sandbox -Recurse -Force -ErrorAction SilentlyContinue
}

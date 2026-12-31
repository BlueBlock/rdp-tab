param(
    [Parameter(Mandatory = $true)]
    [string]$Version,
    [Parameter(Mandatory = $true)]
    [string]$BinaryPath,
    [string]$ShimPath = "",
    [string]$OutDir = "dist",
    [switch]$SkipDefenderScan
)

$ErrorActionPreference = 'Stop'

$repoRoot = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
$resolvedBin = (Resolve-Path $BinaryPath).Path
if (-not (Test-Path $resolvedBin)) {
    throw "Release binary not found: $BinaryPath"
}

if ([string]::IsNullOrWhiteSpace($ShimPath)) {
    $binDir = Split-Path -Parent $resolvedBin
    $candCom = Join-Path $binDir 'rdptab.com'
    $candExe = Join-Path $binDir 'rdptab-shim.exe'
    if (Test-Path $candCom) {
        $ShimPath = $candCom
    } elseif (Test-Path $candExe) {
        $ShimPath = $candExe
    } else {
        throw "Console shim binary not found next to $resolvedBin (expected rdptab-shim.exe or rdptab.com). Build with: cargo build --bin rdptab --bin rdptab-shim"
    }
}
$resolvedShim = (Resolve-Path $ShimPath).Path
$assetsDir = (Resolve-Path (Join-Path $PSScriptRoot 'assets')).Path
$icoPath = Join-Path $assetsDir 'rdptab.ico'
if (-not (Test-Path $icoPath)) {
    throw "Icon asset missing: $icoPath"
}

$cleanVersion = $Version.TrimStart('v')
if ($cleanVersion -notmatch '^[0-9]+\.[0-9]+\.[0-9]+([.-][0-9A-Za-z.-]+)?$') {
    throw "Version '$Version' must be SemVer starting with Major.Minor.Patch (e.g. 0.1.0 or 0.1.0-rc.1)"
}
if ($cleanVersion -match '^(\d+\.\d+\.\d+)') {
    $msiVersion = $Matches[1]
} else {
    throw "Version '$Version' must start with Major.Minor.Patch (e.g. 0.1.0)"
}

$outFull = if ([System.IO.Path]::IsPathRooted($OutDir)) { $OutDir } else { Join-Path $repoRoot $OutDir }
New-Item -ItemType Directory -Force -Path $outFull | Out-Null

# 1. Portable ZIP package
$stageDir = Join-Path $outFull "stage-windows-x86_64"
if (Test-Path $stageDir) { Remove-Item -Recurse -Force $stageDir }
New-Item -ItemType Directory -Force -Path $stageDir | Out-Null

Copy-Item -Path $resolvedBin -Destination (Join-Path $stageDir 'rdptab.exe')
Copy-Item -Path $resolvedShim -Destination (Join-Path $stageDir 'rdptab.com')
Copy-Item -Path $icoPath -Destination (Join-Path $stageDir 'rdptab.ico')
foreach ($doc in @('README.md', 'SECURITY.md', 'LICENSE-MIT', 'LICENSE-APACHE')) {
    Copy-Item -Path (Join-Path $repoRoot $doc) -Destination (Join-Path $stageDir $doc)
}

$zipPath = Join-Path $outFull "rdptab-v$cleanVersion-windows-x86_64.zip"
if (Test-Path $zipPath) { Remove-Item -Force $zipPath }
Compress-Archive -Path (Join-Path $stageDir '*') -DestinationPath $zipPath -CompressionLevel Optimal
Remove-Item -Recurse -Force $stageDir

# 2. Windows MSI installer via WiX CLI
$msiPath = Join-Path $outFull "rdptab-v$cleanVersion-windows-x86_64.msi"
if (Test-Path $msiPath) { Remove-Item -Force $msiPath }
$wxsPath = Join-Path $PSScriptRoot 'wix\rdptab.wxs'

$wixCmd = Get-Command wix -ErrorAction SilentlyContinue
if (-not $wixCmd) {
    throw "WiX CLI (`wix`) not found on PATH. Install via: dotnet tool install --global wix --version 7.0.0"
}

& $wixCmd.Source build `
    -arch x64 `
    -pdbtype none `
    -d "Version=$msiVersion" `
    -d "BinaryPath=$resolvedBin" `
    -d "ShimPath=$resolvedShim" `
    -d "AssetsDir=$assetsDir" `
    -d "RepoRoot=$repoRoot" `
    -o $msiPath `
    $wxsPath
if ($LASTEXITCODE -ne 0) {
    throw "wix build failed with exit code $LASTEXITCODE"
}

Write-Output "Validating MSI Windows Installer ICE rules..."
& $wixCmd.Source msi validate $msiPath
if ($LASTEXITCODE -ne 0) {
    throw "wix msi validate failed with exit code $LASTEXITCODE"
}

# 3. Local Windows Defender archive scan (supply-chain malware hygiene gate)
if (-not $SkipDefenderScan) {
    $mpCmd = Join-Path $env:ProgramFiles 'Windows Defender\MpCmdRun.exe'
    $defenderSvc = Get-Service -Name WinDefend -ErrorAction SilentlyContinue
    if (-not (Test-Path $mpCmd)) {
        Write-Warning "MpCmdRun.exe not present on this host; skipping Defender archive scan."
    } elseif ($env:CI -eq 'true' -and (-not $defenderSvc -or $defenderSvc.Status -ne 'Running')) {
        Write-Warning "WinDefend service is not running on this CI runner; skipping Defender archive scan."
    } else {
        foreach ($artifact in @($zipPath, $msiPath)) {
            Write-Output "Scanning $(Split-Path -Leaf $artifact) with Windows Defender..."
            & $mpCmd -Scan -ScanType 3 -File $artifact -DisableRemediation
            if ($LASTEXITCODE -ne 0) {
                throw "Windows Defender scan flagged or failed on $artifact (exit $LASTEXITCODE)"
            }
        }
    }
}

# 4. SHA-256 checksums for local verification
$sumLines = foreach ($artifact in @($zipPath, $msiPath)) {
    $hash = (Get-FileHash -Algorithm SHA256 -Path $artifact).Hash.ToLowerInvariant()
    "$hash  $(Split-Path -Leaf $artifact)"
}
Set-Content -Path (Join-Path $outFull 'SHA256SUMS.windows.txt') -Value $sumLines -Encoding UTF8

Write-Output "Packaged Windows artifacts:"
Write-Output "  ZIP: $zipPath"
Write-Output "  MSI: $msiPath"

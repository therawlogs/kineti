# Standalone installer for Kineti on Windows x64 (upcoming v1.4.0+ release archives).
# Usage:
#   pwsh -ExecutionPolicy Bypass -File .\scripts\install.ps1
#   $env:KINETI_VERSION = "1.4.0"; .\scripts\install.ps1
#
# Verifies TLS 1.2+, x64 architecture, SHA-256 against SHA256SUMS.txt, and
# rejects reparse points before installing kineti.exe to %LOCALAPPDATA%\Kineti\bin.

$ErrorActionPreference = "Stop"

$Repo = "therawlogs/kineti"
# Windows release zips begin with v1.4.0 (published v1.3.0 covers Linux/macOS only).
$Version = if ($env:KINETI_VERSION) { $env:KINETI_VERSION.TrimStart('v') } else { "1.4.0" }
$InstallDir = if ($env:KINETI_INSTALL_DIR) { $env:KINETI_INSTALL_DIR } else { Join-Path $env:LOCALAPPDATA "Kineti\bin" }

if ($env:OS -ne "Windows_NT") {
    throw "scripts/install.ps1 is for Windows only. Use scripts/install.sh on Linux or macOS."
}

$Arch = [System.Runtime.InteropServices.RuntimeInformation]::OSArchitecture.ToString()
if ($Arch -ne "X64") {
    throw "Unsupported Windows architecture: $Arch (Kineti native Windows builds target x64)."
}

[Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12 -bor [Net.SecurityProtocolType]::Tls13

$Tag = "v$Version"
$Archive = "kineti-$Tag-windows-x64.zip"
$BaseUrl = "https://github.com/$Repo/releases/download/$Tag"
$TmpDir = Join-Path ([System.IO.Path]::GetTempPath()) ("kineti-install-" + [guid]::NewGuid().ToString("N"))

New-Item -ItemType Directory -Path $TmpDir | Out-Null
try {
    $ArchivePath = Join-Path $TmpDir $Archive
    $SumsPath = Join-Path $TmpDir "SHA256SUMS.txt"

    Write-Host "Downloading Kineti $Tag (windows-x64)..."
    Invoke-WebRequest -Uri "$BaseUrl/$Archive" -OutFile $ArchivePath -UseBasicParsing
    Invoke-WebRequest -Uri "$BaseUrl/SHA256SUMS.txt" -OutFile $SumsPath -UseBasicParsing

    $ExpectedSha = $null
    foreach ($Line in Get-Content -Path $SumsPath) {
        $Parts = ($Line.Trim() -split '\s+')
        if ($Parts.Length -ge 2) {
            $FileName = $Parts[1].TrimStart('.').TrimStart('/').TrimStart('\')
            if ($FileName -eq $Archive) {
                $ExpectedSha = $Parts[0].ToLowerInvariant()
                break
            }
        }
    }
    if (-not $ExpectedSha -or $ExpectedSha -notmatch '^[a-f0-9]{64}$') {
        throw "Could not find valid SHA-256 entry for $Archive in $BaseUrl/SHA256SUMS.txt"
    }

    $ActualSha = (Get-FileHash -Path $ArchivePath -Algorithm SHA256).Hash.ToLowerInvariant()
    if ($ActualSha -ne $ExpectedSha) {
        throw "SHA-256 mismatch for ${Archive}: expected $ExpectedSha, got $ActualSha"
    }

    $ExtractDir = Join-Path $TmpDir "extracted"
    Expand-Archive -Path $ArchivePath -DestinationPath $ExtractDir -Force

    $ExtractedBin = Join-Path $ExtractDir "kineti.exe"
    if (-not (Test-Path -LiteralPath $ExtractedBin -PathType Leaf)) {
        throw "Archive $Archive did not contain expected kineti.exe"
    }
    $Item = Get-Item -LiteralPath $ExtractedBin -Force
    if (($Item.Attributes -band [System.IO.FileAttributes]::ReparsePoint) -ne 0) {
        throw "Refusing reparse point inside extracted archive: $ExtractedBin"
    }

    if (-not (Test-Path -LiteralPath $InstallDir)) {
        New-Item -ItemType Directory -Path $InstallDir -Force | Out-Null
    }
    $DestDirItem = Get-Item -LiteralPath $InstallDir -Force
    if (($DestDirItem.Attributes -band [System.IO.FileAttributes]::ReparsePoint) -ne 0) {
        throw "Refusing reparse-point install directory: $InstallDir"
    }
    $DestBin = Join-Path $InstallDir "kineti.exe"
    if (Test-Path -LiteralPath $DestBin) {
        $DestItem = Get-Item -LiteralPath $DestBin -Force
        if (($DestItem.Attributes -band [System.IO.FileAttributes]::ReparsePoint) -ne 0) {
            throw "Refusing reparse-point destination: $DestBin"
        }
    }

    Copy-Item -LiteralPath $ExtractedBin -Destination $DestBin -Force
    Write-Host "Installed kineti $Tag to $DestBin"
    & $DestBin --version

    $UserPath = [Environment]::GetEnvironmentVariable("Path", "User")
    $InPath = ($env:Path -split ';') | Where-Object { $_.TrimEnd('\') -ieq $InstallDir.TrimEnd('\') }
    if (-not $InPath) {
        Write-Host "Add $InstallDir to your PATH:"
        Write-Host "  [Environment]::SetEnvironmentVariable('Path', `"$UserPath;$InstallDir`", 'User')"
    }
}
finally {
    if (Test-Path -LiteralPath $TmpDir) {
        Remove-Item -LiteralPath $TmpDir -Recurse -Force -ErrorAction SilentlyContinue
    }
}

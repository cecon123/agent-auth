param(
    [switch]$Symlinks,
    [string]$Version = $env:AGENT_AUTH_VERSION,
    [string]$InstallDir = $(if ($env:AGENT_AUTH_INSTALL_DIR) { $env:AGENT_AUTH_INSTALL_DIR } else { Join-Path $env:LOCALAPPDATA "agent-auth\bin" })
)

$ErrorActionPreference = "Stop"
$Repo = "cecon123/agent-auth"
$Asset = "agent-auth-windows-x86_64.exe"

if ($env:AGENT_AUTH_SYMLINKS -eq "1") {
    $Symlinks = $true
}

if ($Version) {
    if (-not $Version.StartsWith("v")) { $Version = "v$Version" }
    $BaseUrl = "https://github.com/$Repo/releases/download/$Version"
} else {
    $BaseUrl = "https://github.com/$Repo/releases/latest/download"
}

$TmpDir = Join-Path ([System.IO.Path]::GetTempPath()) ("agent-auth-install-" + [guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Path $TmpDir -Force | Out-Null

try {
    $BinTmp = Join-Path $TmpDir $Asset
    $ChecksumTmp = Join-Path $TmpDir "checksums.txt"

    Write-Host "Downloading $Asset from $BaseUrl..."
    Invoke-WebRequest -Uri "$BaseUrl/$Asset" -OutFile $BinTmp -UseBasicParsing
    Invoke-WebRequest -Uri "$BaseUrl/checksums.txt" -OutFile $ChecksumTmp -UseBasicParsing

    $Expected = $null
    foreach ($line in Get-Content $ChecksumTmp) {
        $parts = ($line.Trim() -split '\s+')
        if ($parts.Length -ge 2) {
            $name = $parts[1].TrimStart('*')
            if ($name -eq $Asset) {
                $Expected = $parts[0].ToLowerInvariant()
                break
            }
        }
    }
    if (-not $Expected) {
        throw "Checksum for $Asset not found in checksums.txt"
    }

    $Actual = (Get-FileHash -Path $BinTmp -Algorithm SHA256).Hash.ToLowerInvariant()
    if ($Actual -ne $Expected) {
        throw "SHA-256 mismatch! Expected $Expected, got $Actual"
    }

    New-Item -ItemType Directory -Path $InstallDir -Force | Out-Null
    $Dest = Join-Path $InstallDir "agent-auth.exe"
    $Old = Join-Path $InstallDir "agent-auth.exe.old"
    if (Test-Path $Old) { Remove-Item $Old -Force -ErrorAction SilentlyContinue }
    if (Test-Path $Dest) { Move-Item -Path $Dest -Destination $Old -Force }
    Move-Item -Path $BinTmp -Destination $Dest -Force
    Write-Host "Installed agent-auth to $Dest"

    if ($Symlinks) {
        foreach ($alias in @("agy-auth.exe", "codex-auth.exe")) {
            $LinkPath = Join-Path $InstallDir $alias
            try {
                New-Item -ItemType SymbolicLink -Path $LinkPath -Target $Dest -Force | Out-Null
            } catch {
                Copy-Item -Path $Dest -Destination $LinkPath -Force
            }
        }
        Write-Host "Created agy-auth.exe and codex-auth.exe in $InstallDir"
    }

    $UserPath = [Environment]::GetEnvironmentVariable("Path", "User")
    $PathParts = if ($UserPath) { $UserPath -split ';' } else { @() }
    if ($PathParts -notcontains $InstallDir) {
        $NewPath = if ($UserPath) { "$UserPath;$InstallDir" } else { $InstallDir }
        [Environment]::SetEnvironmentVariable("Path", $NewPath, "User")
        $env:Path = "$env:Path;$InstallDir"
        Write-Host "Added $InstallDir to your User PATH (open a new terminal if needed)."
    }

    Write-Host "Done! Run 'agent-auth --help' to get started."
} finally {
    Remove-Item -Path $TmpDir -Recurse -Force -ErrorAction SilentlyContinue
}

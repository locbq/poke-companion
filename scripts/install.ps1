# One-line installer for Poke Companion on Windows (x64).
# Usage: irm https://raw.githubusercontent.com/locbq/poke-companion/master/scripts/install.ps1 | iex
$ErrorActionPreference = "Stop"

$Repo = if ($env:POKE_REPO) { $env:POKE_REPO } else { "locbq/poke-companion" }
$InstallDir = if ($env:POKE_INSTALL_DIR) { $env:POKE_INSTALL_DIR } else { Join-Path $env:LOCALAPPDATA "Programs\PokeCompanion" }

if ($env:POKE_TAG) {
    $Tag = $env:POKE_TAG
} else {
    Write-Host "==> Finding latest Poke Companion release from github.com/$Repo..." -ForegroundColor Cyan
    $Release = Invoke-RestMethod -Uri "https://api.github.com/repos/$Repo/releases/latest" -Headers @{ "User-Agent" = "poke-companion-installer" }
    $Tag = $Release.tag_name
}
if (-not $Tag) {
    throw "Could not determine the latest release tag. Download manually at https://github.com/$Repo/releases"
}

$AssetName = "PokeCompanion-$Tag-windows-x64.zip"
$BaseUrl = if ($env:POKE_DOWNLOAD_BASE_URL) { $env:POKE_DOWNLOAD_BASE_URL.TrimEnd("/") } else { "https://github.com/$Repo/releases/download/$Tag" }
$DownloadUrl = "$BaseUrl/$AssetName"
$ChecksumsUrl = "$BaseUrl/SHA256SUMS.txt"

$InstallParent = Split-Path -Path $InstallDir -Parent
New-Item -ItemType Directory -Path $InstallParent -Force | Out-Null

# Stage on the same installation volume so directory swap & rollback are fast and atomic.
$RunId = [System.Guid]::NewGuid().ToString("N")
$WorkDir = Join-Path $InstallParent (".poke-install-" + $RunId)
$StageDir = Join-Path $WorkDir "stage"
$BackupDir = Join-Path $WorkDir "prev"
New-Item -ItemType Directory -Path $StageDir -Force | Out-Null

$Swapped = $false

try {
    $ZipPath = Join-Path $WorkDir $AssetName
    $SumsPath = Join-Path $WorkDir "SHA256SUMS.txt"

    Write-Host "==> Downloading $AssetName and SHA256SUMS.txt ($Tag)..." -ForegroundColor Cyan
    Invoke-WebRequest -Uri $DownloadUrl -OutFile $ZipPath -UseBasicParsing
    Invoke-WebRequest -Uri $ChecksumsUrl -OutFile $SumsPath -UseBasicParsing

    # Require exactly one checksum entry matching $AssetName before extraction.
    $MatchesFound = @()
    foreach ($RawLine in Get-Content -Path $SumsPath) {
        $Line = $RawLine.Trim()
        if (-not $Line) { continue }
        if ($Line -match '^([0-9a-fA-F]{64})\s+\*?(.+)$') {
            if ($Matches[2].Trim() -eq $AssetName) {
                $MatchesFound += $Matches[1].ToLowerInvariant()
            }
        }
    }
    if ($MatchesFound.Count -ne 1) {
        throw "Checksum verification failed: expected exactly 1 entry for '$AssetName' in SHA256SUMS.txt, found $($MatchesFound.Count)."
    }

    $ExpectedHash = $MatchesFound[0]
    $ActualHash = (Get-FileHash -Path $ZipPath -Algorithm SHA256).Hash.ToLowerInvariant()
    if ($ActualHash -ne $ExpectedHash) {
        throw "SHA-256 mismatch for $AssetName! Expected $ExpectedHash, got $ActualHash."
    }
    Write-Host "==> Verified SHA-256 checksum for $AssetName." -ForegroundColor Green

    Write-Host "==> Extracting and validating staged binaries..." -ForegroundColor Cyan
    Expand-Archive -Path $ZipPath -DestinationPath $StageDir -Force

    foreach ($ReqExe in @("poke.exe", "poke-gui.exe")) {
        $ExePath = Join-Path $StageDir $ReqExe
        if (-not (Test-Path -Path $ExePath -PathType Leaf)) {
            throw "Staged archive is missing expected executable: $ReqExe"
        }
    }

    Write-Host "==> Installing to $InstallDir (with rollback protection)..." -ForegroundColor Cyan
    if (Test-Path -Path $InstallDir) {
        Move-Item -Path $InstallDir -Destination $BackupDir
    }

    if ($env:POKE_TEST_FAIL_AFTER_BACKUP -eq "1") {
        throw "Simulated interruption during replacement."
    }

    Move-Item -Path $StageDir -Destination $InstallDir
    foreach ($ReqExe in @("poke.exe", "poke-gui.exe")) {
        if (-not (Test-Path -Path (Join-Path $InstallDir $ReqExe) -PathType Leaf)) {
            throw "Post-swap verification failed for $ReqExe"
        }
    }
    $Swapped = $true

    if ($env:POKE_SKIP_SHELL_INTEGRATION -ne "1") {
        # Update User PATH and Start Menu shortcut only AFTER the swap succeeds.
        $UserPath = [Environment]::GetEnvironmentVariable("Path", "User")
        if (-not $UserPath) { $UserPath = "" }
        $Parts = $UserPath -split ";" | Where-Object { $_ -ne "" }
        if ($Parts -notcontains $InstallDir) {
            $NewPath = ($Parts + $InstallDir) -join ";"
            [Environment]::SetEnvironmentVariable("Path", $NewPath, "User")
            $env:Path = "$env:Path;$InstallDir"
            Write-Host "==> Added $InstallDir to your User PATH." -ForegroundColor Green
        }

        $StartMenu = Join-Path $env:APPDATA "Microsoft\Windows\Start Menu\Programs"
        $ShortcutPath = Join-Path $StartMenu "Poke Companion.lnk"
        $Shell = New-Object -ComObject WScript.Shell
        $Shortcut = $Shell.CreateShortcut($ShortcutPath)
        $Shortcut.TargetPath = Join-Path $InstallDir "poke-gui.exe"
        $Shortcut.WorkingDirectory = $InstallDir
        $Shortcut.Description = "Poke Companion — Floating Pokemon AI Companion"
        $Shortcut.Save()
    }

    Write-Host ""
    Write-Host "Installed Poke Companion $Tag!" -ForegroundColor Green
    Write-Host "  GUI : $InstallDir\poke-gui.exe (also in Start Menu: 'Poke Companion')"
    Write-Host "  CLI : $InstallDir\poke.exe"
    Write-Host ""
    Write-Host "Launch now from Start Menu ('Poke Companion') or run 'poke' in a new terminal." -ForegroundColor Yellow
} catch {
    if (-not $Swapped -and (Test-Path -Path $BackupDir)) {
        Write-Warning "Installation failed; restoring previous installation at $InstallDir..."
        if (Test-Path -Path $InstallDir) {
            Remove-Item -Path $InstallDir -Recurse -Force -ErrorAction SilentlyContinue
        }
        Move-Item -Path $BackupDir -Destination $InstallDir -ErrorAction SilentlyContinue
    }
    throw
} finally {
    Remove-Item -Path $WorkDir -Recurse -Force -ErrorAction SilentlyContinue
}

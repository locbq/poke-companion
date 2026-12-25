# One-line installer for Poke Companion on Windows (x64).
# Usage: irm https://raw.githubusercontent.com/locbq/poke-companion/master/scripts/install.ps1 | iex
$ErrorActionPreference = "Stop"

$Repo = if ($env:POKE_REPO) { $env:POKE_REPO } else { "locbq/poke-companion" }
$InstallDir = Join-Path $env:LOCALAPPDATA "Programs\PokeCompanion"

Write-Host "==> Finding latest Poke Companion release from github.com/$Repo..." -ForegroundColor Cyan
$Release = Invoke-RestMethod -Uri "https://api.github.com/repos/$Repo/releases/latest" -Headers @{ "User-Agent" = "poke-companion-installer" }
$Tag = $Release.tag_name
if (-not $Tag) {
    throw "Could not determine the latest release tag. Download manually at https://github.com/$Repo/releases"
}

$AssetName = "PokeCompanion-$Tag-windows-x64.zip"
$DownloadUrl = "https://github.com/$Repo/releases/download/$Tag/$AssetName"
$TempDir = Join-Path ([System.IO.Path]::GetTempPath()) ("poke-install-" + [System.Guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Path $TempDir -Force | Out-Null

try {
    $ZipPath = Join-Path $TempDir $AssetName
    Write-Host "==> Downloading $AssetName ($Tag)..." -ForegroundColor Cyan
    Invoke-WebRequest -Uri $DownloadUrl -OutFile $ZipPath -UseBasicParsing

    Write-Host "==> Extracting to $InstallDir..." -ForegroundColor Cyan
    New-Item -ItemType Directory -Path $InstallDir -Force | Out-Null
    Expand-Archive -Path $ZipPath -DestinationPath $InstallDir -Force

    # Add install directory to user PATH if not already present
    $UserPath = [Environment]::GetEnvironmentVariable("Path", "User")
    if (-not $UserPath) { $UserPath = "" }
    $Parts = $UserPath -split ";" | Where-Object { $_ -ne "" }
    if ($Parts -notcontains $InstallDir) {
        $NewPath = ($Parts + $InstallDir) -join ";"
        [Environment]::SetEnvironmentVariable("Path", $NewPath, "User")
        $env:Path = "$env:Path;$InstallDir"
        Write-Host "==> Added $InstallDir to your User PATH." -ForegroundColor Green
    }

    # Create a Start Menu shortcut for non-developer 1-click launching
    $StartMenu = Join-Path $env:APPDATA "Microsoft\Windows\Start Menu\Programs"
    $ShortcutPath = Join-Path $StartMenu "Poke Companion.lnk"
    $Shell = New-Object -ComObject WScript.Shell
    $Shortcut = $Shell.CreateShortcut($ShortcutPath)
    $Shortcut.TargetPath = Join-Path $InstallDir "poke-gui.exe"
    $Shortcut.WorkingDirectory = $InstallDir
    $Shortcut.Description = "Poke Companion — Floating Pokemon AI Companion"
    $Shortcut.Save()

    Write-Host ""
    Write-Host "Installed Poke Companion $Tag!" -ForegroundColor Green
    Write-Host "  GUI : $InstallDir\poke-gui.exe (also in Start Menu: 'Poke Companion')"
    Write-Host "  CLI : $InstallDir\poke.exe"
    Write-Host ""
    Write-Host "Launch now from Start Menu ('Poke Companion') or run 'poke' in a new terminal." -ForegroundColor Yellow
} finally {
    Remove-Item -Path $TempDir -Recurse -Force -ErrorAction SilentlyContinue
}

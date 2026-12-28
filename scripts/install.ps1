# One-line installer for Poke Companion on Windows (x64).
# Usage: irm https://raw.githubusercontent.com/locbq/poke-companion/master/scripts/install.ps1 | iex
$ErrorActionPreference = "Stop"
$ProgressPreference = "SilentlyContinue"
# Opt into TLS 1.2 for Windows PowerShell 5.1 (GitHub rejects TLS 1.0/1.1).
[Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12

function Get-RunningPokeProcesses {
    param([Parameter(Mandatory = $true)][string]$TargetDir)
    $NormalizedDir = [System.IO.Path]::GetFullPath($TargetDir).TrimEnd('\', '/') + '\'
    return @(Get-Process -Name "poke-gui", "poke" -ErrorAction SilentlyContinue | Where-Object {
        $ProcPath = $null
        try {
            $ProcPath = $_.Path
        } catch {
            $ProcPath = $null
        }
        if ($ProcPath) {
            $ProcPath.StartsWith($NormalizedDir, [System.StringComparison]::OrdinalIgnoreCase)
        } else {
            # If .Path is inaccessible (e.g. 32-bit PowerShell inspecting a 64-bit process),
            # conservatively assume the running process may belong to this installation.
            $true
        }
    })
}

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
$RollbackFailed = $false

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
        $RunningProcs = @(Get-RunningPokeProcesses -TargetDir $InstallDir)
        if ($RunningProcs.Count -gt 0) {
            Write-Host "==> Stopping running Poke Companion before upgrade..." -ForegroundColor Cyan
            $InstalledPoke = Join-Path $InstallDir "poke.exe"
            if (Test-Path -Path $InstalledPoke -PathType Leaf) {
                $PrevErrorAction = $ErrorActionPreference
                try {
                    $ErrorActionPreference = "SilentlyContinue"
                    & $InstalledPoke pet --stop 2>$null | Out-Null
                } catch {
                    # Best-effort graceful stop; ignore if the prior binary cannot be executed.
                } finally {
                    $ErrorActionPreference = $PrevErrorAction
                }
            }

            $StopDeadline = [DateTime]::UtcNow.AddSeconds(3)
            while ([DateTime]::UtcNow -lt $StopDeadline) {
                if (@(Get-RunningPokeProcesses -TargetDir $InstallDir).Count -eq 0) {
                    break
                }
                Start-Sleep -Milliseconds 150
            }

            if (@(Get-RunningPokeProcesses -TargetDir $InstallDir).Count -gt 0) {
                Write-Warning "Poke Companion still appears to be running under $InstallDir. Close any active Poke Companion windows or CLI sessions if file replacement fails."
            }
        }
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
        # Read/write HKCU\Environment directly via .NET Registry APIs so REG_EXPAND_SZ
        # entries (e.g. %USERPROFILE%\...) are preserved verbatim and never flattened to REG_SZ.
        $PathUpdated = $false
        $EnvKey = [Microsoft.Win32.Registry]::CurrentUser.OpenSubKey("Environment", $true)
        if ($null -eq $EnvKey) {
            $EnvKey = [Microsoft.Win32.Registry]::CurrentUser.CreateSubKey("Environment")
        }
        try {
            $ValueNames = @($EnvKey.GetValueNames())
            $HasPath = $ValueNames -contains "Path"
            $PathValueName = "Path"
            $PathKind = [Microsoft.Win32.RegistryValueKind]::ExpandString
            $RawUserPath = ""
            if ($HasPath) {
                $MatchedName = $ValueNames | Where-Object {
                    [string]::Equals($_, "Path", [System.StringComparison]::OrdinalIgnoreCase)
                } | Select-Object -First 1
                if ($MatchedName) {
                    $PathValueName = $MatchedName
                }
                $ExistingKind = $EnvKey.GetValueKind($PathValueName)
                if ($ExistingKind -eq [Microsoft.Win32.RegistryValueKind]::String -or
                    $ExistingKind -eq [Microsoft.Win32.RegistryValueKind]::ExpandString) {
                    $PathKind = $ExistingKind
                }
                $RawVal = $EnvKey.GetValue($PathValueName, "", [Microsoft.Win32.RegistryValueOptions]::DoNotExpandEnvironmentNames)
                if ($null -ne $RawVal) {
                    $RawUserPath = [string]$RawVal
                }
            }

            $Parts = @($RawUserPath -split ";" | Where-Object { $_.Trim() -ne "" })
            $NormalizedInstallDir = $InstallDir.TrimEnd('\', '/')
            $AlreadyInPath = $false
            foreach ($Part in $Parts) {
                $TrimmedPart = $Part.Trim().TrimEnd('\', '/')
                $ExpandedPart = [Environment]::ExpandEnvironmentVariables($TrimmedPart).TrimEnd('\', '/')
                if ($TrimmedPart.Equals($NormalizedInstallDir, [System.StringComparison]::OrdinalIgnoreCase) -or
                    $ExpandedPart.Equals($NormalizedInstallDir, [System.StringComparison]::OrdinalIgnoreCase)) {
                    $AlreadyInPath = $true
                    break
                }
            }

            if (-not $AlreadyInPath) {
                $NewPath = ($Parts + $InstallDir) -join ";"
                $EnvKey.SetValue($PathValueName, $NewPath, $PathKind)
                $PathUpdated = $true
            }
        } finally {
            if ($null -ne $EnvKey) {
                $EnvKey.Close()
            }
        }

        if ($PathUpdated) {
            $CurrentParts = @($env:Path -split ";" | Where-Object { $_ -ne "" })
            if ($CurrentParts -notcontains $InstallDir) {
                $env:Path = if ($env:Path) { "$env:Path;$InstallDir" } else { $InstallDir }
            }

            # Best-effort WM_SETTINGCHANGE broadcast so Explorer and new terminals observe the updated PATH.
            try {
                if (-not ("PokeCompanionInstaller.NativeMethods" -as [type])) {
                    Add-Type -Namespace "PokeCompanionInstaller" -Name "NativeMethods" -MemberDefinition @'
[DllImport("user32.dll", SetLastError = true, CharSet = CharSet.Unicode)]
public static extern IntPtr SendMessageTimeout(
    IntPtr hWnd,
    uint Msg,
    UIntPtr wParam,
    string lParam,
    uint fuFlags,
    uint uTimeout,
    out UIntPtr lpdwResult
);
'@
                }
                [UIntPtr]$BroadcastResult = [UIntPtr]::Zero
                [void][PokeCompanionInstaller.NativeMethods]::SendMessageTimeout(
                    [IntPtr]0xffff,
                    [uint32]0x001A,
                    [UIntPtr]::Zero,
                    "Environment",
                    [uint32]0x0002,
                    [uint32]2000,
                    [ref]$BroadcastResult
                )
            } catch {
                # Non-fatal: new shells still read HKCU\Environment directly on startup.
            }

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
    $OriginalError = $_
    if (-not $Swapped -and (Test-Path -Path $BackupDir)) {
        Write-Warning "Installation failed; restoring previous installation at $InstallDir..."
        try {
            if (Test-Path -Path $InstallDir) {
                Remove-Item -Path $InstallDir -Recurse -Force -ErrorAction Stop
            }
            Move-Item -Path $BackupDir -Destination $InstallDir -ErrorAction Stop
            if (-not (Test-Path -Path $InstallDir)) {
                throw "Previous installation was not found at $InstallDir after restore."
            }
        } catch {
            $RollbackFailed = $true
            Write-Warning "Failed to automatically restore previous installation to $InstallDir ($($_.Exception.Message))."
            Write-Warning "Your previous installation has been preserved at: $BackupDir"
        }
    }
    throw $OriginalError
} finally {
    if (-not $RollbackFailed -and -not (-not $Swapped -and (Test-Path -Path $BackupDir))) {
        Remove-Item -Path $WorkDir -Recurse -Force -ErrorAction SilentlyContinue
    } else {
        Write-Warning "Preserving $WorkDir because rollback did not complete; your previous installation remains at: $BackupDir"
    }
}

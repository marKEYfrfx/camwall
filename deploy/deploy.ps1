<#
.SYNOPSIS
  Build camwall for the Pi (in WSL), copy it over and install it as a systemd service.

.DESCRIPTION
  Run from Windows PowerShell. Needs WSL2 Debian set up as described in the README,
  and Windows OpenSSH (ssh, scp) with key login to the Pi.

  Steps:
    1. Build the aarch64 binary in WSL with scripts/build-pi.sh.
    2. Copy the binary from WSL to $env:TEMP\camwall.
    3. scp the binary, unit file and example config to ~/camwall-deploy on the Pi.
    4. One ssh -t command installs everything with sudo (it will ask for the password).
       An existing /etc/camwall/config.toml is never overwritten.

.PARAMETER PiHost
  user@host of the Pi. Default: pi@raspberrypi.local

.PARAMETER BuildOnly
  Stop after step 2 (build and copy to $env:TEMP\camwall). No scp or ssh.

.EXAMPLE
  .\deploy\deploy.ps1
  .\deploy\deploy.ps1 -PiHost pi@raspberrypi.local
  .\deploy\deploy.ps1 -BuildOnly
#>
param(
    [string]$PiHost = 'pi@raspberrypi.local',
    [switch]$BuildOnly
)

$ErrorActionPreference = 'Stop'

function Convert-ToWslPath([string]$WinPath) {
    $full = [System.IO.Path]::GetFullPath($WinPath)
    if ($full -notmatch '^([A-Za-z]):\\(.*)$') {
        throw "Cannot convert to a WSL path: $full"
    }
    $drive = $Matches[1].ToLower()
    $rest = $Matches[2].TrimEnd('\') -replace '\\', '/'
    if ($rest) { return "/mnt/$drive/$rest" }
    return "/mnt/$drive"
}

function Assert-Ok([string]$What) {
    if ($LASTEXITCODE -ne 0) {
        throw "$What failed (exit code $LASTEXITCODE)"
    }
}

$repo = Split-Path -Parent $PSScriptRoot
$repoWsl = Convert-ToWslPath $repo
$localBin = Join-Path $env:TEMP 'camwall'
$localBinWsl = Convert-ToWslPath $localBin

# 1. Build
Write-Host "==> Building in WSL ($repoWsl)"
wsl.exe -d Debian -- bash -lc "cd '$repoWsl' && scripts/build-pi.sh -p camwall"
Assert-Ok 'Build'

# 2. Copy the binary out of WSL
Write-Host "==> Copying binary to $localBin"
wsl.exe -d Debian -- bash -lc "cp ~/camwall-target/aarch64-unknown-linux-gnu/release/camwall '$localBinWsl'"
Assert-Ok 'Copy from WSL'

if ($BuildOnly) {
    Write-Host "Build only: binary is at $localBin"
    return
}

# 3. Upload
Write-Host "==> Uploading to $PiHost"
ssh $PiHost 'mkdir -p ~/camwall-deploy'
Assert-Ok 'Create upload directory'
scp $localBin (Join-Path $repo 'deploy\camwall.service') (Join-Path $repo 'deploy\config.example.toml') "${PiHost}:camwall-deploy/"
Assert-Ok 'scp'

# 4. Install (one ssh with a terminal, so sudo can prompt for the password)
Write-Host "==> Installing on the Pi (sudo will ask for the password)"
$steps = @(
    'set -e',
    'id camwall >/dev/null 2>&1 || sudo useradd -r -s /usr/sbin/nologin -G video,render camwall',
    'sudo install -m 0755 ~/camwall-deploy/camwall /usr/local/bin/camwall',
    'sudo install -m 0644 ~/camwall-deploy/camwall.service /etc/systemd/system/camwall.service',
    'sudo mkdir -p /etc/camwall',
    'if [ ! -e /etc/camwall/config.toml ]; then sudo cp ~/camwall-deploy/config.example.toml /etc/camwall/config.toml; echo "Installed example config: edit /etc/camwall/config.toml"; else echo "Keeping existing /etc/camwall/config.toml"; fi',
    'sudo chown root:camwall /etc/camwall/config.toml',
    'sudo chmod 0640 /etc/camwall/config.toml',
    'sudo systemctl daemon-reload',
    'sudo systemctl enable camwall',
    'sudo systemctl restart camwall',
    'rm -rf ~/camwall-deploy'
)
$remote = $steps -join '; '
ssh -t $PiHost $remote
Assert-Ok 'Install on the Pi'

Write-Host ""
Write-Host "Done. Watch the logs with:"
Write-Host "  ssh $PiHost journalctl -u camwall -f"

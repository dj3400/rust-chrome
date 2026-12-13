# Install the Rust Google Chrome shortcut into the all-users Start Menu.
#
# %ProgramData%\Microsoft\Windows\Start Menu\Programs is admin-owned, so
# this must run elevated (a normal user cannot create/replace files there).
# The non-elevated entry point is:
#
#   powershell -NoProfile -Command "Start-Process powershell -Verb RunAs -Wait -ArgumentList '-NoProfile','-ExecutionPolicy','Bypass','-File','.\install-elevated.ps1'"
#
# Safety order:
#   1. If the original shortcut is missing but our backup of it exists,
#      put the original back first.
#   2. Run google-chrome.exe --install --backup (its own backup again).
#   3. Move that .bak out of the Start Menu folder to the project backup.
#   4. Log everything to install-elevated.log next to this script.

$ErrorActionPreference = 'Continue'
$root = $PSScriptRoot
$exe = Join-Path $root 'google-chrome.exe'
$lnk = Join-Path $env:ProgramData 'Microsoft\Windows\Start Menu\Programs\Google Chrome.lnk'
$bak = Join-Path $root 'Google Chrome.lnk.original.bak'
$log = Join-Path $root 'install-elevated.log'

function Log([string]$Message) {
    $line = "[{0}] {1}" -f (Get-Date -Format 'yyyy-MM-dd HH:mm:ss'), $Message
    Write-Host $line
    Add-Content -Path $log -Value $line
}

try {
    Log "Elevated install starting. exe=$exe"
    if (-not (Test-Path $exe)) {
        throw "Launcher executable not found: $exe (build it first: cargo build --release)"
    }

    if ((-not (Test-Path $lnk)) -and (Test-Path $bak)) {
        Copy-Item -Path $bak -Destination $lnk -Force
        Log "Restored original shortcut from backup: $lnk"
    }

    # google-chrome.exe is a GUI-subsystem binary: PowerShell neither
    # waits for it nor sets $LASTEXITCODE when launching it with &, so do
    # not rely on an exit code. Run it, then poll the shortcut the way the
    # shell sees it until it points at the launcher.
    $output = & $exe --install --backup 2>&1
    $output | ForEach-Object { Log $_ }
    $shell = New-Object -ComObject WScript.Shell
    $deadline = (Get-Date).AddSeconds(15)
    $target = ''
    do {
        Start-Sleep -Milliseconds 250
        $target = $shell.CreateShortcut($lnk).TargetPath
    } while (($target -ne $exe) -and ((Get-Date) -lt $deadline))
    if ($target -ne $exe) {
        throw "Install did not take effect: shortcut TargetPath is '$target', expected '$exe'"
    }
    Log "Install verified via WScript.Shell: TargetPath=$target"

    $sidecarBak = "$lnk.bak"
    if (Test-Path $sidecarBak) {
        Move-Item -Path $sidecarBak -Destination $bak -Force
        Log "Moved backup out of Start Menu folder to: $bak"
    }

    $output = & $exe --verify 2>&1
    $output | ForEach-Object { Log $_ }
    Log "Elevated install finished OK."
}
catch {
    Log "ERROR: $($_.Exception.Message)"
}

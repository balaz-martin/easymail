<#
.SYNOPSIS
  Install, start and uninstall the built installer, silently and for the
  current user only, and check every step (§19, §24).

.DESCRIPTION
  * Installs into a temporary folder; checks files, the uninstall entry in
    "Apps" and the Start menu shortcut, and the uninstaller's signature state.
  * Starts EasyMail.exe and waits until the core has written its log.
  * Uninstalls twice: keeping the local data (the default) and with
    /DELETEDATA=1, which runs EasyMail.exe --remove-local-data.
  The application only sees a temporary data folder (EASYMAIL_DATA_DIR) and an
  in-memory secret store: real data and the Credential Manager stay untouched.
  Refuses to run when EasyMail is already installed for this user.
#>
param([string]$Setup)
$ErrorActionPreference = "Stop"
$Repo = Split-Path $PSScriptRoot -Parent
if (-not $Setup) {
    $Setup = Get-ChildItem (Join-Path $Repo "target\installer") -Filter "EasyMail-*-setup.exe" |
        Sort-Object LastWriteTime -Descending | Select-Object -First 1 -ExpandProperty FullName
}
if (-not $Setup -or -not (Test-Path $Setup)) { throw "installer not found; run scripts\build-installer.ps1" }

$AppId = "{F9D85CE2-4C50-4E39-8DB5-327224B8CF6E}_is1"
$UninstallKey = "HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\$AppId"
if (Test-Path $UninstallKey) { throw "EasyMail is installed for this user; the test does not touch an existing installation." }
foreach ($machine in "HKLM:\Software\Microsoft\Windows\CurrentVersion\Uninstall\$AppId",
                     "HKLM:\Software\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall\$AppId") {
    if (Test-Path $machine) { throw "EasyMail is installed for all users; the test does not run next to an existing installation." }
}

$Root = Join-Path $Repo ("target\installer-test-" + [guid]::NewGuid().ToString("N").Substring(0, 8))
$AppDir = Join-Path $Root "app"
$DataDir = Join-Path $Root "data"
New-Item -ItemType Directory -Force $Root | Out-Null
$env:EASYMAIL_DATA_DIR = $DataDir
$env:EASYMAIL_SECRET_STORE = "memory"
$Shortcut = Join-Path ([Environment]::GetFolderPath("Programs")) "EasyMail.lnk"
$failures = @()
function Check([bool]$Ok, [string]$What) {
    if ($Ok) { Write-Host "  ok    $What" -ForegroundColor Green } else { Write-Host "  FAIL  $What" -ForegroundColor Red; $script:failures += $What }
}
function Install-App([string]$Log) {
    $p = Start-Process $Setup -ArgumentList "/VERYSILENT", "/SUPPRESSMSGBOXES", "/NORESTART", "/CURRENTUSER", "/DIR=`"$AppDir`"", "/LOG=`"$Log`"" -PassThru -Wait
    return $p.ExitCode
}
function Uninstall-App([string[]]$Extra, [string]$Log) {
    Start-Process (Join-Path $AppDir "unins000.exe") -ArgumentList (@("/VERYSILENT", "/SUPPRESSMSGBOXES", "/NORESTART", "/LOG=`"$Log`"") + $Extra) -Wait | Out-Null
    # The uninstaller continues from a temporary copy; wait until it is done.
    $deadline = (Get-Date).AddSeconds(90)
    while (((Test-Path $UninstallKey) -or (Test-Path (Join-Path $AppDir "EasyMail.exe"))) -and (Get-Date) -lt $deadline) {
        Start-Sleep -Milliseconds 500
    }
}
function Start-AndWaitForLog {
    $p = Start-Process (Join-Path $AppDir "EasyMail.exe") -PassThru
    $log = Join-Path $DataDir "logs\easymail.log"
    $deadline = (Get-Date).AddSeconds(45)
    $started = $false
    while ((Get-Date) -lt $deadline -and -not $p.HasExited) {
        if ((Test-Path $log) -and (Select-String -Path $log -Pattern '"app.started"' -Quiet)) { $started = $true; break }
        Start-Sleep -Milliseconds 500
    }
    $alive = -not $p.HasExited
    if ($alive) { Stop-Process -Id $p.Id -Force; $p.WaitForExit(10000) | Out-Null }
    return @{ Started = $started; Alive = $alive }
}

try {
    Write-Host "Installer: $Setup"
    $sig = Get-AuthenticodeSignature $Setup
    Write-Host ("Signature: " + $(if ($sig.SignerCertificate) { "$($sig.SignerCertificate.Subject) ($($sig.Status))" } else { "none (unsigned pre-release)" }))

    Write-Host "1. Installation (current user, silent)"
    Check ((Install-App (Join-Path $Root "install1.log")) -eq 0) "setup exit code 0"
    Check (Test-Path (Join-Path $AppDir "EasyMail.exe")) "EasyMail.exe installed"
    Check (Test-Path (Join-Path $AppDir "unins000.exe")) "uninstaller installed"
    Check ((Get-ChildItem $AppDir -Recurse -Filter "easymail_python*.pyd").Count -eq 1) "Rust core installed"
    Check (Test-Path $UninstallKey) "listed in Apps (uninstall entry)"
    if (Test-Path $UninstallKey) {
        $entry = Get-ItemProperty $UninstallKey
        Check ($entry.DisplayName -eq "EasyMail" -and $entry.Publisher -eq "Martin Baláž") "uninstall entry: name and publisher"
    }
    Check (Test-Path $Shortcut) "Start menu shortcut"
    if ($sig.SignerCertificate) {
        $u = Get-AuthenticodeSignature (Join-Path $AppDir "unins000.exe")
        Check ($null -ne $u.SignerCertificate) "uninstaller signed like the setup"
    }

    Write-Host "2. Start (temporary data folder, in-memory secrets)"
    $run = Start-AndWaitForLog
    Check $run.Started "core started and wrote its log"
    Check $run.Alive "application kept running (no crash at start)"
    Check (Test-Path (Join-Path $DataDir "easymail.db")) "encrypted database created"

    Write-Host "3. Uninstallation keeping local data (default)"
    Uninstall-App @() (Join-Path $Root "uninstall1.log")
    Check (-not (Test-Path $UninstallKey)) "uninstall entry removed"
    Check (-not (Test-Path (Join-Path $AppDir "EasyMail.exe"))) "program files removed"
    Check (-not (Test-Path $Shortcut)) "shortcut removed"
    Check (Test-Path (Join-Path $DataDir "easymail.db")) "local data kept"

    Write-Host "4. Installation again, uninstallation deleting local data"
    Check ((Install-App (Join-Path $Root "install2.log")) -eq 0) "setup exit code 0"
    Set-Content (Join-Path $DataDir "gui_session.json") "{}" -Encoding ascii
    Uninstall-App @("/DELETEDATA=1") (Join-Path $Root "uninstall2.log")
    Check (-not (Test-Path $UninstallKey)) "uninstall entry removed"
    Check (-not (Test-Path $DataDir)) "local data removed (database, logs, session)"
} finally {
    if (Test-Path $UninstallKey) {
        Write-Host "cleanup: removing the test installation" -ForegroundColor Yellow
        Uninstall-App @() (Join-Path $Root "uninstall-cleanup.log")
    }
    Remove-Item Env:EASYMAIL_DATA_DIR, Env:EASYMAIL_SECRET_STORE -ErrorAction SilentlyContinue
}

if ($failures.Count) { Write-Host "`nFAILED: $($failures.Count) check(s); logs in $Root" -ForegroundColor Red; exit 1 }
Remove-Item -Recurse -Force $Root -ErrorAction SilentlyContinue
Write-Host "`nInstaller test passed." -ForegroundColor Green

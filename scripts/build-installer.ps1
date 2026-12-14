<#
.SYNOPSIS
  Build the EasyMail Windows installer (Inno Setup), optionally signed.

.DESCRIPTION
  1. Clean build environment target\build-venv from requirements-dev.lock (hashes checked).
  2. Rust extension in release mode (maturin) installed as a wheel.
  3. PyInstaller one-folder build target\dist\EasyMail.
  4. Signing of EasyMail.exe and the extension (when a certificate is given).
  5. Inno Setup: target\installer\EasyMail-<version>-setup.exe (setup and
     uninstaller signed by Inno Setup through the same command).
  6. Signature check and SHA-256 of the result.

  Without a certificate the installer is built unsigned and labelled
  "nepodepsaný předběžný build": not for release (§19, §24).

.EXAMPLE
  scripts\build-installer.ps1
  scripts\build-installer.ps1 -CertificateFile target\signing\test-codesign.pfx   # password in $env:EASYMAIL_SIGN_PASSWORD
  scripts\build-installer.ps1 -Thumbprint 0123ABCD...                            # certificate in the user's store / token
#>
param(
    [string]$CertificateFile,
    [string]$Thumbprint,
    [string]$TimestampUrl = "http://timestamp.digicert.com",
    [switch]$NoTimestamp,
    [switch]$SkipPythonBuild
)
$ErrorActionPreference = "Stop"
$Repo = Split-Path $PSScriptRoot -Parent
Set-Location $Repo
$env:Path = "$env:USERPROFILE\.cargo\bin;$env:Path"

function Invoke-Native([string]$What, [scriptblock]$Body) {
    Write-Host "==== $What" -ForegroundColor Cyan
    $ErrorActionPreference = "Continue"
    & $Body
    $code = $LASTEXITCODE
    $ErrorActionPreference = "Stop"
    if ($code -ne 0) { throw "$What failed (exit $code)" }
}

$Version = (Select-String -Path pyproject.toml -Pattern '^version\s*=\s*"([^"]+)"').Matches[0].Groups[1].Value
# Numeric a.b.c.d for the Windows version resources: only the release part of
# the PEP 440 version, so a pre-release (1.0.0b1 -> 1.0.0.0) never numbers
# higher than the final release.
$ReleasePart = [regex]::Match($Version, '^\d+(\.\d+)*').Value
$VersionNumbers = (([regex]::Matches($ReleasePart, '\d+') | ForEach-Object { [int]$_.Value }) + @(0, 0, 0, 0)) | Select-Object -First 4
$Iscc = Join-Path $Repo "target\tools\innosetup\ISCC.exe"
if (-not (Test-Path $Iscc)) { $Iscc = (Get-Command ISCC.exe -ErrorAction SilentlyContinue).Source }
if (-not $Iscc) { throw "Inno Setup 6 (ISCC.exe) not found; see CONTRIBUTING.md" }

# --- signing command (signtool from the Windows SDK)
$Sign = $null
if ($CertificateFile -or $Thumbprint) {
    $SignTool = Get-ChildItem "${env:ProgramFiles(x86)}\Windows Kits\10\bin\*\x64\signtool.exe" -ErrorAction SilentlyContinue |
        Sort-Object FullName -Descending | Select-Object -First 1 -ExpandProperty FullName
    if (-not $SignTool) { throw "signtool.exe (Windows SDK) not found" }
    $certArgs = if ($CertificateFile) {
        if (-not $env:EASYMAIL_SIGN_PASSWORD) { throw "Set EASYMAIL_SIGN_PASSWORD for the certificate file" }
        @("/f", (Resolve-Path $CertificateFile).Path, "/p", $env:EASYMAIL_SIGN_PASSWORD)
    } else { @("/sha1", $Thumbprint) }
    $tsArgs = if ($NoTimestamp) { @() } else { @("/tr", $TimestampUrl, "/td", "sha256") }
    $Sign = @{ Tool = $SignTool; Args = @("sign", "/fd", "sha256", "/d", "EasyMail") + $tsArgs + $certArgs }
}
function Invoke-Sign([string[]]$Files) {
    if (-not $Sign) { return }
    Invoke-Native "sign $($Files.Count) file(s)" { & $Sign.Tool @($Sign.Args + $Files) | Out-Host }
}

$Venv = Join-Path $Repo "target\build-venv"
$Py = Join-Path $Venv "Scripts\python.exe"
$Dist = Join-Path $Repo "target\dist"
$Work = Join-Path $Repo "target\pyi-build"
$Out = Join-Path $Repo "target\installer"

if (-not $SkipPythonBuild) {
    if (-not (Test-Path $Py)) {
        $uv = (Get-Command uv -ErrorAction SilentlyContinue).Source
        if (-not $uv) { $uv = Join-Path $Repo ".venv\Scripts\uv.exe" }
        Invoke-Native "build venv" { & $uv venv $Venv --python 3.12 }
        Invoke-Native "pip" { & $Py -m ensurepip --upgrade | Out-Null }
    }
    Invoke-Native "dependencies (requirements-dev.lock, hashes)" {
        & $Py -m pip install --quiet --disable-pip-version-check --require-hashes -r requirements-dev.lock
    }
    $env:VIRTUAL_ENV = $Venv; $env:PYO3_PYTHON = $Py; $env:Path = "$Venv\Scripts;$env:Path"
    # OAuth client registrations (ADR 0003) from the Git-ignored `.env`:
    # compiled into the release build. Only EASYMAIL_OAUTH_* names are taken,
    # and values are never printed.
    $EnvFile = Join-Path $Repo ".env"
    if (Test-Path $EnvFile) {
        foreach ($line in Get-Content $EnvFile -Encoding UTF8) {
            if ($line -match '^\s*(EASYMAIL_OAUTH_[A-Z_]+)\s*=\s*(.*?)\s*$' -and $Matches[2]) {
                Set-Item -Path "env:$($Matches[1])" -Value $Matches[2]
            }
        }
    }
    $providers = @()
    if ($env:EASYMAIL_OAUTH_GOOGLE_CLIENT_ID) { $providers += "Google" }
    if ($env:EASYMAIL_OAUTH_MICROSOFT_CLIENT_ID) { $providers += "Microsoft" }
    if ($env:EASYMAIL_OAUTH_GOOGLE_CLIENT_ID) {
        $gs = if ($env:EASYMAIL_OAUTH_GOOGLE_PUBLISHING_STATUS) { $env:EASYMAIL_OAUTH_GOOGLE_PUBLISHING_STATUS } else { "testing (default)" }
        Write-Host "Google publishing status: $gs"
    }
    Write-Host ("OAuth registrations in this build: " + $(if ($providers) { $providers -join ", " } else { "none" }))
    $Wheels = Join-Path $Repo "target\wheels"
    Remove-Item -Recurse -Force $Wheels -ErrorAction SilentlyContinue
    Invoke-Native "Rust extension (release wheel)" { maturin build --release --quiet --interpreter $Py --out $Wheels }
    $wheel = Get-ChildItem $Wheels -Filter "easymail-*.whl" | Select-Object -First 1
    Invoke-Native "install wheel" {
        & $Py -m pip install --quiet --disable-pip-version-check --no-deps --force-reinstall $wheel.FullName
    }

    # Windows version resource of EasyMail.exe
    New-Item -ItemType Directory -Force $Work | Out-Null
    $tuple = ($VersionNumbers -join ", ")
    @"
VSVersionInfo(
  ffi=FixedFileInfo(filevers=($tuple), prodvers=($tuple)),
  kids=[
    StringFileInfo([StringTable('040504b0', [
      StringStruct('CompanyName', 'Martin Baláž'),
      StringStruct('FileDescription', 'EasyMail – přístupný e-mailový klient'),
      StringStruct('FileVersion', '$Version'),
      StringStruct('InternalName', 'EasyMail'),
      StringStruct('LegalCopyright', '© 2026 Martin Baláž'),
      StringStruct('OriginalFilename', 'EasyMail.exe'),
      StringStruct('ProductName', 'EasyMail'),
      StringStruct('ProductVersion', '$Version')])]),
    VarFileInfo([VarStruct('Translation', [0x0405, 1200])])
  ]
)
"@ | Set-Content -Encoding utf8 (Join-Path $Work "version_info.txt")

    Invoke-Native "PyInstaller" {
        & $Py -m PyInstaller --noconfirm --clean --log-level WARN --distpath $Dist --workpath $Work packaging\windows\easymail.spec
    }
}
$App = Join-Path $Dist "EasyMail"
if (-not (Test-Path "$App\EasyMail.exe")) { throw "PyInstaller output missing: $App\EasyMail.exe" }

$ours = @("$App\EasyMail.exe") + (Get-ChildItem $App -Recurse -Filter "easymail_python*.pyd" | ForEach-Object FullName)
Invoke-Sign $ours

$numeric = $VersionNumbers -join "."
$isccArgs = @("/Q", "/DAppVersion=$Version", "/DNumericVersion=$numeric", "/DSourceDir=$App", "/DOutputDir=$Out")
if ($Sign) {
    $quoted = ($Sign.Args | ForEach-Object { if ($_ -match '\s') { "`$q$_`$q" } else { $_ } }) -join " "
    $isccArgs += @("/DSigned", "/Seasymailsign=`$q$($Sign.Tool)`$q $quoted `$f")
}
Invoke-Native "Inno Setup" { & $Iscc @isccArgs packaging\windows\easymail.iss }

$Setup = Join-Path $Out "EasyMail-$Version-setup.exe"
if (-not (Test-Path $Setup)) { throw "installer missing: $Setup" }
Write-Host "==== result" -ForegroundColor Cyan
foreach ($f in @($Setup, "$App\EasyMail.exe")) {
    $s = Get-AuthenticodeSignature $f
    $state = if ($s.SignerCertificate) { "signed by '$($s.SignerCertificate.Subject)', status $($s.Status)" } else { "NOT signed" }
    "{0}: {1}" -f (Split-Path $f -Leaf), $state
    if ($Sign -and -not $s.SignerCertificate) { throw "$f was not signed" }
}
"Installer: $Setup"
"SHA-256:   $((Get-FileHash $Setup -Algorithm SHA256).Hash)"
"Size:      {0:n1} MiB" -f ((Get-Item $Setup).Length / 1MB)
if (-not $Sign) { Write-Host "Unsigned pre-release build: not for distribution." -ForegroundColor Yellow }

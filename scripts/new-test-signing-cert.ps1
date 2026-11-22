<#
.SYNOPSIS
  Create a self-signed code-signing certificate for TESTING the signing step
  of scripts\build-installer.ps1. Windows does not trust it (SmartScreen still
  warns): never sign anything for distribution with it.

.DESCRIPTION
  The certificate exists only as target\signing\test-codesign.pfx (valid 30
  days). It is created in the user's certificate store, exported and removed
  from the store again, so the system keeps no trace of it. The random PFX
  password is written to target\signing\test-codesign.password.

.EXAMPLE
  scripts\new-test-signing-cert.ps1
  $env:EASYMAIL_SIGN_PASSWORD = Get-Content target\signing\test-codesign.password
  scripts\build-installer.ps1 -CertificateFile target\signing\test-codesign.pfx -NoTimestamp
#>
$ErrorActionPreference = "Stop"
$Repo = Split-Path $PSScriptRoot -Parent
$Dir = Join-Path $Repo "target\signing"
New-Item -ItemType Directory -Force $Dir | Out-Null
$pfx = Join-Path $Dir "test-codesign.pfx"
$pwFile = Join-Path $Dir "test-codesign.password"

$bytes = New-Object byte[] 24
[Security.Cryptography.RandomNumberGenerator]::Create().GetBytes($bytes)
$password = [Convert]::ToBase64String($bytes)

$cert = New-SelfSignedCertificate -Type CodeSigningCert -Subject "CN=EasyMail TEST signing - not trusted" `
    -KeyAlgorithm RSA -KeyLength 3072 -HashAlgorithm SHA256 -NotAfter (Get-Date).AddDays(30) `
    -CertStoreLocation Cert:\CurrentUser\My
try {
    $secure = ConvertTo-SecureString $password -AsPlainText -Force
    Export-PfxCertificate -Cert $cert -FilePath $pfx -Password $secure | Out-Null
} finally {
    Remove-Item "Cert:\CurrentUser\My\$($cert.Thumbprint)" -DeleteKey -ErrorAction SilentlyContinue
}
Set-Content -Path $pwFile -Value $password -Encoding ascii -NoNewline
"Test certificate: $pfx (thumbprint $($cert.Thumbprint), valid until $($cert.NotAfter.ToString('yyyy-MM-dd')))"
"Password file:    $pwFile"
"NOT TRUSTED by Windows - for testing the signing step only."

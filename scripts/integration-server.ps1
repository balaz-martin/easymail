<#
.SYNOPSIS
  Prepare and start a local GreenMail IMAP/SMTP server with TLS for the
  integration tests (crates/easymail-core/tests/greenmail.rs).

.DESCRIPTION
  Nothing is installed system-wide. Everything goes to target\it-tools:
    * GreenMail standalone jar (Maven Central, SHA-1 checked),
    * a portable Temurin JRE 21 (Adoptium, SHA-256 checked),
    * a throwaway test CA and a "localhost" server certificate (openssl).
  The test CA is trusted only by builds with the `integration-tests` feature.
  The certificates and keys are test material; never use them anywhere else.

  Ports (all on 127.0.0.1): IMAPS 3993, SMTPS 3465, POP3S 3995, API 8080;
  unencrypted POP3 3110, IMAP 3143 and SMTP 3025 (only for the tests of
  ADR 0011). GreenMail has no STARTTLS / STLS; the tests put their own front
  end before it.
  Test users: jan@example.test / heslo-jan, eva@example.test / heslo-eva.

.EXAMPLE
  scripts\integration-server.ps1            # prepare + start, prints the env for the tests
  scripts\integration-server.ps1 -Stop      # stop the server
#>
param([switch]$Stop)

$ErrorActionPreference = "Stop"
$ProgressPreference = "SilentlyContinue"
$GreenMailVersion = "2.1.15"
$Root = Join-Path (Split-Path $PSScriptRoot -Parent) "target\it-tools"
$Tls = Join-Path $Root "tls"
$JarName = "greenmail-standalone-$GreenMailVersion.jar"

function Get-GreenMail {
    Get-CimInstance Win32_Process -Filter "Name='java.exe'" | Where-Object { $_.CommandLine -like "*$JarName*" }
}

if ($Stop) {
    $running = @(Get-GreenMail)
    $running | ForEach-Object { Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue }
    if ($running.Count) { "GreenMail stopped." } else { "GreenMail is not running." }
    return
}

New-Item -ItemType Directory -Force $Root, $Tls | Out-Null

# --- GreenMail jar
$Jar = Join-Path $Root $JarName
if (-not (Test-Path $Jar)) {
    $base = "https://repo1.maven.org/maven2/com/icegreen/greenmail-standalone/$GreenMailVersion/$JarName"
    Invoke-WebRequest -UseBasicParsing $base -OutFile "$Jar.part"
    $expected = (Invoke-WebRequest -UseBasicParsing "$base.sha1").Content.Trim().Substring(0, 40)
    if ((Get-FileHash "$Jar.part" -Algorithm SHA1).Hash.ToLower() -ne $expected) { throw "GreenMail checksum mismatch" }
    Move-Item "$Jar.part" $Jar
}

# --- Java
$Java = Get-ChildItem $Root -Filter "java.exe" -Recurse -ErrorAction SilentlyContinue | Select-Object -First 1 -ExpandProperty FullName
if (-not $Java) { $Java = (Get-Command java -ErrorAction SilentlyContinue).Source }
if (-not $Java) {
    $asset = (Invoke-RestMethod "https://api.adoptium.net/v3/assets/latest/21/hotspot?architecture=x64&image_type=jre&os=windows&vendor=eclipse")[0].binary.package
    $zip = Join-Path $Root "jre.zip"
    Invoke-WebRequest -UseBasicParsing $asset.link -OutFile $zip
    if ((Get-FileHash $zip -Algorithm SHA256).Hash.ToLower() -ne $asset.checksum) { throw "JRE checksum mismatch" }
    Expand-Archive $zip -DestinationPath $Root -Force
    $Java = Get-ChildItem $Root -Filter "java.exe" -Recurse | Select-Object -First 1 -ExpandProperty FullName
}

# --- Test CA and server certificate (valid 30 days, regenerated when missing)
if (-not (Test-Path (Join-Path $Tls "server.p12"))) {
    $OpenSsl = @("$env:ProgramFiles\Git\usr\bin\openssl.exe", (Get-Command openssl -ErrorAction SilentlyContinue).Source) |
        Where-Object { $_ -and (Test-Path $_) } | Select-Object -First 1
    if (-not $OpenSsl) { throw "openssl is required to create the test certificates" }
    Push-Location $Tls
    $savedConf = $env:OPENSSL_CONF
    $ErrorActionPreference = "Continue"   # openssl writes progress to stderr
    try {
        # Own minimal config: some openssl builds point to a config path that does not exist.
        Set-Content openssl.cnf -Encoding ascii -Value @("[req]", "distinguished_name = dn", "[dn]")
        $env:OPENSSL_CONF = Join-Path $Tls "openssl.cnf"
        Set-Content server.ext -Encoding ascii -Value @(
            "basicConstraints=CA:FALSE", "keyUsage=digitalSignature,keyEncipherment",
            "extendedKeyUsage=serverAuth", "subjectAltName=DNS:localhost")
        $steps = @(
            @("req", "-x509", "-newkey", "rsa:2048", "-nodes", "-keyout", "ca.key", "-out", "ca.pem", "-days", "30",
              "-subj", "/CN=EasyMail Test CA", "-addext", "basicConstraints=critical,CA:TRUE",
              "-addext", "keyUsage=critical,keyCertSign,cRLSign"),
            @("req", "-newkey", "rsa:2048", "-nodes", "-keyout", "server.key", "-out", "server.csr", "-subj", "/CN=localhost"),
            @("x509", "-req", "-in", "server.csr", "-CA", "ca.pem", "-CAkey", "ca.key", "-CAcreateserial",
              "-out", "server.pem", "-days", "30", "-extfile", "server.ext"),
            @("pkcs12", "-export", "-in", "server.pem", "-inkey", "server.key", "-certfile", "ca.pem",
              "-out", "server.p12", "-passout", "pass:changeit", "-name", "greenmail"))
        foreach ($s in $steps) {
            & $OpenSsl @s 2>&1 | Out-Null
            if ($LASTEXITCODE -ne 0) { throw "openssl $($s[0]) failed" }
        }
    } finally {
        $env:OPENSSL_CONF = $savedConf
        $ErrorActionPreference = "Stop"
        Pop-Location
    }
}

# --- Start
$existing = Get-GreenMail | Select-Object -First 1
if ($existing) {
    "GreenMail already running (pid $($existing.ProcessId))."
} else {
    $gmArgs = @(
        "-Dgreenmail.setup.test.all", "-Dgreenmail.hostname=127.0.0.1",
        "-Dgreenmail.users=jan:heslo-jan@example.test,eva:heslo-eva@example.test", "-Dgreenmail.users.login=email",
        "`"-Dgreenmail.tls.keystore.file=$Tls\server.p12`"", "-Dgreenmail.tls.keystore.password=changeit",
        "-jar", "`"$Jar`"") -join " "
    # Started through WMI as a fully separate process: it inherits no handles,
    # so a caller that pipes this script's output does not wait for the server.
    $log = Join-Path $Root "greenmail.log"
    $cmdLine = "cmd.exe /d /c `"`"$Java`" $gmArgs > `"$log`" 2>&1`""
    $r = Invoke-CimMethod Win32_Process -MethodName Create -Arguments @{ CommandLine = $cmdLine; CurrentDirectory = $Root }
    if ($r.ReturnValue -ne 0) { throw "could not start GreenMail ($($r.ReturnValue))" }
    $deadline = (Get-Date).AddSeconds(30)
    while (-not (Test-NetConnection 127.0.0.1 -Port 3993 -InformationLevel Quiet -WarningAction SilentlyContinue)) {
        if ((Get-Date) -gt $deadline) { throw "GreenMail did not start; see $log" }
        Start-Sleep -Milliseconds 500
    }
    "GreenMail $GreenMailVersion running (pid $((Get-GreenMail | Select-Object -First 1).ProcessId))."
}

""
"Run the tests with:"
"  `$env:EASYMAIL_TEST_CA_PEM = '$Tls\ca.pem'"
"  `$env:EASYMAIL_IT_SERVER_P12 = '$Tls\server.p12'"
"  cargo test -p easymail-core --features integration-tests --test greenmail"

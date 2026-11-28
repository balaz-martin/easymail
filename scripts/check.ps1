<#
.SYNOPSIS
  Full local check on Windows, the same steps CI runs:
  rustfmt, clippy (-D warnings), cargo test, extension build, ruff, pytest,
  with -Integration the tests against a local GreenMail over TLS, and with
  -Audit the dependency audits (cargo audit, pip-audit; need network).

.EXAMPLE
  scripts\check.ps1                     # everything except the GreenMail tests
  scripts\check.ps1 -Integration        # also starts GreenMail, runs, stops it
  scripts\check.ps1 -Venv .venv-lock    # another virtual environment
  scripts\check.ps1 -Audit              # also known vulnerabilities in dependencies
#>
param(
    [switch]$Integration,
    [switch]$Audit,
    [string]$Venv = ".venv"
)
$ErrorActionPreference = "Stop"
$Repo = Split-Path $PSScriptRoot -Parent
Set-Location $Repo
$VenvPath = (Resolve-Path $Venv).Path
$Python = Join-Path $VenvPath "Scripts\python.exe"
$env:VIRTUAL_ENV = $VenvPath
$env:PYO3_PYTHON = $Python
$env:Path = "$VenvPath\Scripts;$env:USERPROFILE\.cargo\bin;$env:Path"

$failed = @()
function Invoke-Step([string]$Name, [scriptblock]$Body) {
    Write-Host "`n==== $Name" -ForegroundColor Cyan
    $sw = [Diagnostics.Stopwatch]::StartNew()
    $global:LASTEXITCODE = 0
    & $Body
    $ok = ($LASTEXITCODE -eq 0)
    Write-Host ("---- {0}: {1} ({2:n1} s)" -f $Name, ($(if ($ok) { "OK" } else { "FAILED" })), $sw.Elapsed.TotalSeconds) `
        -ForegroundColor ($(if ($ok) { "Green" } else { "Red" }))
    if (-not $ok) { $script:failed += $Name }
}

$ErrorActionPreference = "Continue"   # native tools write progress to stderr
Invoke-Step "cargo fmt --check" { cargo fmt --all -- --check }
Invoke-Step "cargo clippy -D warnings" {
    cargo clippy --workspace --all-targets --features easymail-core/integration-tests,easymail-python/integration-tests --quiet -- -D warnings
}
Invoke-Step "cargo test" { cargo test --workspace --quiet }
Invoke-Step "maturin develop" { maturin develop --quiet }
$Ruff = Join-Path $VenvPath "Scripts\ruff.exe"
if (Test-Path $Ruff) {
    Invoke-Step "ruff check" { & $Ruff check python tests }
} else {
    Write-Host "`n==== ruff check: skipped (ruff not installed in $Venv; install requirements-dev.lock)" -ForegroundColor Yellow
}
Invoke-Step "pytest" { & $Python -m pytest -q }
# The list and tree controls Linux uses (wx.dataview, read by Orca), here on Windows.
Invoke-Step "pytest (DataView controls, as on Linux)" {
    $env:EASYMAIL_DATAVIEW = "1"
    try { & $Python -m pytest -q } finally { Remove-Item Env:EASYMAIL_DATAVIEW -ErrorAction SilentlyContinue }
}

if ($Audit) {
    # A known vulnerability fails the check; "unmaintained" notices are shown, not fatal.
    Invoke-Step "cargo audit" {
        if (-not (Get-Command cargo-audit -ErrorAction SilentlyContinue)) {
            Write-Host "cargo-audit missing: cargo install cargo-audit --locked" -ForegroundColor Yellow
            $global:LASTEXITCODE = 1
            return
        }
        cargo audit
    }
    Invoke-Step "pip-audit (requirements-dev.lock)" {
        $uv = (Get-Command uv -ErrorAction SilentlyContinue).Source
        if (-not $uv) { $uv = Join-Path $Repo ".venv\Scripts\uv.exe" }
        & $uv tool run pip-audit -r requirements-dev.lock --disable-pip --progress-spinner off
    }
}

if ($Integration) {
    Invoke-Step "GreenMail integration tests" {
        & powershell -NoProfile -ExecutionPolicy Bypass -File scripts\integration-server.ps1 | Out-Host
        if ($LASTEXITCODE -ne 0) { return }
        try {
            $env:EASYMAIL_TEST_CA_PEM = Join-Path $Repo "target\it-tools\tls\ca.pem"
            $env:EASYMAIL_IT_SERVER_P12 = Join-Path $Repo "target\it-tools\tls\server.p12"
            cargo test -p easymail-core --features integration-tests --test greenmail --quiet
            if ($LASTEXITCODE -eq 0) {
                # Pending offline flag changes reach the server (persistence layer).
                cargo test -p easymail-python --features integration-tests --quiet pending_flags_integration
            }
        } finally {
            $code = $LASTEXITCODE
            & powershell -NoProfile -ExecutionPolicy Bypass -File scripts\integration-server.ps1 -Stop | Out-Host
            $global:LASTEXITCODE = $code
        }
    }
}

Write-Host ""
if ($failed.Count) {
    Write-Host "FAILED: $($failed -join ', ')" -ForegroundColor Red
    exit 1
}
Write-Host "All checks passed." -ForegroundColor Green

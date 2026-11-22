<#
.SYNOPSIS
  Regenerate requirements-dev.lock: exact versions with SHA-256 hashes for
  Python 3.12 on every platform, from pyproject.toml (runtime + "dev" and "package" extras).

.DESCRIPTION
  Only releases at least 14 days old are considered (supply-chain safety:
  a just-published compromised release is not picked up automatically).
  Install from the lock with:
    python -m pip install --require-hashes -r requirements-dev.lock
#>
param([int]$MinAgeDays = 14)
$ErrorActionPreference = "Stop"
Set-Location (Split-Path $PSScriptRoot -Parent)
$uv = (Get-Command uv -ErrorAction SilentlyContinue).Source
if (-not $uv) { $uv = ".venv\Scripts\uv.exe" }
$cutoff = (Get-Date).ToUniversalTime().AddDays(-$MinAgeDays).ToString("yyyy-MM-dd")
& $uv pip compile pyproject.toml --extra dev --extra package --universal --python-version 3.12 --generate-hashes `
    --exclude-newer $cutoff --no-header -o requirements-dev.lock
if ($LASTEXITCODE -ne 0) { throw "uv pip compile failed" }
"requirements-dev.lock updated (releases up to $cutoff)."

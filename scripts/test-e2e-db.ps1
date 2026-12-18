<#
.SYNOPSIS
  Canonical ephemeral Docker test-service runner for Boardwright.
.DESCRIPTION
  Manages the fixed ephemeral services defined in docker-compose.test.yml
  (`bw-test-pg`, `bw-test-mysql`, plus optional `-External` services:
  Mailpit, VersityGW S3, and Meilisearch).

  - Fail-fast: NEVER auto-starts Docker Desktop. Exits immediately if the
    Docker daemon is not already running and reachable.
  - Guaranteed teardown: in `run` mode, always tears down and removes all
    test containers and volumes (`down -v --remove-orphans`) inside a
    `finally` block, even when tests fail.

.EXAMPLE
  # Run the full 12-crate workspace test suite (PG + MySQL, BW_REQUIRE_E2E=1):
  .\scripts\test-e2e-db.ps1 run

.EXAMPLE
  # Run a targeted integration test suite:
  .\scripts\test-e2e-db.ps1 run -- cargo test -p bw-web --test v1_5_6_parity_and_mirror_tests

.EXAMPLE
  # Run external services smoke tests (Mailpit, VersityGW S3, Meilisearch):
  .\scripts\test-e2e-db.ps1 run -External -- cargo test -p bw-web --test external_services_tests

.EXAMPLE
  # Tear down test services and remove any stale bw-test-* / bw-v* test containers:
  .\scripts\test-e2e-db.ps1 clean
#>
[CmdletBinding()]
param(
    [Parameter(Position = 0)]
    [ValidateSet("run", "up", "down", "clean")]
    [string]$Mode = "run",

    [switch]$External,

    [int]$PgPort = 55432,
    [int]$MysqlPort = 53306,
    [int]$SmtpPort = 11025,
    [int]$MailpitPort = 18025,
    [int]$S3Port = 19000,
    [int]$MeiliPort = 17700,

    [Parameter(ValueFromRemainingArguments = $true)]
    [string[]]$Command
)

$ErrorActionPreference = "Stop"
$RepoRoot = (Resolve-Path (Join-Path $PSScriptRoot "..")).Path
$ComposeFile = Join-Path $RepoRoot "docker-compose.test.yml"
$ProjectName = "boardwright-test"

function Assert-DockerRunning {
    if (-not (Get-Command docker -ErrorAction SilentlyContinue)) {
        Write-Error "Docker CLI not found in PATH. Install Docker or point DATABASE_URL / TEST_DATABASE_URL at a pre-existing database."
        exit 1
    }
    $prevPref = $ErrorActionPreference
    $ErrorActionPreference = "Continue"
    try {
        $null = docker info 2>&1
        $code = $LASTEXITCODE
    } finally {
        $ErrorActionPreference = $prevPref
    }
    if ($code -ne 0) {
        Write-Host ""
        Write-Host "ERROR: Docker daemon is not running or unreachable." -ForegroundColor Red
        Write-Host "This script intentionally fails fast and NEVER auto-starts Docker Desktop." -ForegroundColor Yellow
        Write-Host "Options:"
        Write-Host "  1. Start Docker intentionally before running this script, OR"
        Write-Host "  2. Run on a Linux test host with Docker already running, OR"
        Write-Host "  3. Set DATABASE_URL / TEST_DATABASE_URL / TEST_MYSQL_URL to pre-existing test databases."
        exit 1
    }
}

function Invoke-ComposeDown {
    $prevPref = $ErrorActionPreference
    $ErrorActionPreference = "Continue"
    try {
        docker compose -p $ProjectName -f $ComposeFile --profile external down -v --remove-orphans 2>&1 | Out-Null
    } finally {
        $ErrorActionPreference = $prevPref
    }
}

function Set-ComposePortEnv {
    $env:BW_TEST_PG_PORT = "$PgPort"
    $env:BW_TEST_MYSQL_PORT = "$MysqlPort"
    $env:BW_TEST_SMTP_PORT = "$SmtpPort"
    $env:BW_TEST_MAILPIT_PORT = "$MailpitPort"
    $env:BW_TEST_S3_PORT = "$S3Port"
    $env:BW_TEST_MEILI_PORT = "$MeiliPort"
}

function Export-TestEnvVars {
    $pgUrl = "postgres://postgres:postgres@127.0.0.1:${PgPort}/boardwright_test"
    $e2eUrl = "postgres://postgres:postgres@127.0.0.1:${PgPort}/boardwright_e2e"
    $mysqlUrl = "mysql://root:rootpass@127.0.0.1:${MysqlPort}/smf_test"

    $env:DATABASE_URL = $pgUrl
    $env:TEST_DATABASE_URL = $pgUrl
    $env:E2E_DATABASE_URL = $e2eUrl
    $env:TEST_MYSQL_URL = $mysqlUrl
    $env:BW_REQUIRE_E2E = "1"

    if ($External) {
        $env:BW_REQUIRE_EXTERNAL_SERVICES = "1"
        $env:TEST_SMTP_HOST = "127.0.0.1"
        $env:TEST_SMTP_PORT = "$SmtpPort"
        $env:TEST_MAILPIT_API_URL = "http://127.0.0.1:${MailpitPort}"
        $env:TEST_S3_ENDPOINT = "http://127.0.0.1:${S3Port}"
        $env:TEST_S3_BUCKET = "bw-test-bucket"
        $env:TEST_S3_ACCESS_KEY = "minioadmin"
        $env:TEST_S3_SECRET_KEY = "minioadmin"
        $env:TEST_MEILI_URL = "http://127.0.0.1:${MeiliPort}"
        $env:TEST_MEILI_API_KEY = "test_meili_master_key_1234"
    }
}

function Start-TestServices {
    Set-ComposePortEnv
    $composeArgs = @("-p", $ProjectName, "-f", $ComposeFile)
    if ($External) {
        $composeArgs += @("--profile", "external")
    }
    $composeArgs += @("up", "-d", "--wait")

    Write-Host "[test-e2e-db] Starting ephemeral test services (project=$ProjectName, external=$External)..."
    & docker compose @composeArgs
    if ($LASTEXITCODE -ne 0) {
        throw "docker compose up failed with exit code $LASTEXITCODE"
    }

    # Ensure secondary E2E database exists for Playwright tests (`node tests/e2e/run-e2e.mjs`)
    $prevPref = $ErrorActionPreference
    $ErrorActionPreference = "Continue"
    try {
        $exists = (docker exec bw-test-pg psql -U postgres -tAc "SELECT 1 FROM pg_database WHERE datname='boardwright_e2e'" 2>$null)
        if ("$exists".Trim() -ne "1") {
            docker exec bw-test-pg psql -U postgres -c "CREATE DATABASE boardwright_e2e;" | Out-Null
        }
    } finally {
        $ErrorActionPreference = $prevPref
    }
}

Assert-DockerRunning

switch ($Mode) {
    "down" {
        Write-Host "[test-e2e-db] Tearing down $ProjectName services..."
        Invoke-ComposeDown
        Write-Host "[test-e2e-db] Done."
        exit 0
    }
    "clean" {
        Write-Host "[test-e2e-db] Tearing down $ProjectName and removing any stale bw-test-* / bw-v* test containers..."
        Invoke-ComposeDown
        $prevPref = $ErrorActionPreference
        $ErrorActionPreference = "Continue"
        try {
            $names = @(docker ps -a --format "{{.Names}}" 2>$null)
            $stale = @($names | Where-Object { $_ -match "^bw-(test-|v\d+-(pg|mysql|e2e)|e2e-)" })
            if ($stale.Count -gt 0) {
                Write-Host "[test-e2e-db] Removing stale Boardwright test containers: $($stale -join ', ')"
                docker rm -f @stale | Out-Null
            } else {
                Write-Host "[test-e2e-db] No stale Boardwright test containers found."
            }
        } finally {
            $ErrorActionPreference = $prevPref
        }
        exit 0
    }
    "up" {
        Start-TestServices
        Export-TestEnvVars
        Write-Host "[test-e2e-db] Services ready:"
        Write-Host "  DATABASE_URL=$env:DATABASE_URL"
        Write-Host "  TEST_DATABASE_URL=$env:TEST_DATABASE_URL"
        Write-Host "  E2E_DATABASE_URL=$env:E2E_DATABASE_URL"
        Write-Host "  TEST_MYSQL_URL=$env:TEST_MYSQL_URL"
        Write-Host "Remember to tear down when finished: .\scripts\test-e2e-db.ps1 down"
        exit 0
    }
    "run" {
        # Strip optional leading "--" separator passed by callers
        $cmdTokens = @()
        if ($Command) {
            $cmdTokens = @($Command)
            if ($cmdTokens.Count -gt 0 -and $cmdTokens[0] -eq "--") {
                if ($cmdTokens.Count -gt 1) {
                    $cmdTokens = $cmdTokens[1..($cmdTokens.Count - 1)]
                } else {
                    $cmdTokens = @()
                }
            }
        }
        if ($cmdTokens.Count -eq 0) {
            if ($External) {
                $cmdTokens = @("cargo", "test", "-p", "bw-web", "--test", "external_services_tests", "--", "--nocapture")
            } else {
                $cmdTokens = @("cargo", "test", "--workspace")
            }
        }

        $exitCode = 1
        Push-Location $RepoRoot
        try {
            Start-TestServices
            Export-TestEnvVars
            Write-Host "[test-e2e-db] Running: $($cmdTokens -join ' ')"
            $exe = $cmdTokens[0]
            $argsList = if ($cmdTokens.Count -gt 1) { $cmdTokens[1..($cmdTokens.Count - 1)] } else { @() }
            $prevPref = $ErrorActionPreference
            $ErrorActionPreference = "Continue"
            try {
                & $exe @argsList
                $exitCode = $LASTEXITCODE
            } finally {
                $ErrorActionPreference = $prevPref
            }
        } finally {
            Write-Host "[test-e2e-db] Tearing down ephemeral test containers..."
            Invoke-ComposeDown
            Pop-Location
        }
        exit $exitCode
    }
}

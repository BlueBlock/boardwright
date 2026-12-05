<#
.SYNOPSIS
  One-line local development launcher for Boardwright.
.DESCRIPTION
  Starts or reuses a local postgres:16-alpine Docker container (default 127.0.0.1:55433),
  applies migrations, seeds synthetic forum data if empty, launches the server
  with the loopback-only --dev-switcher header user dropdown (default 127.0.0.1:8099),
  and opens a browser.
#>
[CmdletBinding()]
param(
    [switch]$Fresh,
    [int]$Posts = 1000,
    [int]$Users = 25,
    [int]$Port = 8099,
    [int]$PgPort = 55433,
    [switch]$NoOpen,
    [switch]$Release
)

$ErrorActionPreference = "Continue"
$RepoRoot = (Resolve-Path (Join-Path $PSScriptRoot "..")).Path
Push-Location $RepoRoot

$ContainerName = "boardwright-dev-pg"
$BrowserJob = $null

function Test-LoopbackPortFree([int]$CandidatePort) {
    $listener = $null
    try {
        $listener = [System.Net.Sockets.TcpListener]::new([System.Net.IPAddress]::Loopback, $CandidatePort)
        $listener.Start()
        return $true
    } catch {
        return $false
    } finally {
        if ($listener) {
            try { $listener.Stop() } catch {}
        }
    }
}

try {
    if (-not (Get-Command docker -ErrorAction SilentlyContinue)) {
        throw "Docker is required to run the local Postgres container ($ContainerName)."
    }

    if ($Fresh) {
        Write-Host "[dev] Removing existing container '$ContainerName' (-Fresh)..." -ForegroundColor Yellow
        cmd /c "docker rm -f $ContainerName >nul 2>&1"
    }

    $state = (docker ps -a --filter "name=^/$ContainerName$" --format "{{.State}}" 2>$null | Select-Object -First 1)
    if ($state) {
        $boundPgPort = (docker inspect -f '{{if index .HostConfig.PortBindings "5432/tcp"}}{{(index (index .HostConfig.PortBindings "5432/tcp") 0).HostPort}}{{end}}' $ContainerName 2>$null)
        if ($state -eq "created" -or $boundPgPort -ne "$PgPort") {
            Write-Host "[dev] Recreating container '$ContainerName' on 127.0.0.1:$PgPort..." -ForegroundColor Yellow
            cmd /c "docker rm -f $ContainerName >nul 2>&1"
            $state = $null
        }
    }

    if ($state -eq "running") {
        Write-Host "[dev] Reusing running Postgres container '$ContainerName' (127.0.0.1:$PgPort)."
    } elseif ($state) {
        Write-Host "[dev] Starting existing Postgres container '$ContainerName' (127.0.0.1:$PgPort)..."
        docker start $ContainerName | Out-Null
        if ($LASTEXITCODE -ne 0) { throw "Failed to start container '$ContainerName' (is port $PgPort already in use?)." }
    } else {
        Write-Host "[dev] Creating Postgres container '$ContainerName' on 127.0.0.1:$PgPort..."
        docker run -d `
            --name $ContainerName `
            -e POSTGRES_USER=postgres `
            -e POSTGRES_PASSWORD=postgres `
            -e POSTGRES_DB=boardwright_dev `
            -p "127.0.0.1:${PgPort}:5432" `
            postgres:16-alpine | Out-Null
        if ($LASTEXITCODE -ne 0) {
            cmd /c "docker rm -f $ContainerName >nul 2>&1"
            throw "Failed to start postgres:16-alpine container on 127.0.0.1:$PgPort."
        }
    }

    $ready = $false
    for ($i = 0; $i -lt 30; $i++) {
        cmd /c "docker exec $ContainerName pg_isready -U postgres -d boardwright_dev >nul 2>&1"
        if ($LASTEXITCODE -eq 0) { $ready = $true; break }
        Start-Sleep -Milliseconds 500
    }
    if (-not $ready) {
        throw "PostgreSQL container '$ContainerName' did not become ready in time."
    }

    if (-not (Test-LoopbackPortFree $Port)) {
        if ($PSBoundParameters.ContainsKey("Port")) {
            throw "Requested HTTP port 127.0.0.1:$Port is already in use."
        }
        $foundFree = $false
        for ($p = $Port + 1; $p -le $Port + 20; $p++) {
            if (Test-LoopbackPortFree $p) {
                Write-Host "[dev] Port $Port is busy; using 127.0.0.1:$p instead." -ForegroundColor Yellow
                $Port = $p
                $foundFree = $true
                break
            }
        }
        if (-not $foundFree) {
            throw "No free loopback port found between $Port and $($Port + 20)."
        }
    }

    $DbUrl = "postgres://postgres:postgres@127.0.0.1:$PgPort/boardwright_dev"
    $Url = "http://127.0.0.1:$Port"

    if ($Release) {
        Write-Host "[dev] Building bw-cli (release)..."
        cargo build --release -p bw-cli
        if ($LASTEXITCODE -ne 0) { throw "cargo build --release -p bw-cli failed." }
        $Bin = Join-Path $RepoRoot "target\release\boardwright.exe"
    } else {
        Write-Host "[dev] Building bw-cli (debug)..."
        cargo build -p bw-cli
        if ($LASTEXITCODE -ne 0) { throw "cargo build -p bw-cli failed." }
        $Bin = Join-Path $RepoRoot "target\debug\boardwright.exe"
    }

    $env:DATABASE_URL = $DbUrl
    $env:BW__SERVER__BIND = "127.0.0.1:$Port"
    $env:BW__SITE__PUBLIC_URL = $Url
    if (-not $env:BW__SECURITY__TOTP_ENCRYPTION_KEY) {
        $env:BW__SECURITY__TOTP_ENCRYPTION_KEY = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
    }
    if (-not $env:BW__SECURITY__WEBHOOK_ENCRYPTION_KEY) {
        $env:BW__SECURITY__WEBHOOK_ENCRYPTION_KEY = "abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789"
    }

    Write-Host "[dev] Applying migrations..."
    & $Bin migrate
    if ($LASTEXITCODE -ne 0) { throw "Database migration failed." }

    $userCount = (docker exec $ContainerName psql -U postgres -d boardwright_dev -t -A -c "SELECT COUNT(*) FROM users;" 2>$null)
    if ($userCount) { $userCount = $userCount.Trim() }
    if ($userCount -eq "0") {
        Write-Host "[dev] Seeding $Posts synthetic posts and $Users synthetic users..."
        & $Bin dev seed --posts $Posts --users $Users
        if ($LASTEXITCODE -ne 0) { throw "Synthetic seeding failed." }
    } else {
        Write-Host "[dev] Database already seeded ($userCount users); pass -Fresh to reset."
    }

    if (-not $NoOpen) {
        $BrowserJob = Start-Job -ScriptBlock {
            param($targetUrl)
            for ($i = 0; $i -lt 30; $i++) {
                try {
                    $r = Invoke-WebRequest -Uri "$targetUrl/healthz" -UseBasicParsing -TimeoutSec 2
                    if ($r.StatusCode -eq 200) {
                        Start-Process $targetUrl | Out-Null
                        return
                    }
                } catch {}
                Start-Sleep -Milliseconds 500
            }
        } -ArgumentList $Url
    }

    Write-Host ""
    Write-Host "Boardwright local dev server running at $Url (Ctrl+C to stop)" -ForegroundColor Green
    Write-Host "Dev switcher dropdown enabled in top header (password for seeded users: synthetic-dev-password)" -ForegroundColor Cyan
    Write-Host ""

    & $Bin serve --dev-switcher
    if ($LASTEXITCODE -ne 0) { throw "boardwright serve exited with code $LASTEXITCODE." }
}
finally {
    if ($BrowserJob) {
        Stop-Job $BrowserJob -ErrorAction SilentlyContinue | Out-Null
        Remove-Job $BrowserJob -Force -ErrorAction SilentlyContinue | Out-Null
    }
    Pop-Location
}

param(
    [switch]$SecondInstance,
    [switch]$NoBuild
)

$ErrorActionPreference = "Stop"
$env:Path = "$env:USERPROFILE\.cargo\bin;" + $env:Path

if (-not $NoBuild) {
    Write-Host "Сборка LocalMulti (daemon + Tauri launcher)..." -ForegroundColor Cyan
    cargo build --offline --release --workspace
    if ($LASTEXITCODE -ne 0) {
        cargo build --release --workspace
        if ($LASTEXITCODE -ne 0) {
            exit $LASTEXITCODE
        }
    }
}

$appExe = Join-Path $PSScriptRoot "target\release\localmulti-app.exe"
if (-not (Test-Path $appExe)) {
    throw "Не найден исполняемый файл лаунчера: $appExe"
}

$argsList = @()
if ($SecondInstance) {
    $argsList += "--instance"
    $argsList += "2"
}

Start-Process -FilePath $appExe -ArgumentList $argsList

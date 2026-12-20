param(
    [string]$Version = "v1.0.0",
    [switch]$Offline
)

$ErrorActionPreference = "Stop"
$env:Path = "$env:USERPROFILE\.cargo\bin;" + $env:Path

$offlineFlag = @()
if ($Offline) {
    $offlineFlag = @("--offline")
}

Write-Host "[1/5] Building daemon, bridge, clean-room shims, and Tauri launcher..." -ForegroundColor Cyan
cargo build @offlineFlag --release -p localmulti-daemon -p localmulti-bridge -p localmulti-netshim-eos -p localmulti-netshim-sw -p localmulti-app
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

$distRoot = Join-Path $PSScriptRoot "dist"
$portableDir = Join-Path $distRoot "LocalMulti"
New-Item -ItemType Directory -Force -Path $portableDir | Out-Null

Copy-Item "target\release\localmulti-app.exe" (Join-Path $portableDir "LocalMulti.exe") -Force
Copy-Item "target\release\localmulti-daemon.exe" (Join-Path $portableDir "localmulti-daemon.exe") -Force
Copy-Item "target\release\localmulti_bridge.dll" (Join-Path $portableDir "localmulti_bridge.dll") -Force
Copy-Item "target\release\lm_eos_shim64.dll" (Join-Path $portableDir "lm_eos_shim64.dll") -Force
Copy-Item "target\release\lm_sw_shim64.dll" (Join-Path $portableDir "lm_sw_shim64.dll") -Force
Remove-Item (Join-Path $portableDir "КАК_ЗАПУСТИТЬ.txt") -Force -ErrorAction SilentlyContinue

Write-Host "[2/5] Creating Portable ZIP..." -ForegroundColor Cyan
$portableZip = Join-Path $distRoot "LocalMulti-Portable-$Version-win64.zip"
Compress-Archive -Path (Join-Path $portableDir "*") -DestinationPath $portableZip -Force

Write-Host "[3/5] Packing LMPAK1 payload..." -ForegroundColor Cyan
$payloadPath = Join-Path $PSScriptRoot "installer\payload\payload.lmpak"
cargo run @offlineFlag --release -p localmulti-setup --bin packager -- --input $portableDir --output $payloadPath
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

Write-Host "[4/5] Building standalone animated Setup EXE..." -ForegroundColor Cyan
cargo build @offlineFlag --release -p localmulti-setup --bin localmulti-setup --features embedded-payload
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

$setupExe = Join-Path $distRoot "LocalMulti-Setup-$Version-win64.exe"
Copy-Item "target\release\localmulti-setup.exe" $setupExe -Force

Write-Host "[5/5] Generating SHA256SUMS.txt..." -ForegroundColor Cyan
$sumsPath = Join-Path $distRoot "SHA256SUMS.txt"
$hashes = @($setupExe, $portableZip) | ForEach-Object {
    $h = (Get-FileHash $_ -Algorithm SHA256).Hash.ToLowerInvariant()
    $name = Split-Path $_ -Leaf
    "$h  $name"
}
Set-Content -Path $sumsPath -Value $hashes -Encoding UTF8

Write-Host "Release artifacts ready in ${distRoot}:" -ForegroundColor Green
Get-Item $setupExe, $portableZip, $sumsPath | Select-Object Name, Length | Format-Table -AutoSize

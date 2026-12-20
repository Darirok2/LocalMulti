# Example JSON-RPC 2.0 LaunchHook worker for LocalMulti.
# Writes session lifecycle state strictly inside LOCALMULTI_PLUGIN_DATA_DIR.
$ErrorActionPreference = "SilentlyContinue"
[Console]::InputEncoding = [System.Text.Encoding]::UTF8
[Console]::OutputEncoding = [System.Text.Encoding]::UTF8

$dataDir = $env:LOCALMULTI_PLUGIN_DATA_DIR
$statePath = if ($dataDir) { Join-Path $dataDir "session_state.json" } else { $null }

function Write-RpcResult($id, $result) {
    $msg = @{ jsonrpc = "2.0"; id = $id; result = $result } | ConvertTo-Json -Compress -Depth 6
    [Console]::Out.WriteLine($msg)
    [Console]::Out.Flush()
}

function Save-State($phase, $params) {
    if (-not $statePath) { return }
    $parent = Split-Path -Parent $statePath
    if ($parent -and -not (Test-Path -LiteralPath $parent)) {
        New-Item -ItemType Directory -Force -Path $parent | Out-Null
    }
    $record = @{
        phase = $phase
        gameId = $params.game_id
        pid = $params.pid
        exitCode = $params.exit_code
        updatedAtUtc = [DateTime]::UtcNow.ToString("o")
    } | ConvertTo-Json -Compress
    [System.IO.File]::WriteAllText($statePath, $record, [System.Text.UTF8Encoding]::new($false))
}

while ($null -ne ($line = [Console]::In.ReadLine())) {
    if ([string]::IsNullOrWhiteSpace($line)) { continue }
    $req = $line | ConvertFrom-Json
    $id = $req.id
    $method = [string]$req.method
    switch ($method) {
        "plugin.init" {
            Write-RpcResult $id @{ ok = $true }
        }
        "plugin.shutdown" {
            Write-RpcResult $id @{ ok = $true }
            break
        }
        "hook.before_launch" {
            Save-State "before_launch" $req.params
            Write-RpcResult $id @{
                ok = $true
                extra_args = @()
                extra_env = @{}
                message = "Session hook ready"
                warnings = @()
            }
        }
        "hook.after_launch" {
            Save-State "after_launch" $req.params
            Write-RpcResult $id @{
                ok = $true
                extra_args = @()
                extra_env = @{}
                message = "Session hook active"
                warnings = @()
            }
        }
        "hook.on_game_exit" {
            Save-State "on_game_exit" $req.params
            Write-RpcResult $id @{
                ok = $true
                extra_args = @()
                extra_env = @{}
                message = "Session hook completed"
                warnings = @()
            }
        }
        default {
            $err = @{
                jsonrpc = "2.0"
                id = $id
                error = @{ code = -32601; message = "Method not found: $method" }
            } | ConvertTo-Json -Compress
            [Console]::Out.WriteLine($err)
            [Console]::Out.Flush()
        }
    }
}

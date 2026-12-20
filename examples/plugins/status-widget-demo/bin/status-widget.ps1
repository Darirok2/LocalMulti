# Example JSON-RPC 2.0 declarative UiNode worker for LocalMulti.
$ErrorActionPreference = "SilentlyContinue"
[Console]::InputEncoding = [System.Text.Encoding]::UTF8
[Console]::OutputEncoding = [System.Text.Encoding]::UTF8

$dataDir = $env:LOCALMULTI_PLUGIN_DATA_DIR
$statePath = if ($dataDir) { Join-Path $dataDir "widget_state.json" } else { $null }

function Load-Enabled {
    if ($statePath -and (Test-Path -LiteralPath $statePath)) {
        try {
            $obj = Get-Content -LiteralPath $statePath -Raw | ConvertFrom-Json
            return [bool]$obj.enabled
        } catch {}
    }
    return $false
}

function Save-Enabled([bool]$enabled) {
    if (-not $statePath) { return }
    $parent = Split-Path -Parent $statePath
    if ($parent -and -not (Test-Path -LiteralPath $parent)) {
        New-Item -ItemType Directory -Force -Path $parent | Out-Null
    }
    $json = @{ enabled = $enabled } | ConvertTo-Json -Compress
    [System.IO.File]::WriteAllText($statePath, $json, [System.Text.UTF8Encoding]::new($false))
}

function Write-RpcResult($id, $result) {
    $msg = @{ jsonrpc = "2.0"; id = $id; result = $result } | ConvertTo-Json -Compress -Depth 8
    [Console]::Out.WriteLine($msg)
    [Console]::Out.Flush()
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
        "ui.render_slot" {
            $enabled = Load-Enabled
            $slot = [string]$req.params.slot
            if ($slot -eq "game.actions") {
                $nodes = @(
                    @{
                        type = "toggle"
                        id = "demo_toggle"
                        label = "Демо-режим виджета"
                        checked = $enabled
                        action = "toggle_demo"
                    }
                )
                $msg = @{ jsonrpc = "2.0"; id = $id; result = $nodes } | ConvertTo-Json -Compress -Depth 8
                [Console]::Out.WriteLine($msg)
                [Console]::Out.Flush()
            } elseif ($slot -eq "overlay.widgets") {
                $nodes = @(
                    @{
                        type = "badge"
                        label = if ($enabled) { "Demo: ON" } else { "Demo: OFF" }
                        tone = if ($enabled) { "ok" } else { "neutral" }
                    }
                )
                $msg = @{ jsonrpc = "2.0"; id = $id; result = $nodes } | ConvertTo-Json -Compress -Depth 8
                [Console]::Out.WriteLine($msg)
                [Console]::Out.Flush()
            } else {
                Write-RpcResult $id @()
            }
        }
        "ui.invoke_action" {
            $action = [string]$req.params.action_id
            if ($action -eq "toggle_demo") {
                $cur = Load-Enabled
                $next = if ($null -ne $req.params.values.checked) { [bool]$req.params.values.checked } else { -not $cur }
                Save-Enabled $next
                Write-RpcResult $id @{ ok = $true; enabled = $next; message = "Status updated" }
            } else {
                Write-RpcResult $id @{ ok = $false; message = "Unknown action" }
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

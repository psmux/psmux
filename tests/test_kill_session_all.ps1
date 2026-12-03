# kill-session -a, -f and -C as tmux reads them (cmd-kill-session.c, `aCgf:t:`):
# -a ends every session of the server except the target, -f (only with -a)
# keeps a session whose filter is false, -C clears alerts and ends nothing.
# The CLI read only -t, so `kill-session -a -t B` ended B and kept the rest;
# a hook or binding's `kill-session -a` ended its own session.
#
# Every route: the CLI (outside any pane), the CLI typed in a pane, and a hook
# (the in server command path bindings and the command prompt share).
# Runs in a private data dir and its own -L namespace.
param(
    [string]$Exe = $(if ($env:PSMUX_TEST_EXE) { $env:PSMUX_TEST_EXE } else { Join-Path $PSScriptRoot '..\target\release\psmux.exe' })
)

$ErrorActionPreference = 'Stop'
if (-not (Test-Path -LiteralPath $Exe)) { Write-Output "psmux binary not found: $Exe"; exit 2 }
$ExePath = (Resolve-Path -LiteralPath $Exe).Path
$env:PSMUX_RUN_NOPAUSE = '1'

$Root = Join-Path ([IO.Path]::GetTempPath()) "psmux-kill-all-$PID"
if (Test-Path -LiteralPath $Root) { Write-Output "root already exists, refusing: $Root"; exit 2 }
$Saved = @{}
foreach ($n in 'PSMUX_DATA_DIR', 'PSMUX_CONFIG_FILE', 'TMUX', 'TMUX_PANE', 'PSMUX_SESSION', 'PSMUX_TARGET_SESSION', 'PSMUX_TARGET_FULL', 'PSMUX_SERVER_MODE') {
    $Saved[$n] = [Environment]::GetEnvironmentVariable($n, 'Process')
    Remove-Item "Env:$n" -ErrorAction SilentlyContinue
}
$NS = "kall$PID"
$script:Pass = 0
$script:Fail = 0

function Check {
    param([bool]$Condition, [string]$Name, [string]$Detail = '')
    if ($Condition) { $script:Pass++; Write-Output "[PASS] $Name" }
    else { $script:Fail++; Write-Output "[FAIL] $Name $Detail" }
}

function P {
    param([string[]]$Arguments)
    $out = & $ExePath -L $NS @Arguments 2>&1 | ForEach-Object { "$_" }
    [pscustomobject]@{ Code = $LASTEXITCODE; Text = ($out -join "`n") }
}

function Wait-Until {
    param([scriptblock]$Condition, [int]$TimeoutMs = 8000)
    $deadline = [DateTime]::UtcNow.AddMilliseconds($TimeoutMs)
    while ([DateTime]::UtcNow -lt $deadline) {
        if (& $Condition) { return $true }
        Start-Sleep -Milliseconds 150
    }
    [bool](& $Condition)
}

function Names {
    $r = P @('ls', '-F', '#{session_name}')
    if ($r.Code -ne 0) { return '' }
    (@($r.Text -split "`n" | Where-Object { $_ } | Sort-Object) -join ',')
}

function Fresh {
    param([string[]]$Sessions)
    P @('kill-server') | Out-Null
    Wait-Until { (Names) -eq '' } 8000 | Out-Null
    foreach ($s in $Sessions) {
        $r = P @('new-session', '-d', '-s', $s, '-x', '100', '-y', '30')
        if ($r.Code -ne 0) { Write-Output "new-session $s failed: $($r.Text)" }
    }
    $want = (@($Sessions | Sort-Object) -join ',')
    $up = Wait-Until { (Names) -eq $want } 15000
    Check $up "sessions $want are up" "(ls: '$(Names)')"
}

try {
    New-Item -ItemType Directory -Path $Root, "$Root\data" | Out-Null
    $env:PSMUX_DATA_DIR = "$Root\data"
    $env:PSMUX_CONFIG_FILE = "$Root\empty.conf"
    [IO.File]::WriteAllText($env:PSMUX_CONFIG_FILE, '')
    # A pane's `psmux` is this build.
    $env:Path = (Split-Path $ExePath) + ';' + $env:Path

    Write-Output "Part 1: the CLI, kill-session -a -t B keeps only B"
    Fresh @('A', 'B', 'C', 'D')
    $r = P @('kill-session', '-a', '-t', 'B')
    Check ($r.Code -eq 0) "kill-session -a -t B exits 0" "(exit $($r.Code): $($r.Text))"
    Check ((Names) -eq 'B') "only B is left" "(ls: '$(Names)')"

    Write-Output "Part 2: -a with a -t that names no session ends nothing"
    Fresh @('A', 'B')
    $r = P @('kill-session', '-a', '-t', 'Nope')
    Check ($r.Code -eq 1 -and $r.Text -match "can't find session: Nope") "exit 1 and can't find session: Nope" "(exit $($r.Code): $($r.Text))"
    Check ((Names) -eq 'A,B') "A and B are both alive" "(ls: '$(Names)')"

    Write-Output "Part 3: -f keeps every session whose filter is false"
    Fresh @('A', 'B', 'C')
    $r = P @('kill-session', '-a', '-t', 'B', '-f', '#{==:#{session_name},A}')
    Check ($r.Code -eq 0) "kill-session -a -t B -f exits 0" "(exit $($r.Code): $($r.Text))"
    Check ((Names) -eq 'B,C') "A ended, B and C are alive" "(ls: '$(Names)')"

    Write-Output "Part 4: -f without -a, and -f with -C, are refused"
    $r = P @('kill-session', '-t', 'B', '-f', '1')
    Check ($r.Code -eq 1 -and $r.Text -match '-f only valid with -a') "-f without -a: exit 1, -f only valid with -a" "(exit $($r.Code): $($r.Text))"
    $r = P @('kill-session', '-a', '-C', '-t', 'B', '-f', '1')
    Check ($r.Code -eq 1 -and $r.Text -match '-f only valid with -a') "-f with -C: exit 1, -f only valid with -a" "(exit $($r.Code): $($r.Text))"
    Check ((Names) -eq 'B,C') "B and C are alive" "(ls: '$(Names)')"

    Write-Output "Part 5: -C clears alerts and ends nothing"
    $r = P @('kill-session', '-C', '-t', 'B')
    Check ($r.Code -eq 0) "kill-session -C -t B exits 0" "(exit $($r.Code): $($r.Text))"
    Start-Sleep -Milliseconds 500
    Check ((Names) -eq 'B,C') "B and C are still alive" "(ls: '$(Names)')"

    Write-Output "Part 6: a hook's kill-session -a keeps its own session"
    Fresh @('B', 'C', 'H')
    P @('set-hook', '-t', 'H', 'after-split-window', 'kill-session -a') | Out-Null
    $r = P @('split-window', '-t', 'H')
    Check ($r.Code -eq 0) "split-window on H runs the hook" "(exit $($r.Code): $($r.Text))"
    Check (Wait-Until { (Names) -eq 'H' }) "only H is left" "(ls: '$(Names)')"

    Write-Output "Part 7: a hook's kill-session -a -t X keeps X and ends its own session"
    Fresh @('H', 'X', 'Y')
    P @('set-hook', '-t', 'H', 'after-split-window', 'kill-session -a -t X') | Out-Null
    P @('split-window', '-t', 'H') | Out-Null
    Check (Wait-Until { (Names) -eq 'X' }) "only X is left" "(ls: '$(Names)')"

    Write-Output "Part 8: a hook's kill-session -a -t Nope ends nothing"
    Fresh @('H', 'X')
    P @('set-hook', '-t', 'H', 'after-split-window', 'kill-session -a -t Nope') | Out-Null
    P @('split-window', '-t', 'H') | Out-Null
    $shown = Wait-Until { (P @('display-message', '-t', 'H', '-p', '#{session_name}')).Code -eq 0 -and ((P @('dump-state', '-t', 'H')).Text -match "can't find session: Nope") }
    Check $shown "H's status line says can't find session: Nope"
    Check ((Names) -eq 'H,X') "H and X are alive" "(ls: '$(Names)')"

    Write-Output "Part 9: typed in a pane, kill-session -a keeps the pane's session"
    Fresh @('P', 'Q', 'R')
    $done = "$Root\typed.txt"
    P @('send-keys', '-t', 'P', "psmux -L $NS kill-session -a; `"rc=`$LASTEXITCODE`" | Out-File -Encoding ascii '$done'", 'Enter') | Out-Null
    $ran = Wait-Until { Test-Path -LiteralPath $done } 15000
    $rc = if ($ran) { (Get-Content -LiteralPath $done -Raw).Trim() } else { '' }
    Check ($rc -eq 'rc=0') "the pane's kill-session -a exits 0" "(file: '$rc')"
    Check (Wait-Until { (Names) -eq 'P' }) "only P is left" "(ls: '$(Names)')"

    Write-Output "Part 10: plain kill-session still ends the target"
    Fresh @('A', 'B')
    $r = P @('kill-session', '-t', 'A')
    Check ($r.Code -eq 0 -and (Names) -eq 'B') "kill-session -t A ends A only" "(exit $($r.Code), ls '$(Names)')"
} catch {
    $script:Fail++
    Write-Output "[FAIL] script error: $($_.Exception.Message) at $($_.InvocationInfo.ScriptLineNumber)"
} finally {
    P @('kill-server') | Out-Null
    foreach ($n in $Saved.Keys) {
        if ($null -eq $Saved[$n]) { Remove-Item "Env:$n" -ErrorAction SilentlyContinue }
        else { [Environment]::SetEnvironmentVariable($n, $Saved[$n], 'Process') }
    }
    Start-Sleep -Milliseconds 500
    Remove-Item -LiteralPath $Root -Recurse -Force -ErrorAction SilentlyContinue
}

Write-Output ""
Write-Output "Passed: $($script:Pass)"
Write-Output "Failed: $($script:Fail)"
if ($script:Fail -gt 0) { exit 1 }
exit 0

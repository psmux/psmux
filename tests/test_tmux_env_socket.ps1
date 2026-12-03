# A command with neither -L nor -S run inside a pane talks to the server the
# pane lives on, as tmux does (tmux.c main(): `$TMUX` up to its first comma is
# the socket path). `psmux ls` typed in a pane of `psmux -L work` said
# `no server running` because it looked at the default namespace.
#
# Checks: bare commands in a -L pane (ls, has-session, new-session,
# kill-session), a run-shell job, a -S pane, an explicit -L or -S still wins,
# a default pane is unchanged, and a `$TMUX` psmux did not write (a real tmux
# running psmux.exe) is ignored. Private data dir, unique namespaces.
param(
    [string]$Exe = $(if ($env:PSMUX_TEST_EXE) { $env:PSMUX_TEST_EXE } else { Join-Path $PSScriptRoot '..\target\release\psmux.exe' })
)

$ErrorActionPreference = 'Stop'
if (-not (Test-Path -LiteralPath $Exe)) { Write-Output "psmux binary not found: $Exe"; exit 2 }
$ExePath = (Resolve-Path -LiteralPath $Exe).Path
$env:PSMUX_RUN_NOPAUSE = '1'

$Root = Join-Path ([IO.Path]::GetTempPath()) "psmux-tmux-env-$PID"
if (Test-Path -LiteralPath $Root) { Write-Output "root already exists, refusing: $Root"; exit 2 }
$Saved = @{}
foreach ($n in 'PSMUX_DATA_DIR', 'PSMUX_CONFIG_FILE', 'TMUX', 'TMUX_PANE', 'PSMUX_SESSION', 'PSMUX_TARGET_SESSION', 'PSMUX_TARGET_FULL', 'PSMUX_SERVER_MODE', 'PSMUX_SOCKET_PATH') {
    $Saved[$n] = [Environment]::GetEnvironmentVariable($n, 'Process')
    Remove-Item "Env:$n" -ErrorAction SilentlyContinue
}
$NS = "tenv$PID"
$OTHER = "tenvo$PID"
$script:Pass = 0
$script:Fail = 0
$script:N = 0

function Check {
    param([bool]$Condition, [string]$Name, [string]$Detail = '')
    if ($Condition) { $script:Pass++; Write-Output "[PASS] $Name" }
    else { $script:Fail++; Write-Output "[FAIL] $Name $Detail" }
}

function Run {
    param([string[]]$Arguments)
    $out = & $ExePath @Arguments 2>&1 | ForEach-Object { "$_" }
    [pscustomobject]@{ Code = $LASTEXITCODE; Text = ($out -join "`n") }
}

function Wait-Until {
    param([scriptblock]$Condition, [int]$TimeoutMs = 10000)
    $deadline = [DateTime]::UtcNow.AddMilliseconds($TimeoutMs)
    while ([DateTime]::UtcNow -lt $deadline) {
        if (& $Condition) { return $true }
        Start-Sleep -Milliseconds 150
    }
    [bool](& $Condition)
}

function Names {
    param([string[]]$Server)
    $r = Run ($Server + @('ls', '-F', '#{session_name}'))
    if ($r.Code -ne 0) { return '' }
    (@($r.Text -split "`n" | Where-Object { $_ } | Sort-Object) -join ',')
}

# Type `$Line` in the pane `$Target` of server `$Server`, with its output and
# exit code written to a file, and return both.
function In-Pane {
    param([string[]]$Server, [string]$Target, [string]$Line)
    $script:N++
    $f = "$Root\pane$($script:N).txt"
    $cmd = "`$o = & { $Line } *>&1 | Out-String; `$o + [char]10 + 'rc=' + `$LASTEXITCODE | Out-File -Encoding utf8 '$f.tmp'; Move-Item '$f.tmp' '$f'"
    Run ($Server + @('send-keys', '-t', $Target, $cmd, 'Enter')) | Out-Null
    if (-not (Wait-Until { Test-Path -LiteralPath $f } 20000)) { return [pscustomobject]@{ Code = -1; Text = '(no output file)' } }
    $text = Get-Content -LiteralPath $f -Raw
    $code = if ($text -match 'rc=(-?\d+)\s*$') { [int]$Matches[1] } else { -1 }
    # A line with no native command leaves `rc=` empty.
    [pscustomobject]@{ Code = $code; Text = ($text -replace 'rc=-?\d*\s*$', '').Trim() }
}

function Wait-Prompt {
    param([string[]]$Server, [string]$Target)
    # The shell is ready once a typed line runs.
    $r = In-Pane $Server $Target "'ready'"
    Check ($r.Text -match 'ready') "the shell in $Target runs typed lines" "($($r.Text))"
}

try {
    New-Item -ItemType Directory -Path $Root, "$Root\data" | Out-Null
    $env:PSMUX_DATA_DIR = "$Root\data"
    $env:PSMUX_CONFIG_FILE = "$Root\empty.conf"
    [IO.File]::WriteAllText($env:PSMUX_CONFIG_FILE, '')
    # A pane's `psmux` is this build.
    $env:Path = (Split-Path $ExePath) + ';' + $env:Path
    $L = @('-L', $NS)

    Write-Output "Part 1: bare commands in a pane of -L $NS"
    $r = Run ($L + @('new-session', '-d', '-s', 'P', '-x', '120', '-y', '30'))
    Check ($r.Code -eq 0) "new-session -L $NS P" "($($r.Text))"
    Wait-Prompt $L 'P'
    $tmux = In-Pane $L 'P' '$env:TMUX'
    Check ($tmux.Text -match "^/tmp/psmux-\d+/$NS,\d+,0$") "the pane's TMUX names $NS" "($($tmux.Text))"

    $r = In-Pane $L 'P' "psmux ls -F '#{session_name}'"
    Check ($r.Code -eq 0 -and $r.Text -eq 'P') "psmux ls in the pane lists P (the pane's server)" "(rc $($r.Code): $($r.Text))"
    $r = In-Pane $L 'P' 'psmux has-session -t P'
    Check ($r.Code -eq 0) "psmux has-session -t P in the pane exits 0" "(rc $($r.Code): $($r.Text))"
    $r = In-Pane $L 'P' 'psmux new-session -d -s Q'
    Check ($r.Code -eq 0) "psmux new-session -d -s Q in the pane exits 0" "(rc $($r.Code): $($r.Text))"
    Check (Wait-Until { (Names $L) -eq 'P,Q' }) "Q is a session of $NS" "(ls -L ${NS}: '$(Names $L)')"
    $r = Run @('ls')
    Check ($r.Code -ne 0 -and $r.Text -match 'no server running') "outside any pane the default namespace still has no server" "(rc $($r.Code): $($r.Text))"
    $r = In-Pane $L 'P' "psmux display-message -p -t Q '#{socket_path}'"
    Check ($r.Code -eq 0 -and $r.Text -match "[\\/]$NS$") "display-message -t Q in the pane reports $NS's socket" "(rc $($r.Code): $($r.Text))"
    $r = In-Pane $L 'P' 'psmux kill-session -t Q'
    Check ($r.Code -eq 0) "psmux kill-session -t Q in the pane exits 0" "(rc $($r.Code): $($r.Text))"
    Check (Wait-Until { (Names $L) -eq 'P' }) "Q ended, P lives" "(ls: '$(Names $L)')"

    Write-Output "Part 2: an explicit -L or -S in the pane still wins"
    $r = In-Pane $L 'P' "psmux -L $OTHER ls"
    Check ($r.Code -ne 0 -and $r.Text -match 'no server running') "psmux -L $OTHER ls in the pane: no server running" "(rc $($r.Code): $($r.Text))"
    $r = In-Pane $L 'P' "psmux -S '$Root\data\default' ls"
    Check ($r.Code -ne 0 -and $r.Text -match 'no server running') "psmux -S <data>\default ls in the pane: the default namespace, no server" "(rc $($r.Code): $($r.Text))"

    Write-Output "Part 3: a run-shell job of $NS"
    $r = Run ($L + @('run-shell', '-t', 'P', 'psmux ls -F "#{session_name}"'))
    Check ($r.Code -eq 0 -and $r.Text.Trim() -eq 'P') "run-shell 'psmux ls' lists $NS's sessions" "(rc $($r.Code): $($r.Text))"

    Write-Output "Part 4: a pane of the default namespace is unchanged"
    $r = Run @('new-session', '-d', '-s', 'D', '-x', '120', '-y', '30')
    Check ($r.Code -eq 0) "default namespace new-session D" "($($r.Text))"
    Wait-Prompt @() 'D'
    $r = In-Pane @() 'D' "psmux ls -F '#{session_name}'"
    Check ($r.Code -eq 0 -and $r.Text -eq 'D') "psmux ls in a default pane lists D only" "(rc $($r.Code): $($r.Text))"
    $r = In-Pane @() 'D' "psmux -L $NS ls -F '#{session_name}'"
    Check ($r.Code -eq 0 -and $r.Text -eq 'P') "psmux -L $NS ls in a default pane lists P" "(rc $($r.Code): $($r.Text))"

    Write-Output "Part 5: a TMUX psmux did not write is ignored"
    $env:TMUX = '/tmp/tmux-197108/default,1234,0'
    $r = Run @('ls', '-F', '#{session_name}')
    Check ($r.Code -eq 0 -and $r.Text.Trim() -eq 'D') "a real tmux's TMUX: ls lists the default namespace" "(rc $($r.Code): $($r.Text))"
    $env:TMUX = 'C:\nowhere\x.sock,1,0'
    $r = Run @('ls', '-F', '#{session_name}')
    Check ($r.Code -eq 0 -and $r.Text.Trim() -eq 'D') "a path no psmux server owns: ls lists the default namespace" "(rc $($r.Code): $($r.Text))"
    Remove-Item Env:TMUX

    Write-Output "Part 6: a pane of a -S server"
    $sock = "$Root\my.sock"
    $S = @('-S', $sock)
    $r = Run ($S + @('new-session', '-d', '-s', 'S1', '-x', '120', '-y', '30'))
    Check ($r.Code -eq 0) "-S new-session S1" "($($r.Text))"
    Wait-Prompt $S 'S1'
    $r = In-Pane $S 'S1' "psmux ls -F '#{session_name}'"
    Check ($r.Code -eq 0 -and $r.Text -eq 'S1') "psmux ls in the -S pane lists S1" "(rc $($r.Code): $($r.Text))"
    $r = In-Pane $S 'S1' 'psmux new-session -d -s S2'
    Check ($r.Code -eq 0) "psmux new-session -d -s S2 in the -S pane exits 0" "(rc $($r.Code): $($r.Text))"
    Check (Wait-Until { (Names $S) -eq 'S1,S2' }) "S2 is a session of the -S server" "(ls -S: '$(Names $S)')"
    $r = Run ($S + @('display-message', '-p', '-t', 'S2', '#{socket_path}'))
    Check ($r.Code -eq 0 -and $r.Text.Trim() -ieq $sock) "S2 reports the -S path as its socket_path" "($($r.Text))"
    Check ((Names $L) -eq 'P' -and (Names @()) -eq 'D') "$NS and the default namespace are untouched" "($NS '$(Names $L)', default '$(Names @())')"

    Write-Output "Part 7: kill-server typed in a -L pane ends only that namespace"
    $r = Run ($L + @('new-session', '-d', '-s', 'K', '-x', '120', '-y', '30'))
    Wait-Prompt $L 'K'
    Run ($L + @('send-keys', '-t', 'K', 'psmux kill-server', 'Enter')) | Out-Null
    Check (Wait-Until { (Names $L) -eq '' }) "$NS has no sessions left" "(ls: '$(Names $L)')"
    Check ((Names @()) -eq 'D' -and (Names $S) -eq 'S1,S2') "the default namespace and the -S server live" "(default '$(Names @())', -S '$(Names $S)')"
} catch {
    $script:Fail++
    Write-Output "[FAIL] script error: $($_.Exception.Message) at $($_.InvocationInfo.ScriptLineNumber)"
} finally {
    Remove-Item Env:TMUX -ErrorAction SilentlyContinue
    Run @('-L', $NS, 'kill-server') | Out-Null
    Run @('-S', "$Root\my.sock", 'kill-server') | Out-Null
    # The default namespace of the PRIVATE data dir only.
    if ($env:PSMUX_DATA_DIR -eq "$Root\data") { Run @('kill-server') | Out-Null }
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

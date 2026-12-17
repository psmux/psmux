# #798: every command name of the default mode, run once through the shared
# server (PSMUX_SERVER_MODE=shared) and once through the default mode, bare,
# from the CLI and as a line sent to a session's listener. Lists the names the
# shared server answers `unknown command` for while the default mode knows
# them, and fails when that list differs from the documented gaps
# (docs/design/multi-session-server.md, section 11), so a command that starts
# working, or one that stops, is noticed.
#
# The names come from the default mode's own `list-commands`. Each command
# runs bare (no arguments) against a session that is made again when a
# command ended it; the destructive ones run last. A command that waits (an
# attach) is stopped by PID after a few seconds and counts as known.
#
# Isolation: unique -L names, a private PSMUX_DATA_DIR, an empty config;
# cleanup only with -L <ns> kill-server and the PIDs this suite started.
param(
    [string]$Exe = $(if ($env:PSMUX_TEST_EXE) { $env:PSMUX_TEST_EXE } elseif ($env:PSMUX_TEST_BIN) { $env:PSMUX_TEST_BIN } else { (Get-Command psmux -EA Stop).Source }),
    [int]$CallMs = 6000,
    # Print the lists only; do not compare with the documented gaps.
    [switch]$ListOnly
)

$ErrorActionPreference = "Continue"
$script:Passed = 0
$script:Failed = 0
function Write-Pass($m) { Write-Host "  [PASS] $m" -ForegroundColor Green; $script:Passed++ }
function Write-Fail($m) { Write-Host "  [FAIL] $m" -ForegroundColor Red; $script:Failed++ }
function Check($ok, $m, $detail) { if ($ok) { Write-Pass $m } else { Write-Fail "$m ($detail)" } }
$Exe = (Resolve-Path $Exe).Path

# The commands the shared server still refuses (section 11 of the design doc).
# Keep this list and the doc in step.
# show-prompt-history, clear-prompt-history and server-access were refused by
# the default mode's CLI too (it had no arm for them), which hid them here; the
# shared server still refuses them (shared\refused.rs, router SUPPORTED).
# r27: link-window and unlink-window within one session are served.
$KnownGaps = @(
    'clear-prompt-history', 'new-pane', 'server-access',
    'show-prompt-history'
)

$saved = @{ PSMUX_DATA_DIR = $env:PSMUX_DATA_DIR; PSMUX_SERVER_MODE = $env:PSMUX_SERVER_MODE; PSMUX_CONFIG_FILE = $env:PSMUX_CONFIG_FILE; PSMUX_RUN_NOPAUSE = $env:PSMUX_RUN_NOPAUSE }
foreach ($v in 'TMUX', 'TMUX_PANE', 'PSMUX_TARGET_SESSION', 'PSMUX_SESSION_NAME', 'SHELL') { Remove-Item "Env:\$v" -EA SilentlyContinue }
Remove-Item Env:\PSMUX_DATA_DIR -EA SilentlyContinue
Remove-Item Env:\PSMUX_SERVER_MODE -EA SilentlyContinue
$defaultBefore = (& $Exe ls 2>&1 | Out-String).Trim()

$tag = Get-Random
$nsShared = "sweepsh$tag"; $nsDefault = "sweepdf$tag"
$data = Join-Path $env:TEMP "psmux_sweep$tag"
New-Item -ItemType Directory $data -Force | Out-Null
$env:PSMUX_DATA_DIR = $data
$env:PSMUX_RUN_NOPAUSE = "1"
$cfg = Join-Path $data "c.conf"
Set-Content $cfg "set -g default-shell cmd.exe" -Encoding ASCII
$env:PSMUX_CONFIG_FILE = $cfg
$started = [System.Collections.Generic.List[int]]::new()

function Invoke-Psmux([string]$mode, [string[]]$words) {
    $ns = if ($mode -eq 'shared') { $nsShared } else { $nsDefault }
    $psi = [Diagnostics.ProcessStartInfo]::new($Exe)
    foreach ($w in @('-L', $ns) + $words) { $psi.ArgumentList.Add($w) }
    $psi.UseShellExecute = $false
    $psi.RedirectStandardOutput = $true
    $psi.RedirectStandardError = $true
    $psi.RedirectStandardInput = $true
    $psi.CreateNoWindow = $true
    if ($mode -eq 'shared') { $psi.Environment['PSMUX_SERVER_MODE'] = 'shared' } else { [void]$psi.Environment.Remove('PSMUX_SERVER_MODE') }
    $p = [Diagnostics.Process]::Start($psi)
    $script:started.Add($p.Id)
    $out = $p.StandardOutput.ReadToEndAsync(); $err = $p.StandardError.ReadToEndAsync()
    $timedOut = -not $p.WaitForExit($CallMs)
    if ($timedOut) { try { $p.Kill($true) } catch { } }
    [void]$out.Wait(2000); [void]$err.Wait(2000)
    @{ Text = (($out.Result + "`n" + $err.Result).Trim()); TimedOut = $timedOut }
}

function Send-Line([string]$session, [string]$line, [string]$ns = $nsShared) {
    $base = "$($ns)__$session"
    $port = (Get-Content (Join-Path $data "$base.port") -Raw -EA SilentlyContinue)
    $key = (Get-Content (Join-Path $data "$base.key") -Raw -EA SilentlyContinue)
    if (-not $port -or -not $key) { return '' }
    $c = [Net.Sockets.TcpClient]::new()
    try {
        if (-not $c.ConnectAsync('127.0.0.1', [int]$port.Trim()).Wait(3000)) { return '' }
        $s = $c.GetStream(); $s.ReadTimeout = 4000
        $b = [Text.Encoding]::UTF8.GetBytes("AUTH $($key.Trim())`n$line`n")
        $s.Write($b, 0, $b.Length)
        try { [IO.StreamReader]::new($s).ReadToEnd() } catch { '' }
    } finally { $c.Close() }
}

function Ensure-Session([string]$mode) {
    $has = Invoke-Psmux $mode @('has-session', '-t', '=S')
    if ($has.Text -match 'can''t find|no server|not found' -or $has.TimedOut) {
        [void](Invoke-Psmux $mode @('new-session', '-d', '-s', 'S', '-x', '100', '-y', '30'))
        Start-Sleep -Milliseconds 300
    }
}

Write-Host "`n=== #798: command sweep, shared mode against the default mode ===" -ForegroundColor Cyan
$unknownShared = @(); $unknownSharedLine = @(); $unknownDefault = @()
try {
    Ensure-Session 'default'
    $names = @((Invoke-Psmux 'default' @('list-commands', '-F', '#{command_list_name}')).Text -split "`r?`n" | Where-Object { $_ -match '^[a-z-]+$' })
    Check ($names.Count -ge 80) "the default mode lists its commands ($($names.Count))" ($names -join ',')
    $last = @('detach-client', 'lock-server', 'lock-session', 'lock-client', 'suspend-client', 'kill-session', 'kill-server')
    $order = @($names | Where-Object { $last -notcontains $_ }) + @($last | Where-Object { $names -contains $_ })
    foreach ($name in $order) {
        foreach ($mode in 'shared', 'default') {
            Ensure-Session $mode
            $r = Invoke-Psmux $mode @($name)
            if ($r.Text -match 'unknown command') {
                if ($mode -eq 'shared') { $unknownShared += $name } else { $unknownDefault += $name }
            }
        }
        # The same name as a line on a session's listener (a script, the
        # source job): the router's own answer, with no CLI in between.
        Ensure-Session 'shared'
        if ($last -notcontains $name -and $name -notmatch '^(attach-session|new-session|start-server)$') {
            $reply = Send-Line 'S' $name
            if ($reply -match 'unknown command') { $unknownSharedLine += $name }
        }
    }
    $gapsCli = @($unknownShared | Where-Object { $unknownDefault -notcontains $_ } | Sort-Object -Unique)
    $gapsLine = @($unknownSharedLine | Where-Object { $unknownDefault -notcontains $_ } | Sort-Object -Unique)
    $gaps = @($gapsCli + $gapsLine | Sort-Object -Unique)
    Write-Host "`n  unknown in the default mode : $($unknownDefault -join ', ')"
    Write-Host "  unknown in shared, CLI      : $($gapsCli -join ', ')"
    Write-Host "  unknown in shared, line     : $($gapsLine -join ', ')"
    if (-not $ListOnly) {
        $new = @($gaps | Where-Object { $KnownGaps -notcontains $_ })
        $fixed = @($KnownGaps | Where-Object { $gaps -notcontains $_ -and $names -contains $_ })
        Check ($new.Count -eq 0) "no command is unknown in shared mode beyond the documented gaps" ($new -join ', ')
        Check ($fixed.Count -eq 0) "every documented gap is still a gap (update the list and the doc when one is fixed)" ($fixed -join ', ')
    }

    # The commands this round lets through, run as lines on a session's
    # listener in both modes: the same reply, the same state after.
    Write-Host "`n-- newly served commands: shared against default --" -ForegroundColor Yellow
    foreach ($mode in 'shared', 'default') {
        [void](Invoke-Psmux $mode @('kill-server'))
        Start-Sleep -Milliseconds 300
        [void](Invoke-Psmux $mode @('new-session', '-d', '-s', 'P', '-x', '100', '-y', '30'))
        [void](Invoke-Psmux $mode @('split-window', '-d', '-t', '=P:0'))
    }
    $zoomFile = Join-Path $data 'zoom.conf'
    Set-Content $zoomFile 'resize-pane -Z' -Encoding ASCII
    $probes = @(
        @('resize-pane -Z', '#{window_zoomed_flag}'),
        @('resizep -Z', '#{window_zoomed_flag}'),
        @('resize-pane -t :.0 -x 40', '#{pane_width}'),
        @("source-file '$zoomFile'", '#{window_zoomed_flag}'),
        @("source-file '$zoomFile'", '#{window_zoomed_flag}'),
        @('clock-mode', '#{pane_mode}'),
        @('send-keys -t :.0 q', '#{pane_mode}'),
        @('send-prefix', '#{pane_mode}'),
        @('display-panes', '#{pane_mode}'),
        @('command-prompt -p x "display hi"', '#{pane_mode}'),
        @('choose-tree', '#{pane_mode}'),
        @('choose-client', '#{pane_mode}'),
        @('list-commands', '#{session_name}'),
        @('lscm -F "#{command_list_name}"', '#{session_name}'),
        @('has -t P', '#{session_name}')
    )
    foreach ($pr in $probes) {
        $line = $pr[0]; $fmt = $pr[1]
        $rs = Send-Line 'P' $line $nsShared
        $rd = Send-Line 'P' $line $nsDefault
        Start-Sleep -Milliseconds 300
        $ss = (Invoke-Psmux 'shared' @('display', '-p', '-t', '=P:0.0', $fmt)).Text
        $sd = (Invoke-Psmux 'default' @('display', '-p', '-t', '=P:0.0', $fmt)).Text
        Check ($rs -notmatch 'unknown command' -and $rs.Trim() -eq $rd.Trim()) "'$line' answers as in the default mode" "shared '$($rs.Trim())' default '$($rd.Trim())'"
        Check ($ss -eq $sd) "and leaves $fmt as the default mode does" "shared '$ss' default '$sd'"
    }
} finally {
    foreach ($mode in 'shared', 'default') { [void](Invoke-Psmux $mode @('kill-server')) }
    Start-Sleep -Milliseconds 500
    foreach ($k in $saved.Keys) {
        if ($null -eq $saved[$k]) { Remove-Item "Env:\$k" -EA SilentlyContinue } else { Set-Item "Env:\$k" $saved[$k] }
    }
    Remove-Item -Recurse -Force $data -EA SilentlyContinue
}

$keepData = $env:PSMUX_DATA_DIR; $keepMode = $env:PSMUX_SERVER_MODE
Remove-Item Env:\PSMUX_DATA_DIR -EA SilentlyContinue
Remove-Item Env:\PSMUX_SERVER_MODE -EA SilentlyContinue
$defaultAfter = (& $Exe ls 2>&1 | Out-String).Trim()
if ($keepData) { $env:PSMUX_DATA_DIR = $keepData }
if ($keepMode) { $env:PSMUX_SERVER_MODE = $keepMode }
Check ($defaultAfter -eq $defaultBefore) "the default namespace is unchanged" "'$defaultBefore' -> '$defaultAfter'"

Write-Host "`n=== Results ===" -ForegroundColor Cyan
Write-Host "  Passed: $($script:Passed)"
Write-Host "  Failed: $($script:Failed)"
exit $script:Failed

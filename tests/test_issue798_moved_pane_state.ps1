# #798 round 24: what a pane carries when it moves to another session of one
# shared server (PSMUX_SERVER_MODE=shared), and the -CC notifications for
# windows of other sessions.
#
# 1. A psmux command run INSIDE a moved pane with no -t names the session
#    that holds the pane now (tmux: the client resolves the current pane from
#    TMUX_PANE, cmd-find.c cmd_find_from_client / cmd_find_current_client).
#    Before: the CLI took the session from $TMUX, which still named the
#    session the pane started in.
# 2. pipe-pane and copy mode of a moved pane go with it (tmux keeps both on
#    the pane: wp->pipe_fd, wp->modes). Before: they stayed in the source
#    session's state.
# 3. A -CC client hears %unlinked-window-add, %unlinked-window-renamed and
#    %unlinked-window-close for windows of the OTHER sessions of its server
#    (tmux control-notify.c control_window_linked_cb and friends).
#
# Isolation: unique -L names, a private PSMUX_DATA_DIR, -CC clients by PID,
# cleanup only with -L <ns> kill-server. The default namespace is checked
# unchanged at the end.
param([string]$Exe = $(if ($env:PSMUX_TEST_EXE) { $env:PSMUX_TEST_EXE } elseif ($env:PSMUX_TEST_BIN) { $env:PSMUX_TEST_BIN } else { (Get-Command psmux -EA Stop).Source }))

$ErrorActionPreference = "Continue"
$script:Passed = 0
$script:Failed = 0
function Write-Pass($m) { Write-Host "  [PASS] $m" -ForegroundColor Green; $script:Passed++ }
function Write-Fail($m) { Write-Host "  [FAIL] $m" -ForegroundColor Red; $script:Failed++ }
function Check($ok, $m, $detail) { if ($ok) { Write-Pass $m } else { Write-Fail "$m ($detail)" } }
$Exe = (Resolve-Path $Exe).Path

$saved = @{ PSMUX_DATA_DIR = $env:PSMUX_DATA_DIR; PSMUX_SERVER_MODE = $env:PSMUX_SERVER_MODE; PSMUX_CONFIG_FILE = $env:PSMUX_CONFIG_FILE; PSMUX_RUN_NOPAUSE = $env:PSMUX_RUN_NOPAUSE }
foreach ($v in 'TMUX', 'TMUX_PANE', 'PSMUX_TARGET_SESSION', 'PSMUX_SESSION_NAME', 'SHELL') { Remove-Item "Env:\$v" -EA SilentlyContinue }
Remove-Item Env:\PSMUX_DATA_DIR -EA SilentlyContinue
Remove-Item Env:\PSMUX_SERVER_MODE -EA SilentlyContinue
$defaultBefore = (& $Exe ls 2>&1 | Out-String).Trim()

$tag = Get-Random
$ns = "r24mp$tag"; $nsd = "r24md$tag"
$data = Join-Path $env:TEMP "psmux_$ns"
$files = Join-Path $data 'files'
New-Item -ItemType Directory $files -Force | Out-Null
$env:PSMUX_DATA_DIR = $data
$env:PSMUX_RUN_NOPAUSE = "1"
$cfg = Join-Path $data 'startup.conf'
Set-Content -Path $cfg -Value @('set -g default-shell cmd.exe', 'set -g display-time 60000') -Encoding ASCII
$env:PSMUX_CONFIG_FILE = $cfg

function P { $env:PSMUX_SERVER_MODE = "shared"; & $Exe -L $ns @args 2>&1 }
function D { Remove-Item Env:\PSMUX_SERVER_MODE -EA SilentlyContinue; & $Exe -L $nsd @args 2>&1 }
function One { ((P @args) -join "`n").Trim() }
function DOne { ((D @args) -join "`n").Trim() }
function Wins($s) { ((P list-windows -t "=$s" -F '#{window_index}:#{window_id}:#{window_name}') -join ' ').Trim() }
function Panes($t) { ((P list-panes -t $t -F '#{pane_id}') -join ' ').Trim() }
function Has($s) { P has-session -t "=$s" | Out-Null; $LASTEXITCODE -eq 0 }
function WaitFor([scriptblock]$cond, [int]$ms = 6000) {
    $sw = [Diagnostics.Stopwatch]::StartNew()
    while ($sw.ElapsedMilliseconds -lt $ms) { if (& $cond) { return $true }; Start-Sleep -Milliseconds 100 }
    return $false
}
function Txt($f) { $t = Get-Content $f -Raw -EA SilentlyContinue; if ($t) { $t.Trim() } else { '' } }
function Two($s) {
    P new-session -d -s $s -x 120 -y 30 | Out-Null
    [void](WaitFor { Has $s })
    P split-window -d -t "=${s}:0" | Out-Null
    P new-window -d -t "=${s}:1" | Out-Null
}
function One-Window($s) {
    P new-session -d -s $s -x 120 -y 30 | Out-Null
    [void](WaitFor { Has $s })
}
# Type a psmux command into pane $target (cmd.exe) and wait for its output file.
function InPane($target, [string]$cmdArgs, [string]$name) {
    $f = Join-Path $files "$name.txt"
    Remove-Item $f -EA SilentlyContinue
    P send-keys -t $target "`"$Exe`" $cmdArgs > `"$f`" 2>&1 & echo __END__>> `"$f`"" Enter | Out-Null
    [void](WaitFor { (Txt $f) -match '__END__' } 8000)
    ((Txt $f) -replace '__END__', '').Trim()
}

Add-Type -TypeDefinition @"
public class R24MovedReader {
    readonly System.Text.StringBuilder buf = new System.Text.StringBuilder();
    public R24MovedReader(System.Diagnostics.Process p) {
        var t = new System.Threading.Thread(() => {
            string l;
            while ((l = p.StandardOutput.ReadLine()) != null) { lock (buf) { buf.AppendLine(l); } }
        });
        t.IsBackground = true;
        t.Start();
    }
    public string Text() { lock (buf) { return buf.ToString(); } }
}
"@
function Start-CC($s) {
    $psi = New-Object System.Diagnostics.ProcessStartInfo $Exe
    $psi.Arguments = "-L $ns -CC attach -t =$s"
    $psi.UseShellExecute = $false; $psi.RedirectStandardInput = $true; $psi.RedirectStandardOutput = $true; $psi.CreateNoWindow = $true
    $psi.Environment['PSMUX_SERVER_MODE'] = 'shared'
    $pr = [System.Diagnostics.Process]::Start($psi)
    $rd = [R24MovedReader]::new($pr)
    [void](WaitFor { $rd.Text() -match '%session-changed' } 8000)
    @{ Proc = $pr; Reader = $rd }
}
function Stop-CC($c) {
    if (-not $c) { return }
    try { $c.Proc.StandardInput.Close() } catch { }
    if (-not $c.Proc.WaitForExit(3000)) { Stop-Process -Id $c.Proc.Id -Force -EA SilentlyContinue }
}
function Since($c, $mark) { $c.Reader.Text().Substring($mark) }
function Flat($s) { $s -replace "`r?`n", ' | ' }

Write-Host "`n=== #798 round 24: a moved pane's session, pipe-pane, copy mode; -CC unlinked window notifications ===" -ForegroundColor Cyan
$ccA = $null; $ccB = $null
try {
    Write-Host "`n-- a command typed in a moved pane, no -t --" -ForegroundColor Yellow
    Two 'A'; Two 'B'
    # psmux answers a command with no -t from the session's current window
    # and pane in both modes (the default mode does the same for a pane that
    # never moved), so what is checked here is the SESSION.
    $p = ((Panes '=A:0') -split ' ')[1]
    $o = InPane $p 'display -p "#{session_name}"' 'before'
    Check ($o -eq 'A') "before the move the pane answers A" "'$o'"
    P join-pane -d -s "=A:0.1" -t '=B:0' | Out-Null
    Check ((Panes '=B:0') -match [regex]::Escape($p)) "join-pane moved $p into B:0" "B:0 $(Panes '=B:0')"
    $want = One display -p -t '=B' '#{session_name}|#{window_index}|#{pane_id}'
    $o = InPane $p 'display -p "#{session_name}|#{window_index}|#{pane_id}"' 'joined'
    Check ($o -eq $want) "display -p in the joined pane answers for B ($want), as tmux does from TMUX_PANE" "'$o'"
    $o = InPane $p 'new-window -d -n fromjoined -P -F "#{session_name}"' 'joinednw'
    Check ($o -eq 'B' -and (Wins 'B') -match ':fromjoined' -and (Wins 'A') -notmatch ':fromjoined') "new-window with no -t from the joined pane lands in B" "'$o' A $(Wins 'A') B $(Wins 'B')"
    $o = InPane $p 'rename-window -t :0 joinedwin' 'joinedren'
    Check ((One display -p -t '=B:0' '#{window_name}') -eq 'joinedwin' -and (Wins 'A') -notmatch ':joinedwin') "rename-window -t :0 from the joined pane renames B:0, not A:0" "'$o' A $(Wins 'A') B $(Wins 'B')"
    $o = InPane $p 'display -p "#{session_name}" ; display -p "#{session_name}"' 'joinedlist'
    Check ($o -replace "`r?`n", ' ' -eq 'B B') "a command list typed in the joined pane runs in B" "'$o'"

    $wid = One display -p -t '=A:1' '#{window_id}'
    $mp = Panes '=A:1'
    P move-window -d -s '=A:1' -t '=B:5' | Out-Null
    Check ((One display -p -t '=B:5' '#{window_id}') -eq $wid) "move-window moved $wid to B:5" (Wins 'B')
    $o = InPane $mp 'display -p "#{session_name}"' 'movedwin'
    Check ($o -eq 'B') "display -p in a pane of the moved window answers B" "'$o'"
    $o = InPane $mp 'display -p -t :5 "#{window_id}"' 'movedwin5'
    Check ($o -eq $wid) "-t :5 from that pane names B:5 ($wid)" "'$o'"

    One-Window 'E'
    $ep = Panes '=E:0'
    P move-window -d -s '=E:0' -t '=B:7' | Out-Null
    Check (-not (Has 'E')) "E's only window moved away, so E ended" ""
    One-Window 'Z'
    $o = InPane $ep 'display -p "#{session_name}"' 'orphan'
    Check ($o -eq 'B') "the pane whose first session ended answers B (not the newest session Z)" "'$o'"
    P kill-session -t '=Z' | Out-Null

    $o = InPane ((Panes '=A:0') -split ' ')[0] 'display -p "#{session_name}"' 'stayed'
    Check ($o -eq 'A') "a pane that never moved still answers A" "'$o'"
    $o = InPane ((Panes '=B:0') -split ' ')[0] 'display -p "#{session_name}"' 'native'
    Check ($o -eq 'B') "B's own pane answers B" "'$o'"

    Write-Host "`n-- pipe-pane goes with the pane --" -ForegroundColor Yellow
    Two 'C'
    $cp = ((Panes '=C:0') -split ' ')[1]
    $log = Join-Path $files 'pipe.log'
    P pipe-pane -t $cp "cat >> '$log'" | Out-Null
    P send-keys -t $cp "echo PIPE_BEFORE_$tag" Enter | Out-Null
    Check (WaitFor { (Txt $log) -match "PIPE_BEFORE_$tag" }) "the pipe gets the pane's output before the move" (Txt $log)
    P join-pane -d -s $cp -t '=B:0' | Out-Null
    Check ((Panes '=B:0') -match [regex]::Escape($cp)) "$cp moved to B:0" (Panes '=B:0')
    P send-keys -t $cp "echo PIPE_AFTER_$tag" Enter | Out-Null
    Check (WaitFor { (Txt $log) -match "PIPE_AFTER_$tag" }) "the pipe still gets the pane's output after the move" (Txt $log)
    P pipe-pane -t $cp | Out-Null
    Start-Sleep -Milliseconds 500
    P send-keys -t $cp "echo PIPE_CLOSED_$tag" Enter | Out-Null
    Start-Sleep -Milliseconds 1500
    Check ((Txt $log) -notmatch "PIPE_CLOSED_$tag") "pipe-pane -t the moved pane in B closes its pipe" (Txt $log)
    P send-keys -t ((Panes '=C:0') -split ' ')[0] "echo PIPE_OTHER_$tag" Enter | Out-Null
    Start-Sleep -Milliseconds 1000
    Check ((Txt $log) -notmatch "PIPE_OTHER_$tag") "C's own pane was never piped" (Txt $log)

    One-Window 'M'
    $mpn = Panes '=M:0'
    $log2 = Join-Path $files 'pipe2.log'
    P pipe-pane -t $mpn "cat >> '$log2'" | Out-Null
    P send-keys -t $mpn "echo LONE_BEFORE_$tag" Enter | Out-Null
    Check (WaitFor { (Txt $log2) -match "LONE_BEFORE_$tag" }) "M's only pane is piped" (Txt $log2)
    P move-window -d -s '=M:0' -t '=B:' | Out-Null
    Check (-not (Has 'M')) "its window moved to B and M ended" ""
    P send-keys -t $mpn "echo LONE_AFTER_$tag" Enter | Out-Null
    Check (WaitFor { (Txt $log2) -match "LONE_AFTER_$tag" }) "the pipe outlives the session the pane left" (Txt $log2)
    P pipe-pane -t $mpn | Out-Null

    Write-Host "`n-- clock mode goes with the pane --" -ForegroundColor Yellow
    Two 'N'
    $np = ((Panes '=N:0') -split ' ')[1]
    P clock-mode -t $np | Out-Null
    Check ((One display -p -t $np '#{pane_mode}') -eq 'clock-mode') "a parked pane in clock mode in N" "'$(One display -p -t $np '#{pane_mode}')'"
    P join-pane -d -s $np -t '=B:0' | Out-Null
    Check ((One display -p -t $np '#{session_name}|#{pane_mode}') -eq 'B|clock-mode') "after the move to B it is still in clock mode" "'$(One display -p -t $np '#{session_name}|#{pane_mode}')'"
    $n0 = Panes '=N:0'
    P select-pane -t $n0 | Out-Null
    Check ((One display -p -t '=N' '#{pane_mode}') -eq '') "N's own pane is not in clock mode" "'$(One display -p -t '=N' '#{pane_mode}')'"

    Write-Host "`n-- copy mode goes with the pane --" -ForegroundColor Yellow
    Two 'F'
    $fp = ((Panes '=F:0') -split ' ')[1]
    P copy-mode -t $fp | Out-Null
    Check ((One display -p -t $fp '#{pane_in_mode}') -eq '1') "a parked (inactive) pane in copy mode in F" "'$(One display -p -t $fp '#{pane_in_mode}')'"
    P join-pane -d -s $fp -t '=B:0' | Out-Null
    Check ((Panes '=B:0') -match [regex]::Escape($fp)) "$fp moved to B:0" (Panes '=B:0')
    Check ((One display -p -t $fp '#{pane_in_mode}|#{pane_mode}') -eq '1|copy-mode') "after the move it is still in copy mode" "'$(One display -p -t $fp '#{pane_in_mode}|#{pane_mode}')'"
    P send-keys -t $fp -X cancel | Out-Null
    Check (WaitFor { (One display -p -t $fp '#{pane_in_mode}') -eq '0' }) "send-keys -X cancel in B leaves copy mode" "'$(One display -p -t $fp '#{pane_in_mode}')'"
    P send-keys -t $fp "echo COPY_DONE_$tag" Enter | Out-Null
    # B:0 holds several panes by now, so the pane is a few rows tall: read
    # its history too.
    Check (WaitFor { ((P capture-pane -p -S -100 -t $fp) -join "`n") -match "(?m)^COPY_DONE_$tag" } 6000) "and the pane takes input again" ((P capture-pane -p -S -100 -t $fp | Select-Object -Last 3) -join ' | ')

    $gp = ((Panes '=F:0') -split ' ')[0]
    P copy-mode -t $gp | Out-Null
    Check ((One display -p -t $gp '#{pane_in_mode}') -eq '1') "F's active pane in copy mode" ""
    P join-pane -d -s $gp -t '=B:5' | Out-Null
    Check ((One display -p -t $gp '#{session_name}|#{pane_in_mode}') -eq 'B|1') "the active pane joined into B is still in copy mode" "'$(One display -p -t $gp '#{session_name}|#{pane_in_mode}')'"
    Check ((One display -p -t '=F' '#{pane_in_mode}') -eq '0') "F's pane that is current now is not in copy mode" "'$(One display -p -t '=F' '#{pane_id} #{pane_in_mode}')'"

    Two 'G'
    $hp = ((Panes '=G:0') -split ' ')[1]
    P copy-mode -t $hp | Out-Null
    P move-window -d -s '=G:0' -t '=B:9' | Out-Null
    Check ((One display -p -t $hp '#{session_name}|#{pane_in_mode}') -eq 'B|1') "a parked copy mode in a moved window stays on" "'$(One display -p -t $hp '#{session_name}|#{pane_in_mode}')'"

    Write-Host "`n-- -CC: windows of other sessions --" -ForegroundColor Yellow
    Two 'H'; Two 'J'
    $ccA = Start-CC 'H'; $ccB = Start-CC 'J'
    $mA = $ccA.Reader.Text().Length; $mB = $ccB.Reader.Text().Length
    $nw = One new-window -d -t '=J:4' -P -F '#{window_id}'; $n = $nw.TrimStart('@')
    Check (WaitFor { (Since $ccB $mB) -match "%window-add @$n\b" }) "J's client hears %window-add $nw" (Flat (Since $ccB $mB))
    Check (WaitFor { (Since $ccA $mA) -match "%unlinked-window-add @$n\b" }) "H's client hears %unlinked-window-add $nw (tmux)" (Flat (Since $ccA $mA))
    Check ((Since $ccA $mA) -notmatch "(?m)^%window-add @$n\b") "and not %window-add" (Flat (Since $ccA $mA))
    P rename-window -t '=J:4' r24ren | Out-Null
    Check (WaitFor { (Since $ccA $mA) -match "%unlinked-window-renamed @$n r24ren" }) "H's client hears %unlinked-window-renamed $nw r24ren" (Flat (Since $ccA $mA))
    Check (WaitFor { (Since $ccB $mB) -match "%window-renamed @$n r24ren" }) "J's client hears %window-renamed $nw r24ren" (Flat (Since $ccB $mB))
    P kill-window -t '=J:4' | Out-Null
    Check (WaitFor { (Since $ccA $mA) -match "%unlinked-window-close @$n\b" }) "H's client hears %unlinked-window-close $nw" (Flat (Since $ccA $mA))
    Check (WaitFor { (Since $ccB $mB) -match "%window-close @$n\b" }) "J's client hears %window-close $nw" (Flat (Since $ccB $mB))
    $mA = $ccA.Reader.Text().Length; $mB = $ccB.Reader.Text().Length
    $own = One new-window -d -t '=H:6' -P -F '#{window_id}'; $o6 = $own.TrimStart('@')
    Check (WaitFor { (Since $ccA $mA) -match "%window-add @$o6\b" }) "H's own new window: %window-add $own" (Flat (Since $ccA $mA))
    Check (WaitFor { (Since $ccB $mB) -match "%unlinked-window-add @$o6\b" }) "J's client hears %unlinked-window-add $own" (Flat (Since $ccB $mB))
    Check ((Since $ccA $mA) -notmatch "%unlinked-window-add @$o6\b") "H does not hear its own window as unlinked" (Flat (Since $ccA $mA))
    $mA = $ccA.Reader.Text().Length
    One-Window 'K'
    $kw = One display -p -t '=K:0' '#{window_id}'; $k = $kw.TrimStart('@')
    Check (WaitFor { (Since $ccA $mA) -match "%unlinked-window-add @$k\b" }) "a new session K: H hears %unlinked-window-add $kw" (Flat (Since $ccA $mA))
    $mA = $ccA.Reader.Text().Length
    P kill-session -t '=K' | Out-Null
    Check (WaitFor { (Since $ccA $mA) -match "%unlinked-window-close @$k\b" }) "kill-session K: H hears %unlinked-window-close $kw" (Flat (Since $ccA $mA))

    Write-Host "`n-- the default mode (one session per server) --" -ForegroundColor Yellow
    D new-session -d -s A -x 120 -y 30 | Out-Null
    [void](WaitFor { D has-session -t '=A' | Out-Null; $LASTEXITCODE -eq 0 })
    $o = DOne display -p -t '=A' '#{session_name}'
    Check ($o -eq 'A') "default mode still answers as before" "'$o'"
} finally {
    Stop-CC $ccA; Stop-CC $ccB
    P kill-server | Out-Null
    D kill-server | Out-Null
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

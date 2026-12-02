# #798 stage 3: session groups (`new-session -t`) in the shared server, with a
# control mode (-CC) client and an attached TUI client on grouped sessions.
#
# tmux parity (session.c session_group_*, cmd-new-session.c, server-fn.c):
#   * new-session -t A joins A's group (made and named after A when it has
#     none); without -s the new session is named <group>-<id>
#   * the members share one window list: same windows, same window ids, same
#     panes; a window made or killed in one member is made or killed in all
#   * each member has its own current window and last window
#   * kill-session of one member leaves the others with all the windows
#   * when the windows run out, every member of the group ends
#   * -t naming no session joins (or starts) the group of that name
#   * list-sessions shows "(group NAME)"; session_grouped, session_group,
#     session_group_size, session_group_list, session_group_attached
#   * two clients, one per member, look at different windows independently,
#     a -CC control client included
#
# Isolation: a unique -L name, a private PSMUX_DATA_DIR, an empty config;
# cleanup only with `-L <ns> kill-server` and the processes this suite
# started, by PID.
# Pass -Exe or set PSMUX_TEST_EXE (PSMUX_TEST_BIN is honoured too).
param([string]$Exe = $(if ($env:PSMUX_TEST_EXE) { $env:PSMUX_TEST_EXE } elseif ($env:PSMUX_TEST_BIN) { $env:PSMUX_TEST_BIN } else { (Get-Command psmux -EA Stop).Source }))

$ErrorActionPreference = "Continue"
$script:Passed = 0
$script:Failed = 0
function Write-Pass($m) { Write-Host "  [PASS] $m" -ForegroundColor Green; $script:Passed++ }
function Write-Fail($m) { Write-Host "  [FAIL] $m" -ForegroundColor Red; $script:Failed++ }
function Check($ok, $m, $detail) { if ($ok) { Write-Pass $m } else { Write-Fail "$m ($detail)" } }

$saved = @{ PSMUX_DATA_DIR = $env:PSMUX_DATA_DIR; PSMUX_SERVER_MODE = $env:PSMUX_SERVER_MODE; PSMUX_CONFIG_FILE = $env:PSMUX_CONFIG_FILE; PSMUX_RUN_NOPAUSE = $env:PSMUX_RUN_NOPAUSE }
foreach ($v in 'TMUX', 'TMUX_PANE', 'PSMUX_TARGET_SESSION', 'PSMUX_SESSION_NAME') { Remove-Item "Env:\$v" -EA SilentlyContinue }
Remove-Item Env:\PSMUX_DATA_DIR -EA SilentlyContinue
Remove-Item Env:\PSMUX_SERVER_MODE -EA SilentlyContinue
$defaultBefore = (& $Exe ls 2>&1 | Out-String).Trim()

$tag = Get-Random
$NS = "r20shg$tag"
$data = Join-Path $env:TEMP "psmux_r20shg$tag"
New-Item -ItemType Directory $data -Force | Out-Null
$env:PSMUX_DATA_DIR = $data
$env:PSMUX_RUN_NOPAUSE = "1"
$env:PSMUX_SERVER_MODE = "shared"
$empty = Join-Path $data "empty.conf"
"" | Set-Content $empty
$env:PSMUX_CONFIG_FILE = $empty

function P { & $Exe -L $NS @args 2>&1 }
function One { ((P @args) -join "`n").Trim() }
function Wins($s) { One list-windows -t $s -F '#{window_index}:#{window_name}:#{window_id}' }
function Cur($s) { One display-message -p -t "${s}:" '#{window_index}' }
function Sessions { ((P list-sessions -F '#{session_name}') | Sort-Object) -join ',' }
function Has($s) { P has-session -t "=$s" | Out-Null; $LASTEXITCODE -eq 0 }
function WaitFor([scriptblock]$cond, [int]$ms = 6000) {
    $sw = [Diagnostics.Stopwatch]::StartNew()
    while ($sw.ElapsedMilliseconds -lt $ms) { if (& $cond) { return $true }; Start-Sleep -Milliseconds 100 }
    return $false
}

Add-Type -TypeDefinition @"
public class R20CCReader {
    readonly System.Text.StringBuilder buf = new System.Text.StringBuilder();
    public R20CCReader(System.Diagnostics.Process p) {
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

$started = @()
function Start-CC($session) {
    $psi = New-Object System.Diagnostics.ProcessStartInfo $Exe
    $psi.Arguments = "-L $NS -CC attach -t $session"
    $psi.UseShellExecute = $false
    $psi.RedirectStandardInput = $true
    $psi.RedirectStandardOutput = $true
    $psi.CreateNoWindow = $true
    $p = [System.Diagnostics.Process]::Start($psi)
    $script:started += $p
    [pscustomobject]@{ P = $p; R = [R20CCReader]::new($p) }
}
function CCSend($cc, $line) { $cc.P.StandardInput.WriteLine($line); $cc.P.StandardInput.Flush() }

Write-Host "`n=== #798 stage 3: session groups in the shared server ===" -ForegroundColor Cyan
try {
    # ---------------- create ----------------
    P new-session -d -s a -n first -x 120 -y 30 | Out-Null
    P new-window -d -t a: -n second | Out-Null
    P new-session -d -s z -x 120 -y 30 | Out-Null   # keeps the server up at the end
    $o = One new-session -d -t a -s b; $rc = $LASTEXITCODE
    Check ($rc -eq 0) "new-session -d -t a -s b succeeds" "rc=$rc $o"
    $o = One new-session -d -t a -P -F '#{session_name}'; $rc = $LASTEXITCODE
    Check ($rc -eq 0 -and $o -match '^a-\d+$') "new-session -t a without -s is named a-<id>, as tmux" "rc=$rc '$o'"
    $auto = $o
    $autoId = One display-message -p -t "${auto}:" '#{session_id}'
    Check ("a-" + ($autoId -replace '^\$', '') -eq $auto) "and <id> is its own session id" "$auto vs $autoId"
    Check ((Sessions) -eq (@('a', $auto, 'b', 'z') | Sort-Object) -join ',') "ls lists a, b, $auto and z" (Sessions)

    # ---------------- one process, own files ----------------
    $pids = @('a', 'b', $auto, 'z' | ForEach-Object { One display-message -p -t "${_}:" '#{pid}' })
    Check ($pids[0] -and @($pids | Select-Object -Unique).Count -eq 1) "every session, grouped or not, is in the one shared server" ($pids -join ',')
    $pa = (Get-Content (Join-Path $data "${NS}__a.port") -Raw).Trim()
    $pb = (Get-Content (Join-Path $data "${NS}__b.port") -Raw).Trim()
    Check ($pa -and $pb -and $pa -ne $pb) "b has its own registry port, like any session" "a=$pa b=$pb"

    # ---------------- list-sessions and group formats ----------------
    $ls = (P ls) -join "`n"
    Check (($ls -split "`n" | Where-Object { $_ -match '^(a|b|a-\d+): 2 windows .*\(group a\)' }).Count -eq 3) "ls shows '(group a)' for all three members with 2 windows each" $ls
    Check ($ls -match '(?m)^z: 1 windows \(created [^)]*\)$') "an ungrouped session shows no group" $ls
    $f = One ls -F '#{session_name}|#{session_grouped}|#{session_group}|#{session_group_size}|#{session_group_list}' -f '#{==:#{session_name},b}'
    Check ($f -eq "b|1|a|3|a,b,$auto") "ls -F: grouped=1 group=a size=3 list=a,b,$auto" $f
    $f = One display-message -p -t b: '#{session_group_size} #{session_group_list} #{session_group_attached}'
    Check ($f -eq "3 a,b,$auto 0") "display-message expands the group formats too" $f
    $f = One display-message -p -t z: '#{session_grouped}:#{session_group}:#{session_group_size}'
    Check ($f -eq '0::0') "an ungrouped session keeps the ungrouped values" $f

    # ---------------- shared windows ----------------
    $wa = Wins 'a'; $wb = Wins 'b'; $wc = Wins $auto
    Check ($wa -eq $wb -and $wb -eq $wc -and $wa -match '0:first:@\d+\n1:second:@\d+') "all members show the same windows with the same ids" "a=[$wa] b=[$wb]"
    $pa0 = One display-message -p -t a:0 '#{pane_id}'; $pb0 = One display-message -p -t b:0 '#{pane_id}'
    Check ($pa0 -and $pa0 -eq $pb0) "and the same panes" "a:0=$pa0 b:0=$pb0"
    P send-keys -t b:0 'echo GRPMARK_798' Enter | Out-Null
    Check (WaitFor { ((P capture-pane -p -t a:0) -join "`n") -match 'GRPMARK_798' }) "keys sent through b are seen in a's pane" ""

    # ---------------- independent current window ----------------
    Check ((Cur 'a') -eq '0' -and (Cur 'b') -eq '0' -and (Cur $auto) -eq '0') "every member starts on the first window" "a=$(Cur 'a') b=$(Cur 'b')"
    P select-window -t b:1 | Out-Null
    Check ((Cur 'b') -eq '1') "select-window -t b:1 moves b" (Cur 'b')
    Check ((Cur 'a') -eq '0' -and (Cur $auto) -eq '0') "and leaves a and $auto where they were" "a=$(Cur 'a') $auto=$(Cur $auto)"
    $lw = One display-message -p -t b: '#{window_last_flag}'
    P last-window -t b | Out-Null
    Check ((Cur 'b') -eq '0' -and (Cur 'a') -eq '0') "last-window -t b goes back in b only" "b=$(Cur 'b') a=$(Cur 'a')"

    # ---------------- new-window / kill-window propagate ----------------
    P new-window -d -t b: -n third | Out-Null
    $wa = Wins 'a'; $wb = Wins 'b'; $wc = Wins $auto
    Check ($wa -match '2:third' -and $wa -eq $wb -and $wb -eq $wc) "new-window in b appears in every member" "a=[$wa]"
    P select-window -t "${auto}:2" | Out-Null
    P new-window -t a: -n fourth | Out-Null
    Check ((Cur 'a') -eq '3') "new-window without -d in a moves a to it" (Cur 'a')
    Check ((Cur $auto) -eq '2' -and (Cur 'b') -eq '0') "the others stay on their own windows" "$auto=$(Cur $auto) b=$(Cur 'b')"
    $thirdId = One display-message -p -t a:2 '#{window_id}'
    P kill-window -t "a:$thirdId" | Out-Null
    $wb = Wins 'b'
    Check ($wb -notmatch 'third' -and $wb -eq (Wins 'a')) "kill-window in a removes it from every member" "b=[$wb]"
    Check ((One display-message -p -t "${auto}:" '#{window_name}') -eq 'first') "$auto, whose window was killed, moved to its last window (tmux session_last)" (One display-message -p -t "${auto}:" '#{window_name}')
    P select-window -t b:1 | Out-Null
    P kill-window -t a:fourth | Out-Null
    Check ((Cur 'a') -eq '0' -or (Cur 'a') -eq '1') "a, whose current window was killed, is on a window that exists" (Cur 'a')
    Check ((One display-message -p -t b: '#{window_name}') -eq 'second') "b stays on its window, second" (One display-message -p -t b: '#{window_name}')

    # ---------------- control mode clients on two members ----------------
    $ccA = Start-CC 'a'
    $ccB = Start-CC 'b'
    Check (WaitFor { $ccA.R.Text() -match '%session-changed \$\d+ a' }) "-CC attach -t a gets %session-changed for a" ($ccA.R.Text())
    Check (WaitFor { $ccB.R.Text() -match '%session-changed \$\d+ b' }) "-CC attach -t b gets %session-changed for b" ($ccB.R.Text())
    CCSend $ccA "select-window -t :0"
    CCSend $ccB "select-window -t :1"
    CCSend $ccA "display-message -p 'CCA=#{session_name}:#{window_index}'"
    CCSend $ccB "display-message -p 'CCB=#{session_name}:#{window_index}'"
    Check (WaitFor { $ccA.R.Text() -match 'CCA=a:0' }) "control client of a switches a to window 0" (($ccA.R.Text() -split "`n" | Select-Object -Last 6) -join ' / ')
    Check (WaitFor { $ccB.R.Text() -match 'CCB=b:1' }) "control client of b switches b to window 1, independently" (($ccB.R.Text() -split "`n" | Select-Object -Last 6) -join ' / ')
    Check ((Cur 'a') -eq '0' -and (Cur 'b') -eq '1') "the CLI sees the two windows the control clients chose" "a=$(Cur 'a') b=$(Cur 'b')"
    $p1 = One display-message -p -t b:1 '#{pane_id}'
    P send-keys -t b:1 'echo CCOUT_798' Enter | Out-Null
    Check (WaitFor { $ccA.R.Text() -match "%output $p1 .*CCOUT_798" } 8000) "a pane of the shared window sends %output to a's control client" $p1
    Check (WaitFor { $ccB.R.Text() -match "%output $p1 .*CCOUT_798" } 8000) "and to b's control client" $p1
    P new-window -d -t "${auto}:" -n fromauto | Out-Null
    $newId = One display-message -p -t "${auto}:fromauto" '#{window_id}'
    Check (WaitFor { $ccA.R.Text() -match "%window-add $newId" }) "a window made in a third member is announced to a's control client" $newId
    Check (WaitFor { $ccB.R.Text() -match "%window-add $newId" }) "and to b's" $newId
    CCSend $ccB "list-sessions -F '#{session_name}=#{session_group_size}'"
    Check (WaitFor { $ccB.R.Text() -match 'b=3' }) "list-sessions from a control client shows the group size" ""

    # ---------------- an attached TUI client per member ----------------
    # A classic conhost window each (never a Windows Terminal tab), closed by PID.
    $tuiA = Start-Process -FilePath "$env:SystemRoot\System32\conhost.exe" -ArgumentList "`"$Exe`"", "-L", $NS, "attach", "-t", "a" -PassThru
    $tuiB = Start-Process -FilePath "$env:SystemRoot\System32\conhost.exe" -ArgumentList "`"$Exe`"", "-L", $NS, "attach", "-t", "b" -PassThru
    $started += $tuiA, $tuiB
    Check (WaitFor { (One display-message -p -t a: '#{session_attached}') -eq '2' -and (One display-message -p -t b: '#{session_attached}') -eq '2' } 10000) "a TUI window attaches to a and one to b (each with its control client: 2 clients)" "a=$(One display-message -p -t a: '#{session_attached}') b=$(One display-message -p -t b: '#{session_attached}')"
    Check ((One display-message -p -t b: '#{session_group_attached}') -eq '4') "session_group_attached counts the clients of every member" (One display-message -p -t b: '#{session_group_attached}')
    P select-window -t a:1 | Out-Null
    P select-window -t b:0 | Out-Null
    Start-Sleep -Milliseconds 300
    $ca = One list-clients -t a -F '#{client_session}:#{window_index}'
    $cb = One list-clients -t b -F '#{client_session}:#{window_index}'
    Check ($ca -match '(?m)^a:1$' -and $cb -match '(?m)^b:0$') "each TUI client shows its own session's window" "a=[$ca] b=[$cb]"
    Check (-not $tuiA.HasExited -and -not $tuiB.HasExited) "both TUI clients are still running" ""
    P send-keys -t a:1 'echo TUIMARK_798' Enter | Out-Null
    Check (WaitFor { ((P capture-pane -p -t b:1) -join "`n") -match 'TUIMARK_798' }) "output in the shared window reaches b while a is attached to it" ""

    # control clients leave: %exit on stdin EOF
    $ccA.P.StandardInput.Close(); $ccB.P.StandardInput.Close()
    Check (WaitFor { $ccA.P.HasExited -and $ccB.P.HasExited } 8000) "both control clients exit when their stdin closes" ""

    # ---------------- kill-session of one member ----------------
    foreach ($c in @($tuiA, $tuiB)) { if (-not $c.HasExited) { Stop-Process -Id $c.Id -Force -EA SilentlyContinue } }
    $before = Wins 'b'
    P kill-session -t a | Out-Null
    Check (WaitFor { -not (Has 'a') }) "kill-session -t a ends a" ""
    Check ((Has 'b') -and (Has $auto)) "and leaves b and $auto" (Sessions)
    Check ((Wins 'b') -eq $before -and (Wins $auto) -eq $before) "with every window, ids unchanged" "b=[$(Wins 'b')]"
    Check (((P capture-pane -p -t b:0) -join "`n") -match 'GRPMARK_798') "and the panes alive (old output still there)" ""
    P send-keys -t "${auto}:0" 'echo AFTERKILL_798' Enter | Out-Null
    Check (WaitFor { ((P capture-pane -p -t b:0) -join "`n") -match 'AFTERKILL_798' }) "the panes still take input after the holder ended" ""
    $f = One display-message -p -t b: '#{session_group}:#{session_group_size}:#{session_group_list}'
    Check ($f -eq "a:2:b,$auto") "the group keeps its name with two members" $f
    P kill-session -t b | Out-Null
    Check ((-not (Has 'b')) -and (Has $auto)) "kill-session -t b leaves $auto alone" (Sessions)
    Check ((One ls -F '#{session_name}:#{session_windows}:#{session_group_size}' -f "#{==:#{session_name},$auto}") -eq "${auto}:3:1") "$auto keeps 3 windows in a group of one, as tmux" (One ls -F '#{session_name}:#{session_windows}:#{session_group_size}')

    # ---------------- group by name, and the group ending ----------------
    $o = One new-session -d -t grp -s g1; $rc = $LASTEXITCODE
    Check ($rc -eq 0 -and (Wins 'g1') -match '^0:') "-t naming no session starts a group of that name with its own window" "rc=$rc $o"
    P new-session -d -t grp -s g2 | Out-Null
    Check ((Wins 'g2') -eq (Wins 'g1') -and (One display-message -p -t g2: '#{session_group}') -eq 'grp') "-t grp again joins that group" "g1=[$(Wins 'g1')] g2=[$(Wins 'g2')]"
    $o = One new-session -d -t 'x.y' -s bad; $rc = $LASTEXITCODE
    Check ($rc -ne 0 -and $o -match 'invalid session group name' -and -not (Has 'bad')) "an invalid group name is refused, as tmux" "rc=$rc $o"
    P kill-window -t g2:0 | Out-Null
    Check (WaitFor { -not (Has 'g1') -and -not (Has 'g2') }) "killing the group's last window ends every member" (Sessions)
    Check ((Has 'z') -and (Has $auto)) "the other sessions stay" (Sessions)
    Check ((Test-Path (Join-Path $data "${NS}__g1.port")) -eq $false -and (Test-Path (Join-Path $data "${NS}__g2.port")) -eq $false) "and the ended members' registry files are gone" ""

    # ---------------- -CC new-session -t ----------------
    $psi = New-Object System.Diagnostics.ProcessStartInfo $Exe
    $psi.Arguments = "-L $NS -CC new-session -t z -s zz"
    $psi.UseShellExecute = $false; $psi.RedirectStandardInput = $true; $psi.RedirectStandardOutput = $true; $psi.CreateNoWindow = $true
    $pz = [System.Diagnostics.Process]::Start($psi); $started += $pz
    $rz = [R20CCReader]::new($pz)
    Check (WaitFor { $rz.Text() -match '%session-changed \$\d+ zz' } 8000) "-CC new-session -t z -s zz makes zz in z's group and attaches a control client to it" ($rz.Text())
    Check ((One display-message -p -t zz: '#{session_group}') -eq 'z') "zz is in group z" ""
    $pz.StandardInput.Close()
    Check (WaitFor { $pz.HasExited } 8000) "and that client exits on EOF" ""
} finally {
    foreach ($c in $started) { if ($c -and -not $c.HasExited) { Stop-Process -Id $c.Id -Force -EA SilentlyContinue } }
    P kill-server | Out-Null
    foreach ($k in $saved.Keys) {
        if ($null -eq $saved[$k]) { Remove-Item "Env:\$k" -EA SilentlyContinue } else { Set-Item "Env:\$k" $saved[$k] }
    }
    Start-Sleep -Milliseconds 500
    Remove-Item -Recurse -Force $data -EA SilentlyContinue
}

$keepData = $env:PSMUX_DATA_DIR; $keepMode = $env:PSMUX_SERVER_MODE
Remove-Item Env:\PSMUX_DATA_DIR -EA SilentlyContinue
Remove-Item Env:\PSMUX_SERVER_MODE -EA SilentlyContinue
$defaultAfter = (& $Exe ls 2>&1 | Out-String).Trim()
if ($keepData) { $env:PSMUX_DATA_DIR = $keepData }
if ($keepMode) { $env:PSMUX_SERVER_MODE = $keepMode }
if ($defaultAfter -eq $defaultBefore) { Write-Pass "the default namespace is unchanged" } else { Write-Fail "default namespace changed: '$defaultBefore' -> '$defaultAfter'" }

Write-Host "`n=== Results ===" -ForegroundColor Cyan
Write-Host "  Passed: $($script:Passed)"
Write-Host "  Failed: $($script:Failed)"
exit $script:Failed

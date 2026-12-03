# #798: source-file on the shared server (PSMUX_SERVER_MODE=shared).
#
# Before this, every route answered `unknown command: source-file` in shared
# mode (CLI, a line on a session's listener, if-shell, -t), and an attached
# client's binding or prompt only put `not supported in shared server mode
# yet: source-file` on the status line.
#
# tmux (cmd-source-file.c, cfg.c): the file's commands run in order, as if
# typed, against the target (or current) session; global options, global
# hooks, the global environment and the key tables are the server's, so every
# session sees what the file set, sessions made later too; -q ignores a
# missing file, -n only parses, globs read every match, a file may source
# another, a file that sources itself is an error. The CLI exits 1 when a
# command in the file failed.
#
# Each scenario runs in the default mode too, and the results must be the
# same where a per session server can show them (one session).
#
# Isolation: unique -L names, a private PSMUX_DATA_DIR, the client window by
# PID, cleanup only with -L <ns> kill-server.
param([string]$Exe = $(if ($env:PSMUX_TEST_EXE) { $env:PSMUX_TEST_EXE } elseif ($env:PSMUX_TEST_BIN) { $env:PSMUX_TEST_BIN } else { (Get-Command psmux -EA Stop).Source }))

$ErrorActionPreference = "Continue"
$script:Passed = 0
$script:Failed = 0
function Write-Pass($m) { Write-Host "  [PASS] $m" -ForegroundColor Green; $script:Passed++ }
function Write-Fail($m) { Write-Host "  [FAIL] $m" -ForegroundColor Red; $script:Failed++ }
function Check($ok, $m, $detail) { if ($ok) { Write-Pass $m } else { Write-Fail "$m ($detail)" } }
$Exe = (Resolve-Path $Exe).Path

$injector = Join-Path $env:TEMP "psmux_shared_source_file_injector.exe"
if (-not (Test-Path $injector)) {
    $csc = "C:\Windows\Microsoft.NET\Framework64\v4.0.30319\csc.exe"
    & $csc /nologo /optimize "/out:$injector" (Join-Path $PSScriptRoot "injector.cs") 2>&1 | Out-Null
}

$saved = @{ PSMUX_DATA_DIR = $env:PSMUX_DATA_DIR; PSMUX_SERVER_MODE = $env:PSMUX_SERVER_MODE; PSMUX_CONFIG_FILE = $env:PSMUX_CONFIG_FILE; PSMUX_RUN_NOPAUSE = $env:PSMUX_RUN_NOPAUSE }
foreach ($v in 'TMUX', 'TMUX_PANE', 'PSMUX_TARGET_SESSION', 'PSMUX_SESSION_NAME', 'SHELL') { Remove-Item "Env:\$v" -EA SilentlyContinue }
Remove-Item Env:\PSMUX_DATA_DIR -EA SilentlyContinue
Remove-Item Env:\PSMUX_SERVER_MODE -EA SilentlyContinue
$defaultBefore = (& $Exe ls 2>&1 | Out-String).Trim()

$tag = Get-Random
$ns = "srcsh$tag"; $nsd = "srcdf$tag"
$data = Join-Path $env:TEMP "psmux_$ns"
New-Item -ItemType Directory $data -Force | Out-Null
$env:PSMUX_DATA_DIR = $data
$env:PSMUX_RUN_NOPAUSE = "1"
$files = Join-Path $data "files"
New-Item -ItemType Directory $files -Force | Out-Null
function F($name, [string[]]$lines) { $p = Join-Path $files $name; Set-Content -Path $p -Value $lines -Encoding ASCII; $p }

# The startup config sources a file of its own and binds a key.
$inc = F 'inc.conf' @('set -g @inc yes')
$cfg = F 'startup.conf' @('set -g default-shell cmd.exe', "source-file '$inc'", 'bind-key -T prefix F9 display cfg-f9')
$env:PSMUX_CONFIG_FILE = $cfg

function P { $env:PSMUX_SERVER_MODE = "shared"; & $Exe -L $ns @args 2>&1 }
function D { Remove-Item Env:\PSMUX_SERVER_MODE -EA SilentlyContinue; & $Exe -L $nsd @args 2>&1 }
function One { ((P @args) -join "`n").Trim() }
function DOne { ((D @args) -join "`n").Trim() }
function G($s, $opt) { ((P show -gv -t "=$s" $opt) -join '').Trim() }
function Wins($s) { ((P list-windows -t "=$s" -F '#{window_name}') -join ',') }
function DWins($s) { ((D list-windows -t "=$s" -F '#{window_name}') -join ',') }
function Keys($s, $key) { ((P list-keys -T prefix $key) -join "`n").Trim() }
function Has($s) { P has-session -t "=$s" | Out-Null; $LASTEXITCODE -eq 0 }
function Att($s) { ((P display -p -t "=$s" '#{session_attached}') -join '').Trim() }
function WaitFor([scriptblock]$cond, [int]$ms = 6000) {
    $sw = [Diagnostics.Stopwatch]::StartNew()
    while ($sw.ElapsedMilliseconds -lt $ms) { if (& $cond) { return $true }; Start-Sleep -Milliseconds 100 }
    return $false
}

Add-Type -TypeDefinition @"
public class R21SrcReader {
    readonly System.Text.StringBuilder buf = new System.Text.StringBuilder();
    public R21SrcReader(System.Diagnostics.Process p) {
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

Write-Host "`n=== #798: source-file on the shared server ===" -ForegroundColor Cyan
$proc = $null; $cc = $null
try {
    P new-session -d -s A -x 120 -y 30 | Out-Null
    P new-session -d -s B -x 120 -y 30 | Out-Null
    D new-session -d -s A -x 120 -y 30 | Out-Null
    Check (WaitFor { (Has A) -and (Has B) }) "shared sessions A and B exist" ""
    $pa = One display -p -t '=A' '#{pid}'; $pb = One display -p -t '=B' '#{pid}'
    Check ($pa -and $pa -eq $pb) "in one shared server" "A=$pa B=$pb"

    Write-Host "`n-- the startup config's source-file and bindings --" -ForegroundColor Yellow
    Check ((G A '@inc') -eq 'yes' -and (G B '@inc') -eq 'yes') "the startup config's source-file reached A and B" "A=$(G A '@inc') B=$(G B '@inc')"
    Check ((Keys A F9) -match 'cfg-f9') "the startup config's binding is there" (Keys A F9)

    Write-Host "`n-- CLI: options, bindings and commands in file order --" -ForegroundColor Yellow
    $main = F 'main.conf' @(
        'set -g @before b1',
        'set @sessonly s1',
        'bind-key -T prefix F10 display main-f10',
        'new-window -d -n fromsrc',
        'set -g @after a1',
        'set-hook -g after-select-layout "set -g @hooked 1"',
        'setenv -g SRC_ENV_798 v1',
        'bind-key -T prefix F11 display main-f11',
        'rename-window -t :0 srcren'
    )
    $o = One source-file -t '=B' $main; $rc = $LASTEXITCODE
    $od = DOne source-file -t '=A' $main; $drc = $LASTEXITCODE
    Check ($rc -eq 0 -and $o -eq '') "source-file -t B exits 0 quietly" "rc=$rc '$o'"
    Check ($rc -eq $drc -and $o -eq $od) "as in the default mode" "default rc=$drc '$od'"
    Check ((Wins B) -match '^srcren,fromsrc$') "the file's commands ran in B, in order" (Wins B)
    Check ((Wins A) -notmatch 'fromsrc|srcren') "and not in A" (Wins A)
    Check ((Wins B) -eq (DWins A)) "the same windows as the default mode's session" "shared=$(Wins B) default=$(DWins A)"
    foreach ($s in 'A', 'B') {
        Check ((G $s '@before') -eq 'b1' -and (G $s '@after') -eq 'a1') "set -g before and after the first command reached $s" "before=$(G $s '@before') after=$(G $s '@after')"
        Check ((Keys $s F10) -match 'main-f10' -and (Keys $s F11) -match 'main-f11') "both bindings are in $s's key table" "$(Keys $s F10) / $(Keys $s F11)"
        $h = One show-hooks -g -t "=$s" after-select-layout
        Check ($h -match '@hooked') "set-hook -g reached $s" $h
        $e = One show-environment -g -t "=$s" SRC_ENV_798
        Check ($e -eq 'SRC_ENV_798=v1') "setenv -g reached $s" $e
    }
    $sb = One show -v -t '=B' '@sessonly'; $sa = One show -v -t '=A' '@sessonly'
    Check ($sb -eq 's1' -and $sa -ne 's1') "a session option stays in the sourcing session" "B='$sb' A='$sa'"
    P new-session -d -s L -x 80 -y 20 | Out-Null
    Check ((G L '@after') -eq 'a1' -and (Keys L F11) -match 'main-f11') "a session made later has the file's global writes" "after=$(G L '@after') keys=$(Keys L F11)"
    P kill-session -t '=L' | Out-Null

    Write-Host "`n-- flags, paths and errors --" -ForegroundColor Yellow
    $missing = Join-Path $files 'missing.conf'
    $o = One source-file $missing; $rc = $LASTEXITCODE
    $od = DOne source-file $missing; $drc = $LASTEXITCODE
    Check ($rc -eq 1 -and $o -match 'missing\.conf') "a missing file is an error" "rc=$rc '$o'"
    Check ($rc -eq $drc -and $o -eq $od) "worded as in the default mode" "default rc=$drc '$od'"
    $o = One source-file -q $missing; $rc = $LASTEXITCODE
    Check ($rc -eq 0 -and $o -eq '') "-q ignores it" "rc=$rc '$o'"
    $parse = F 'parse.conf' @('set -g @parsed yes', 'new-window -d -n parsewin')
    $o = One source-file -n -t '=A' $parse; $rc = $LASTEXITCODE
    Check ($rc -eq 0 -and (G A '@parsed') -ne 'yes' -and (Wins A) -notmatch 'parsewin') "-n only parses" "rc=$rc '$o' $(G A '@parsed') $(Wins A)"
    $bad = F 'bad.conf' @('set -g @good1 yes', 'set -g no-such-option-798 1', 'set -g @good2 yes')
    $o = One source-file -t '=A' $bad; $rc = $LASTEXITCODE
    $od = DOne source-file -t '=A' $bad; $drc = $LASTEXITCODE
    Check ($rc -eq 1 -and $o -match 'no-such-option-798') "a bad line makes the CLI exit 1 with its error" "rc=$rc '$o'"
    Check ($rc -eq $drc -and $o -eq $od) "worded as in the default mode" "default rc=$drc '$od'"
    Check ((G B '@good1') -eq 'yes' -and (G B '@good2') -eq 'yes') "the lines around it still ran, in every session" "B good1=$(G B '@good1') good2=$(G B '@good2')"
    $inner = F 'inner.conf' @('set -g @inner i1', 'new-window -d -n innerwin')
    $outer = F 'outer.conf' @('set -g @outer o1', "source-file '$inner'", 'new-window -d -n outerwin')
    $o = One source-file -t '=A' $outer; $rc = $LASTEXITCODE
    Check ($rc -eq 0 -and (G B '@inner') -eq 'i1' -and (G B '@outer') -eq 'o1') "a nested source-file's global writes reach the other session" "rc=$rc '$o' inner=$(G B '@inner')"
    Check ((Wins A) -match 'innerwin' -and (Wins A) -match 'outerwin' -and (Wins B) -notmatch 'innerwin|outerwin') "and its commands run in the sourcing session only" "A=$(Wins A) B=$(Wins B)"
    $globDir = Join-Path $files 'globbed'
    New-Item -ItemType Directory $globDir -Force | Out-Null
    Set-Content (Join-Path $globDir 'one.conf') 'set -g @glob1 g1' -Encoding ASCII
    Set-Content (Join-Path $globDir 'two.conf') 'set -g @glob2 g2' -Encoding ASCII
    $o = One source-file (Join-Path $globDir '*.conf'); $rc = $LASTEXITCODE
    Check ($rc -eq 0 -and (G A '@glob1') -eq 'g1' -and (G B '@glob2') -eq 'g2') "a glob reads every match" "rc=$rc '$o'"
    $self = Join-Path $files 'self.conf'
    Set-Content $self @('set -g @selfran yes', "source-file '$self'") -Encoding ASCII
    $o = One source-file $self; $rc = $LASTEXITCODE
    $od = DOne source-file $self; $drc = $LASTEXITCODE
    Check ($rc -eq $drc -and $o -eq $od) "a file that sources itself ends as in the default mode" "shared rc=$rc '$o' default rc=$drc '$od'"
    Check ((One display -p -t '=A' pong) -eq 'pong') "and the server still answers" ""
    $o = One if-shell -t '=A' 'exit 0' "source-file '$inner'"; $rc = $LASTEXITCODE
    Check ($rc -eq 0 -and $o -notmatch 'unknown') "if-shell runs source-file" "rc=$rc '$o'"
    $ifs = F 'ifs.conf' @("if-shell 'exit 0' 'set -g @ifyes 1' 'set -g @ifno 1'")
    One source-file -t '=A' $ifs | Out-Null
    Check ((G B '@ifyes') -eq '1' -and (G B '@ifno') -ne '1') "an if-shell inside the file reaches every session" "ifyes=$(G B '@ifyes') ifno=$(G B '@ifno')"
    $o = One source-file -t '=A' $inner ';' display -p after-chain; $rc = $LASTEXITCODE
    Check ($rc -eq 0 -and $o -match 'after-chain') "source-file runs inside a command list" "rc=$rc '$o'"

    Write-Host "`n-- a hook --" -ForegroundColor Yellow
    $hookf = F 'hook.conf' @('set -g @fromhook h1', 'new-window -d -n hookwin')
    P set-hook -t '=A' after-rename-window "source-file '$hookf'" | Out-Null
    P rename-window -t '=A:0' hookren | Out-Null
    Check (WaitFor { (Wins A) -match 'hookwin' }) "a hook's source-file runs the file's commands in A" (Wins A)
    Check (WaitFor { (G B '@fromhook') -eq 'h1' }) "and its global writes reach B" (G B '@fromhook')
    P set-hook -u -t '=A' after-rename-window | Out-Null

    Write-Host "`n-- reload of the startup config --" -ForegroundColor Yellow
    P unbind-key -T prefix F9 | Out-Null
    Check ((Keys A F9) -notmatch 'cfg-f9' -and (Keys B F9) -notmatch 'cfg-f9') "F9 unbound everywhere" ""
    $o = One source-file -t '=A' $cfg; $rc = $LASTEXITCODE
    Check ($rc -eq 0 -and (Keys A F9) -match 'cfg-f9' -and (Keys B F9) -match 'cfg-f9') "source-file of the startup config binds it again in A and B" "rc=$rc '$o' B=$(Keys B F9)"

    Write-Host "`n-- -CC control client --" -ForegroundColor Yellow
    $ccf = F 'cc.conf' @('set -g @fromcc c1', 'new-window -d -n ccwin')
    $psi = New-Object System.Diagnostics.ProcessStartInfo $Exe
    $psi.Arguments = "-L $ns -CC attach -t =B"
    $psi.UseShellExecute = $false
    $psi.RedirectStandardInput = $true
    $psi.RedirectStandardOutput = $true
    $psi.CreateNoWindow = $true
    $psi.Environment['PSMUX_SERVER_MODE'] = 'shared'
    $cc = [System.Diagnostics.Process]::Start($psi)
    $ccr = [R21SrcReader]::new($cc)
    [void](WaitFor { $ccr.Text() -match '%session-changed' } 8000)
    $cc.StandardInput.WriteLine("source-file '$ccf'"); $cc.StandardInput.Flush()
    Check (WaitFor { (Wins B) -match 'ccwin' }) "-CC source-file runs the file in B" "$(Wins B) cc=$($ccr.Text())"
    Check (WaitFor { (G A '@fromcc') -eq 'c1' }) "and its global writes reach A" (G A '@fromcc')
    Check ($ccr.Text() -notmatch '%error') "with no %error" $ccr.Text()
    try { $cc.StandardInput.Close() } catch { }
    if (-not $cc.WaitForExit(3000)) { Stop-Process -Id $cc.Id -Force -EA SilentlyContinue }

    Write-Host "`n-- an attached client: binding and prompt --" -ForegroundColor Yellow
    $bindf = F 'bind.conf' @('set -g @frombind k1', 'new-window -d -n bindwin')
    $promptf = F 'prompt.conf' @('set -g @fromprompt p1', 'new-window -d -n promptwin')
    P bind -n F7 source-file $bindf | Out-Null
    $proc = Start-Process -FilePath $Exe -ArgumentList "-L", $ns, "attach", "-t", "=A" -PassThru
    Check (WaitFor { (Att A) -eq '1' } 10000) "a client is attached to A" "A=$(Att A)"
    Start-Sleep -Milliseconds 800
    & $injector $proc.Id "{F7}" | Out-Null
    Check (WaitFor { (Wins A) -match 'bindwin' }) "a binding's source-file runs the file in A" "$(Wins A) msg=$(One display -p -t '=A' '#{client_message}')"
    Check (WaitFor { (G B '@frombind') -eq 'k1' }) "and its global writes reach B" (G B '@frombind')
    & $injector $proc.Id "^b{SLEEP:400}:{SLEEP:300}source-file '$promptf'{ENTER}" | Out-Null
    Check (WaitFor { (Wins A) -match 'promptwin' }) "the prompt's source-file runs the file in A" (Wins A)
    Check (WaitFor { (G B '@fromprompt') -eq 'p1' }) "and its global writes reach B" (G B '@fromprompt')
    $msg = One display -p -t '=A' '#{client_message}'
    Check ($msg -notmatch 'not supported') "no 'not supported' message" $msg

    Write-Host "`n-- the default mode is unchanged --" -ForegroundColor Yellow
    $dpids = @(DOne display -p -t '=A' '#{pid}')
    D new-session -d -s B2 -x 80 -y 20 | Out-Null
    $dpb = DOne display -p -t '=B2' '#{pid}'
    Check ($dpids[0] -and $dpb -and $dpids[0] -ne $dpb) "default mode keeps one server per session" "A=$($dpids[0]) B2=$dpb"
    $dg = DOne show -gv -t '=A' '@after'
    $dg2 = DOne show -gv -t '=B2' '@after'
    Check ($dg -eq 'a1' -and $dg2 -ne 'a1') "default mode: a source-file sets the globals of its own server only, as before" "A='$dg' B2='$dg2'"
} finally {
    if ($proc -and -not $proc.HasExited) { Stop-Process -Id $proc.Id -Force -EA SilentlyContinue }
    if ($cc -and -not $cc.HasExited) { Stop-Process -Id $cc.Id -Force -EA SilentlyContinue }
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

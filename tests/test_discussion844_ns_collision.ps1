# Discussion #844, second part: two `-L` names that shared registry files.
#
# A session's registry files are named `<ns>__<session>`. With `__` in the
# -L name, or a `_` at its end, two different pairs gave one file name:
#   -L xa__xb session xc    and  -L xa session xb__xc
#   -L a_     session b     and  -L a  session _b
# The second new-session said `duplicate session`, `ls` listed the other
# namespace's session, and kill-server ended the other namespace's server.
#
# Such a -L name now has an escaped form in the file names (`_` as `~u` where
# it would blur the separator, src/session.rs namespace_key). tmux keeps the
# two servers apart (a socket file per -L name), which is what every check
# below expects. The name the user typed is what psmux shows and what $TMUX
# and #{socket_path} carry, and every other name keeps its file name.
#
# Runs in the default mode, and with PSMUX_SERVER_MODE=shared in shared mode.
# A PSMUX_DATA_DIR of its own; cleanup is `-L <ns> kill-server` for the
# namespaces made here. PSMUX_TEST_EXE or PSMUX_TEST_BIN picks the binary.

$ErrorActionPreference = "Continue"
$script:TestsPassed = 0; $script:TestsFailed = 0
function Write-Pass($msg) { Write-Host "  [PASS] $msg" -ForegroundColor Green; $script:TestsPassed++ }
function Write-Fail($msg) { Write-Host "  [FAIL] $msg" -ForegroundColor Red; $script:TestsFailed++ }
function Write-Head($msg) { Write-Host "`n--- $msg ---" -ForegroundColor Yellow }
function Check($ok, $pass, $got) { if ($ok) { Write-Pass $pass } else { Write-Fail "$pass; got: $got" } }

$PSMUX = $env:PSMUX_TEST_EXE
if (-not $PSMUX) { $PSMUX = $env:PSMUX_TEST_BIN }
if (-not $PSMUX) { $cmd = Get-Command psmux -EA SilentlyContinue; if ($cmd) { $PSMUX = $cmd.Source } }
if (-not $PSMUX) { Write-Error "psmux binary not found"; exit 1 }
foreach ($name in @(Get-ChildItem Env: | Where-Object { ($_.Name -like 'PSMUX_*' -and $_.Name -notin 'PSMUX_SERVER_MODE', 'PSMUX_TEST_EXE', 'PSMUX_TEST_BIN') -or $_.Name -like 'TMUX*' } | ForEach-Object Name)) { Remove-Item "Env:$name" }
Remove-Item Env:SHELL -EA SilentlyContinue

$POWERSHELL = Join-Path $env:SystemRoot "System32\WindowsPowerShell\v1.0\powershell.exe"
. "$PSScriptRoot\isolated_config.ps1" -Lines @("set -g default-shell '$POWERSHELL -NoLogo -NoProfile'")
$TMP = Join-Path ([System.IO.Path]::GetTempPath()) ("psmux_d844c_" + [guid]::NewGuid().ToString('N').Substring(0, 8))
New-Item -ItemType Directory -Force $TMP | Out-Null
$env:PSMUX_DATA_DIR = $TMP
$script:used = @()

# Exit code, stdout and stderr of one psmux command. Only this process is
# waited for: new-session leaves a server behind.
function Run([string[]]$argv) {
    $psi = [System.Diagnostics.ProcessStartInfo]::new($PSMUX)
    foreach ($a in $argv) { $psi.ArgumentList.Add($a) }
    $psi.UseShellExecute = $false
    $psi.RedirectStandardOutput = $true; $psi.RedirectStandardError = $true
    $p = [System.Diagnostics.Process]::Start($psi)
    $o = $p.StandardOutput.ReadToEndAsync(); $e = $p.StandardError.ReadToEndAsync()
    if (-not $p.WaitForExit(30000)) { try { $p.Kill() } catch {}; return @{ Code = -1; Out = ""; Err = "timed out" } }
    [void]$o.Wait(2000); [void]$e.Wait(2000)
    return @{ Code = $p.ExitCode; Out = $(if ($o.IsCompleted) { $o.Result.Trim() } else { "" }); Err = $(if ($e.IsCompleted) { $e.Result.Trim() } else { "" }) }
}
function L($ns, [string[]]$argv) { if ($script:used -notcontains $ns) { $script:used += $ns }; Run (@("-L", $ns) + $argv) }
function Names($ns) { (((L $ns @("ls", "-F", "#{session_name}")).Out -split "`r?`n") | Where-Object { $_ } | Sort-Object) -join "," }
function Show($r) { "exit $($r.Code) [$($r.Out)] [$($r.Err)]" }
# Poll until $test is true, up to $sec seconds.
function Until($sec, [scriptblock]$test) { $end = (Get-Date).AddSeconds($sec); while ((Get-Date) -lt $end) { if (& $test) { return $true }; Start-Sleep -Milliseconds 250 }; return [bool](& $test) }
function PortFiles { (Get-ChildItem $TMP -Filter *.port -EA SilentlyContinue | ForEach-Object BaseName | Where-Object { $_ -notlike '*__warm__' } | Sort-Object) -join "," }

$mode = if ($env:PSMUX_SERVER_MODE -eq 'shared') { 'shared' } else { 'default' }
Write-Host "`n=== Discussion #844: -L names that shared registry files ($mode mode) ===" -ForegroundColor Cyan
Write-Host "  Binary:   $PSMUX"
Write-Host "  Data dir: $TMP"

try {
    # first namespace and session, then the pair that had the same files
    $pairs = @(
        @("xa__xb", "xc", "xa", "xb__xc"),
        @("ya", "yb__yc", "ya__yb", "yc"),
        @("a_", "b", "a", "_b"),
        @("c", "_d", "c_", "d"),
        @("e__", "f", "e", "__f"),
        @("_", "g", "h~u", "g"))
    foreach ($p in $pairs) {
        $n1, $s1, $n2, $s2 = $p
        Write-Head "-L $n1 session $s1 and -L $n2 session $s2"
        $r = L $n1 @("new-session", "-d", "-s", $s1)
        Check ($r.Code -eq 0) "-L $n1 new-session -s $s1" (Show $r)
        $r = L $n2 @("new-session", "-d", "-s", $s2)
        Check ($r.Code -eq 0) "-L $n2 new-session -s $s2 is no duplicate" (Show $r)
        Check ((Names $n1) -eq $s1) "-L $n1 ls lists $s1 alone" (Names $n1)
        Check ((Names $n2) -eq $s2) "-L $n2 ls lists $s2 alone" (Names $n2)
        foreach ($q in @(@($n1, $s1), @($n2, $s2))) {
            $r = L $q[0] @("display-message", "-p", "-t", $q[1], "#{session_name}|#{socket_path}")
            $sn, $sp = $r.Out -split '\|'
            Check ($sn -eq $q[1] -and ($sp -replace '.*[\\/]', '') -eq $q[0]) "-L $($q[0]) display-message names session $($q[1]) and socket $($q[0])" (Show $r)
        }
        $r = L $n2 @("kill-server")
        Check ($r.Code -eq 0) "-L $n2 kill-server" (Show $r)
        Start-Sleep -Milliseconds 500
        Check ((Names $n1) -eq $s1) "-L $n1 still has $s1" (Names $n1)
        $r = L $n2 @("ls")
        Check ($r.Code -eq 1 -and $r.Err -match [regex]::Escape("(-L $n2)")) "-L $n2 ls says no server, under the name as typed" (Show $r)
        $r = L $n1 @("kill-server")
        Check ($r.Code -eq 0) "-L $n1 kill-server" (Show $r)
    }

    Write-Head "every route finds the server of -L ra__rb"
    $N = "ra__rb"
    $r = L $N @("new-session", "-d", "-s", "one")
    # The standby of the namespace serves the second one in the default mode.
    Start-Sleep -Seconds 3
    $r = L $N @("new-session", "-d", "-s", "two")
    Check ($r.Code -eq 0 -and (Names $N) -eq "one,two") "a second new-session, beside the first" "$(Show $r) ls: $(Names $N)"
    $r = L $N @("has-session", "-t", "one")
    Check ($r.Code -eq 0) "has-session -t one" (Show $r)
    $r = L $N @("rename-session", "-t", "two", "x__y")
    Check ($r.Code -eq 0 -and (Names $N) -eq "one,x__y") "rename-session to x__y" "$(Show $r) ls: $(Names $N)"
    $r = L $N @("has-session", "-t", "x__y")
    Check ($r.Code -eq 0) "has-session -t x__y" (Show $r)
    $r = Run @("-S", (Join-Path $TMP $N), "ls", "-F", "#{session_name}")
    Check (($r.Out -split "`r?`n" | Sort-Object) -join "," -eq "one,x__y") "-S <data dir>\$N names the same server" (Show $r)

    # $TMUX of a pane, and a bare command run in that pane.
    $out = Join-Path $TMP "pane.txt"
    L $N @("send-keys", "-t", "one", "-l", "`$env:TMUX | Set-Content '$out.tmp'; & '$PSMUX' ls -F '#{session_name}' | Add-Content '$out.tmp'; & '$PSMUX' new-session -d -s inner; Move-Item '$out.tmp' '$out'") | Out-Null
    L $N @("send-keys", "-t", "one", "Enter") | Out-Null
    $null = Until 30 { Test-Path $out }
    $lines = @(Get-Content $out -EA SilentlyContinue)
    Check (($lines | Select-Object -First 1) -like "/tmp/psmux-*/$N,*") "a pane's `$TMUX carries $N" ($lines -join " / ")
    Check ((@($lines | Select-Object -Skip 1 | Sort-Object) -join ",") -eq "one,x__y") "a bare ls in the pane lists its own server" ($lines -join " / ")
    Check (Until 10 { (Names $N) -eq "inner,one,x__y" }) "a bare new-session in the pane joins its own server" (Names $N)

    $r = L $N @("run-shell", "-t", "one", "& '$PSMUX' display-message -p '#{socket_path}'")
    Check (($r.Out -replace '.*[\\/]', '') -eq $N) "run-shell reaches its own server" (Show $r)
    $r = L $N @("kill-session", "-t", "x__y")
    Check ($r.Code -eq 0 -and (Names $N) -eq "inner,one") "kill-session -t x__y" "$(Show $r) ls: $(Names $N)"

    $client = Start-Process -FilePath $PSMUX -ArgumentList @("-L", $N, "attach", "-t", "one") -PassThru
    try {
        Check (Until 15 { (L $N @("list-clients", "-F", "#{session_name}")).Out -eq "one" }) "attach -t one" (Show (L $N @("list-clients")))
        $r = L $N @("switch-client", "-t", "inner")
        Check (Until 15 { (L $N @("list-clients", "-F", "#{session_name}")).Out -eq "inner" }) "switch-client -t inner moves the client" "$(Show $r) clients: $(Show (L $N @("list-clients")))"
        L $N @("detach-client", "-s", "inner") | Out-Null
        Check ($client.WaitForExit(10000)) "detach-client ends it" "still running"
    } finally { if (-not $client.HasExited) { Stop-Process -Id $client.Id -Force -EA SilentlyContinue } }
    L $N @("kill-server") | Out-Null

    Write-Head "every other name keeps the file name it had"
    foreach ($q in @(@("plain", "s"), @("m_n", "s__t"), @("_lead", "s"), @("tilde~1", "s"))) {
        L $q[0] @("new-session", "-d", "-s", $q[1]) | Out-Null
        $want = "$($q[0])__$($q[1])"
        Check (Test-Path (Join-Path $TMP "$want.port")) "-L $($q[0]) session $($q[1]) is $want.port" (PortFiles)
        L $q[0] @("kill-server") | Out-Null
    }
}
catch { Write-Fail "exception: $_ $($_.ScriptStackTrace)" }
finally {
    foreach ($n in $script:used) { L $n @("kill-server") | Out-Null }
    Start-Sleep -Seconds 1
    $left = PortFiles
    Check (-not $left) "no session of this run is left" $left
    Remove-PsmuxIsolatedConfig -EA SilentlyContinue
    Remove-Item Env:PSMUX_DATA_DIR -EA SilentlyContinue
    Remove-Item $TMP -Recurse -Force -EA SilentlyContinue
}

Write-Host "`n=== Results: $($script:TestsPassed) passed, $($script:TestsFailed) failed ===" -ForegroundColor Cyan
exit $script:TestsFailed

# #798 shared server, CtrlReq audit (r28): lock-client, suspend-client,
# show-prompt-history and clear-prompt-history bound to a key of a client
# attached to A. The shared dispatch had no arm for their requests, so each
# said "not supported in shared server mode yet" on the status line and
# show-prompt-history opened no popup. The default mode answers lock and
# suspend with a status message (Windows has neither), opens the history
# popup and clears quietly; the shared server must do the same.
#
# Private USERPROFILE, PSMUX_DATA_DIR and config, a -L namespace per run;
# cleanup is `-L <ns> kill-server` plus the PIDs this suite started.
# PSMUX_EXE picks the binary (defaults to target\release\psmux.exe).

$ErrorActionPreference = "Continue"
[Console]::OutputEncoding = New-Object System.Text.UTF8Encoding($false)
foreach ($name in @(Get-ChildItem Env: | Where-Object { $_.Name -like 'PSMUX_*' -and $_.Name -ne 'PSMUX_SERVER_MODE' -and $_.Name -ne 'PSMUX_EXE' -or $_.Name -like 'TMUX*' } | ForEach-Object Name)) {
    Remove-Item "Env:$name"
}
Remove-Item Env:SHELL -EA SilentlyContinue
$PSMUX = $env:PSMUX_EXE
if (-not $PSMUX) { $PSMUX = (Resolve-Path "$PSScriptRoot\..\target\release\psmux.exe" -EA SilentlyContinue).Path }
if (-not $PSMUX) { Write-Error "psmux binary not found"; exit 1 }

$script:TestsPassed = 0
$script:TestsFailed = 0
$script:OpenedPids = @()
$script:Runs = @()
function Write-Pass($msg) { Write-Host "  [PASS] $msg" -ForegroundColor Green; $script:TestsPassed++ }
function Write-Fail($msg) { Write-Host "  [FAIL] $msg" -ForegroundColor Red; $script:TestsFailed++ }
function Check($name, $got, $want) {
    if ("$got" -ceq "$want") { Write-Pass "$name = '$got'" } else { Write-Fail "$name`n      expected: [$want]`n      got:      [$got]" }
}

$TempHome = Join-Path ([System.IO.Path]::GetTempPath()) ("psmux_scc_" + [guid]::NewGuid().ToString('N').Substring(0, 8))
New-Item -ItemType Directory -Force $TempHome | Out-Null
$env:USERPROFILE = $TempHome
$env:PSMUX_DATA_DIR = $TempHome
$env:PSMUX_NO_WARM = "1"
$env:PSMUX_RUN_NOPAUSE = "1"

$csc = Get-ChildItem "C:\Windows\Microsoft.NET\Framework64\v4*\csc.exe" -EA SilentlyContinue | Select-Object -First 1 -ExpandProperty FullName
$VTHOST = Join-Path $TempHome "conpty_vt_keys.exe"
if ($csc) { & $csc /nologo /optimize "/out:$VTHOST" (Join-Path $PSScriptRoot "conpty_vt_keys.cs") 2>&1 | Out-Null }
if (-not (Test-Path $VTHOST)) { Write-Error "could not build tests\conpty_vt_keys.cs"; exit 1 }
$POWERSHELL = (Get-Command pwsh -EA SilentlyContinue).Source
if (-not $POWERSHELL) { $POWERSHELL = (Get-Command powershell).Source }

function Hex([string]$s) { ([Text.Encoding]::UTF8.GetBytes($s) | ForEach-Object { '{0:x2}' -f $_ }) -join ',' }
$clientVars = @("PSMUX_SESSION", "PSMUX_SESSION_NAME", "PSMUX_PANE", "PSMUX_TARGET_SESSION", "TMUX", "TMUX_PANE", "PSMUX_VT_INPUT")

# A client of A under the pseudoconsole host presses C-b KEY, bound to
# COMMAND; the server's state is read while the client is still attached.
function Run-Key($mode, $key, $command) {
    $env:PSMUX_SERVER_MODE = $mode
    $ns = "scc_" + [guid]::NewGuid().ToString('N').Substring(0, 6)
    $conf = Join-Path $TempHome "c_$ns.conf"
    @("set -g default-shell '$POWERSHELL -NoLogo -NoProfile'", "set -g display-time 30000", "bind $key $command") -join "`n" |
        Set-Content $conf -Encoding ASCII
    $env:PSMUX_CONFIG_FILE = $conf
    foreach ($k in $clientVars) { Remove-Item "Env:\$k" -EA SilentlyContinue }
    $env:PSMUX_VT_INPUT = "1"
    $p = Start-Process -FilePath $VTHOST -WindowStyle Hidden -PassThru `
        -ArgumentList @("w7000,02,w400,$(Hex $key),w1500,h8000", "`"$PSMUX`"", "-L", $ns, "new-session", "-A", "-s", "A")
    $script:OpenedPids += $p.Id
    $script:Runs += @{ ns = $ns; mode = $mode }
    Remove-Item Env:PSMUX_VT_INPUT -EA SilentlyContinue
    Start-Sleep -Seconds 11
    $state = (& $PSMUX -L $ns dump-state 2>$null) -join "`n"
    & $PSMUX -L $ns kill-server 2>&1 | Out-Null
    if (-not $p.WaitForExit(10000)) { Stop-Process -Id $p.Id -Force -EA SilentlyContinue }
    return $state
}
function Field($state, $name) {
    $m = [regex]::Match($state, '"' + [regex]::Escape($name) + '":("((?:[^"\\]|\\.)*)"|true|false|null|-?\d+)')
    if (-not $m.Success) { return '<none>' }
    if ($m.Groups[2].Success) { return $m.Groups[2].Value }
    return $m.Groups[1].Value
}

Write-Host "`n=== #798 shared: lock-client, suspend-client and the prompt history from a binding ===" -ForegroundColor Cyan
Write-Host "  Binary: $PSMUX"
$savedMode = $env:PSMUX_SERVER_MODE
try {
    foreach ($mode in 'shared', 'per-session') {
        Write-Host "`n[$mode]" -ForegroundColor Yellow
        $s = Run-Key $mode 'l' 'lock-client'
        Check "${mode}: lock-client says why" (Field $s 'status_message') 'lock: not available on Windows'
        $s = Run-Key $mode 's' 'suspend-client'
        Check "${mode}: suspend-client says why" (Field $s 'status_message') 'suspend: not available on Windows'
        $s = Run-Key $mode 'h' 'show-prompt-history'
        Check "${mode}: show-prompt-history opens its popup" (Field $s 'popup_active') 'true'
        Check "${mode}: the popup is the history's" (Field $s 'popup_command') 'show-prompt-history'
        $s = Run-Key $mode 'c' 'clear-prompt-history'
        $msg = Field $s 'status_message'
        Check "${mode}: clear-prompt-history is no refusal" ($msg -like 'not supported*') $false

        # A script's one shot line on A's listener whose bare -t names B
        # (CtrlReq::DecideOtherSession): the reply is B's, relayed.
        $env:PSMUX_SERVER_MODE = $mode
        $ns = "scc_" + [guid]::NewGuid().ToString('N').Substring(0, 6)
        $script:Runs += @{ ns = $ns; mode = $mode }
        $env:PSMUX_CONFIG_FILE = Join-Path $TempHome "c_$ns.conf"
        "set -g default-shell '$POWERSHELL -NoLogo -NoProfile'" | Set-Content $env:PSMUX_CONFIG_FILE -Encoding ASCII
        & $PSMUX -L $ns new-session -d -s A 2>&1 | Out-Null
        & $PSMUX -L $ns new-session -d -s B 2>&1 | Out-Null
        Start-Sleep -Milliseconds 800
        & $PSMUX -L $ns set -t A '@x' a 2>&1 | Out-Null
        & $PSMUX -L $ns set -t B '@x' b 2>&1 | Out-Null
        function Raw($line) {
            $port = [int](Get-Content (Join-Path $TempHome "${ns}__A.port"))
            $key = (Get-Content (Join-Path $TempHome "${ns}__A.key")).Trim()
            $c = [Net.Sockets.TcpClient]::new('127.0.0.1', $port)
            $st = $c.GetStream()
            $w = [IO.StreamWriter]::new($st); $w.NewLine = "`n"
            $w.WriteLine("AUTH $key"); $w.WriteLine($line); $w.Flush()
            $st.ReadTimeout = 5000
            $r = [IO.StreamReader]::new($st); $out = @()
            try { while ($null -ne ($l = $r.ReadLine())) { if ($l -ne 'OK') { $out += $l } } } catch {}
            $c.Close()
            return ($out -join '|')
        }
        Check "${mode}: show-options -v -t B on A's listener is B's" (Raw 'show-options -v -t B @x') 'b'
        Check "${mode}: list-windows -t B on A's listener is B's" (Raw "list-windows -t B -F '#{session_name}'") 'B'
        & $PSMUX -L $ns kill-server 2>&1 | Out-Null
    }
}
catch {
    Write-Fail "exception: $_"
}
finally {
    foreach ($r in $script:Runs) { $env:PSMUX_SERVER_MODE = $r.mode; & $PSMUX -L $r.ns kill-server 2>&1 | Out-Null }
    $env:PSMUX_SERVER_MODE = $savedMode
    Start-Sleep -Milliseconds 500
    foreach ($id in $script:OpenedPids) { try { Stop-Process -Id $id -Force -EA SilentlyContinue } catch {} }
    Remove-Item -Recurse -Force $TempHome -EA SilentlyContinue
}

Write-Host "`n=== Results: $($script:TestsPassed) passed, $($script:TestsFailed) failed ===" -ForegroundColor Cyan
exit $script:TestsFailed

# #798 step 2b: a client that waits for OK after AUTH (a script's raw TCP
# one shot, an attach) on a shared server.
#
# The shared server peeks at a connection's opening to route and check it.
# A client that sends AUTH alone and waits for OK used to be held for
# AUTH_ALONE_GRACE (30 ms) and was then handed to the protocol handler
# UNCHECKED, so its `set -g` stayed in the one session (no spread to the
# other sessions of the server) and every such connection paid 30 ms. Now
# the shared server answers OK at once and routes the connection by the line
# that follows, as it routes a pipelined CLI.
#
# Checked in BOTH modes (default and PSMUX_SERVER_MODE=shared):
#   A  OK waiter: exactly one OK, the reply after it, AUTH to OK time (p50)
#   B  pipelined raw client: exactly one OK and the reply
#   C  OK waiter `set -g @okw` on A's listener; B reads it (shared only:
#      one server, one global table, as tmux)
#   D  OK waiter `set -t B:` style routing: show -t B on A's listener
#   E  psmux CLI one shots, run-shell negotiation and an attach still work
#   F  wrong key: refused, no OK
#   G  shared: an OK waiter's first line over the 16 KiB peek buffer is
#      still checked (#897 B)
#
# Private USERPROFILE, PSMUX_DATA_DIR and config, a -L namespace per mode;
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
$script:Namespaces = @()
function Write-Pass($msg) { Write-Host "  [PASS] $msg" -ForegroundColor Green; $script:TestsPassed++ }
function Write-Fail($msg) { Write-Host "  [FAIL] $msg" -ForegroundColor Red; $script:TestsFailed++ }
function Write-Info($msg) { Write-Host "  [INFO] $msg" -ForegroundColor DarkGray }
function Check($name, $got, $want) {
    if ("$got" -ceq "$want") { Write-Pass "$name = '$got'" } else { Write-Fail "$name`n      expected: [$want]`n      got:      [$got]" }
}

$TempHome = Join-Path ([System.IO.Path]::GetTempPath()) ("psmux_okw_" + [guid]::NewGuid().ToString('N').Substring(0, 8))
New-Item -ItemType Directory -Force $TempHome | Out-Null
$env:USERPROFILE = $TempHome
$env:PSMUX_DATA_DIR = $TempHome
$env:PSMUX_NO_WARM = "1"
$env:PSMUX_RUN_NOPAUSE = "1"
$POWERSHELL = (Get-Command pwsh -EA SilentlyContinue).Source
if (-not $POWERSHELL) { $POWERSHELL = (Get-Command powershell).Source }
$conf = Join-Path $TempHome "okw.conf"
"set -g default-shell '$POWERSHELL -NoLogo -NoProfile'" | Set-Content $conf -Encoding ASCII
$env:PSMUX_CONFIG_FILE = $conf

function Get-Listener([string]$Ns, [string]$Session) {
    $pf = Join-Path $TempHome "$($Ns)__$Session.port"; $kf = Join-Path $TempHome "$($Ns)__$Session.key"
    $sw = [Diagnostics.Stopwatch]::StartNew()
    while ($sw.ElapsedMilliseconds -lt 20000) {
        if ((Test-Path $pf) -and (Test-Path $kf)) {
            try {
                $p = [int](Get-Content $pf -Raw).Trim(); $k = (Get-Content $kf -Raw).Trim()
                if ($p -gt 0 -and $k) { return @{ Port = $p; Key = $k } }
            } catch { }
        }
        Start-Sleep -Milliseconds 100
    }
    return $null
}

# One raw connection. Returns every line the server sent until EOF, and the
# AUTH to OK time when -WaitOk.
function Invoke-Raw {
    param($L, [string[]]$Lines, [switch]$WaitOk, [string]$Key)
    if (-not $Key) { $Key = $L.Key }
    $tcp = New-Object System.Net.Sockets.TcpClient
    $tcp.NoDelay = $true
    $res = @{ ok = $false; lines = @(); okMs = -1 }
    try {
        $tcp.Connect("127.0.0.1", $L.Port)
        $st = $tcp.GetStream(); $st.ReadTimeout = 15000
        $wr = New-Object System.IO.StreamWriter($st); $wr.AutoFlush = $false; $wr.NewLine = "`n"
        $rd = New-Object System.IO.StreamReader($st)
        $acc = New-Object System.Collections.Generic.List[string]
        $wr.WriteLine("AUTH $Key")
        if ($WaitOk) {
            $sw = [Diagnostics.Stopwatch]::StartNew()
            $wr.Flush()
            $first = $rd.ReadLine()
            $res.okMs = $sw.Elapsed.TotalMilliseconds
            if ($null -ne $first) { $acc.Add($first) }
            if ($first -ne "OK") { $res.lines = $acc.ToArray(); return $res }
        }
        foreach ($l in $Lines) { $wr.WriteLine($l) }
        $wr.Flush()
        while ($true) { $l = $rd.ReadLine(); if ($null -eq $l) { break }; $acc.Add($l) }
        $res.ok = $true
        $res.lines = $acc.ToArray()
    } catch { $res.err = "$_"; Write-Info "raw connection error after $($acc.Count) line(s): $_" } finally { $tcp.Close() }
    if ($res.ok -and $acc.Count -eq 0) { Write-Info "raw connection: EOF with no reply at all" }
    return $res
}
function OkCount($r) { @($r.lines | Where-Object { $_ -eq 'OK' }).Count }
function Body($r) { (@($r.lines | Where-Object { $_ -ne 'OK' -and $_ -ne '' }) -join '|') }
# A simple function: an advanced one (ValueFromRemainingArguments) binds -d,
# -s and the rest as its own parameters, and `new-session` alone attaches.
function P { (& $PSMUX -L $script:Ns @args 2>&1 | Out-String).TrimEnd("`r", "`n") }

Write-Host "`n=== #798 step 2b: clients that wait for OK after AUTH ===" -ForegroundColor Cyan
Write-Host "  Binary: $PSMUX"

$okTimes = @{}
foreach ($mode in @('default', 'shared')) {
    if ($mode -eq 'shared') { $env:PSMUX_SERVER_MODE = 'shared' } else { Remove-Item Env:PSMUX_SERVER_MODE -EA SilentlyContinue }
    $script:Ns = "okw" + $mode.Substring(0, 2) + [guid]::NewGuid().ToString('N').Substring(0, 6)
    $script:Namespaces += $script:Ns
    Write-Host "`n--- mode $mode (-L $($script:Ns)) ---" -ForegroundColor Cyan
    P new-session -d -s A -x 120 -y 30 | Out-Null
    P new-session -d -s B -x 120 -y 30 | Out-Null
    $LA = Get-Listener $script:Ns 'A'; $LB = Get-Listener $script:Ns 'B'
    if (-not $LA -or -not $LB) { Write-Fail "[$mode] sessions A and B did not register"; continue }

    # A: OK waiter, exactly one OK, then the reply.
    $r = Invoke-Raw $LA @('display-message -p okw-hello') -WaitOk
    Check "[$mode] A: OK waiter OK count" (OkCount $r) 1
    Check "[$mode] A: OK waiter reply" (Body $r) 'okw-hello'
    $t = @()
    for ($i = 0; $i -lt 15; $i++) {
        $r = Invoke-Raw $LA @('display-message -p x') -WaitOk
        if ($r.okMs -ge 0) { $t += $r.okMs }
    }
    $t = @($t | Sort-Object)
    $p50 = if ($t.Count) { [math]::Round($t[[int][math]::Floor(($t.Count - 1) / 2)], 2) } else { -1 }
    $okTimes[$mode] = $p50
    Write-Info "[$mode] AUTH to OK p50 $p50 ms over $($t.Count) (min $([math]::Round($t[0],2)), max $([math]::Round($t[-1],2)))"
    if ($p50 -ge 0 -and $p50 -lt 20) { Write-Pass "[$mode] A: AUTH to OK p50 $p50 ms under 20 ms" } else { Write-Fail "[$mode] A: AUTH to OK p50 $p50 ms (want under 20 ms)" }

    # B: pipelined raw client.
    $r = Invoke-Raw $LA @('display-message -p pipe-hello')
    Check "[$mode] B: pipelined OK count" (OkCount $r) 1
    Check "[$mode] B: pipelined reply" (Body $r) 'pipe-hello'
    $r = Invoke-Raw $LA @('TARGET A', 'display-message -p "#{session_name}"') -WaitOk
    Check "[$mode] B: OK waiter with TARGET" (Body $r) 'A'

    # C: OK waiter's server wide write.
    $r = Invoke-Raw $LA @('set-option -g @okw yes') -WaitOk
    Check "[$mode] C: set -g reply OK count" (OkCount $r) 1
    Check "[$mode] C: A reads @okw" (P show-options -gv -t A '@okw') 'yes'
    if ($mode -eq 'shared') {
        Check "[$mode] C: B reads @okw (one server, one global table)" (P show-options -gv -t B '@okw') 'yes'
    } else {
        Write-Info "[$mode] C: B is its own server here: '$(P show-options -gv -t B '@okw')'"
    }

    # D: a one shot on A's listener that names B.
    P set-option -t B '@sess' 'bee' | Out-Null
    $r = Invoke-Raw $LA @('show-options -v -t B @sess') -WaitOk
    Check "[$mode] D: OK waiter show -t B on A's listener" (Body $r) 'bee'

    # E: the CLI's own paths.
    Check "[$mode] E: CLI display" (P display-message -p -t A '#{session_name}') 'A'
    Check "[$mode] E: CLI run-shell" (P run-shell -t A 'echo rs-ok') 'rs-ok'
    Check "[$mode] E: CLI list-sessions" ((P list-sessions -F '#{session_name}') -replace "`r", '' -replace "`n", ',') 'A,B'
    # An attach: control mode client (-C) lists its session and exits on EOF.
    $psi = [Diagnostics.ProcessStartInfo]::new($PSMUX)
    foreach ($a in @('-L', $script:Ns, '-C', 'attach', '-t', 'A')) { $psi.ArgumentList.Add($a) }
    $psi.RedirectStandardInput = $true; $psi.RedirectStandardOutput = $true; $psi.UseShellExecute = $false; $psi.CreateNoWindow = $true
    $cp = [Diagnostics.Process]::Start($psi); $script:OpenedPids += $cp.Id
    $cp.StandardInput.WriteLine("list-windows -F 'cw:#{session_name}'"); $cp.StandardInput.Flush()
    $read = $cp.StandardOutput.ReadToEndAsync()
    Start-Sleep -Milliseconds 1500
    $cp.StandardInput.Close()
    if (-not $cp.WaitForExit(10000)) { Stop-Process -Id $cp.Id -Force -EA SilentlyContinue }
    $out = if ($read.Wait(3000)) { $read.Result } else { '' }
    if ($out -match 'cw:A') { Write-Pass "[$mode] E: control mode attach answers" } else { Write-Fail "[$mode] E: control mode attach: $out" }

    # G: an OK waiter whose next line is over the 16 KiB peek buffer is still
    # checked (#897 B): the shared server refuses lock-server behind it.
    if ($mode -eq 'shared') {
        $r = Invoke-Raw $LA @((' ' * 17000) + 'lock-server') -WaitOk
        Check "[$mode] G: OK count, long first line" (OkCount $r) 1
        Check "[$mode] G: lock-server behind a 17000 byte line is refused" (Body $r) 'ERROR: unknown command: lock-server'
    }

    # F: wrong key.
    $r = Invoke-Raw $LA @('display-message -p nope') -WaitOk -Key 'wrongkey'
    if ((OkCount $r) -eq 0 -and (Body $r) -notmatch 'nope') { Write-Pass "[$mode] F: wrong key refused ($((Body $r)))" } else { Write-Fail "[$mode] F: wrong key: $($r.lines -join '|')" }

    & $PSMUX -L $script:Ns kill-server 2>&1 | Out-Null
}
Remove-Item Env:PSMUX_SERVER_MODE -EA SilentlyContinue

foreach ($ns in $script:Namespaces) { & $PSMUX -L $ns kill-server 2>&1 | Out-Null }
foreach ($id in $script:OpenedPids) { Stop-Process -Id $id -Force -EA SilentlyContinue }
Remove-Item $TempHome -Recurse -Force -EA SilentlyContinue

Write-Host "`nAUTH to OK p50: default $($okTimes['default']) ms, shared $($okTimes['shared']) ms"
Write-Host "`nRESULT: $($script:TestsPassed) passed, $($script:TestsFailed) failed"
if ($script:TestsFailed -gt 0) { exit 1 } else { exit 0 }

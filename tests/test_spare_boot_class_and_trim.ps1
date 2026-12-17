# test_spare_boot_class_and_trim.ps1 - spare shells stay out of the way while
# they boot and out of memory once they idle (src/spare_boot.rs, r27-perf).
#
# WHAT THIS PINS
#
#   1. With PSMUX_WARM_TRIM_MS=2000 (opt in) a settled pool's spare shells have
#      handed their working set back: about 3 MB resident each instead of
#      about 94 MB (pwsh 7). A default server keeps them, which proves the
#      measurement and that the default is unchanged.
#   2. With PSMUX_WARM_SURGE_CLASS=auto (opt in; the default keeps the normal
#      class surge), when panes are created by psmux COMMANDS, every
#      spare boots BELOW NORMAL, also while the pool surges. At normal class
#      a surge of eight pwsh took every processor of a 4 processor machine
#      from the `psmux new-window` command the script had just run (0.2 to
#      0.8 s per command in the farm VMs, seconds under load).
#   3. No pane is ever left below normal. A spare claimed while it is still
#      booting is raised at its claim, or, while another claimed one is still
#      booting, when its prompt shows (PSMUX_WARM_CLAIM_RAISE_MS, 1500 ms at
#      most); after a burst of creations every
#      pane's shell is at NORMAL class, and so is what it starts.
#   4. A trimmed spare is a working shell: the first command typed into a
#      pane claimed from the trimmed pool runs and answers within budget.
#
# Isolation: private PSMUX_DATA_DIR, its own -L namespaces, kill-server -L
# only. Reads process classes and working sets; changes none.
param(
    [string]$Binary = "",
    # A trimmed pwsh spare measured 2.5 to 3 MB; an untrimmed one 83 to 98 MB.
    [double]$TrimmedMaxMb = 40,
    [double]$UntrimmedMinMb = 60,
    [int]$FirstCommandMaxMs = 3000,
    [int]$Burst = 8
)
$ErrorActionPreference = "Continue"
$script:TestsPassed = 0; $script:TestsFailed = 0
function Write-Pass($m) { Write-Host "  [PASS] $m" -ForegroundColor Green; $script:TestsPassed++ }
function Write-Fail($m) { Write-Host "  [FAIL] $m" -ForegroundColor Red; $script:TestsFailed++ }
function Write-Info($m) { Write-Host "  [INFO] $m" -ForegroundColor DarkCyan }
# Shared server mode (#798) has no spare pool by design (one server per
# namespace, no warm standby), so every check here is a pool check: skipped
# there with a visible line, as test_cold_pane_keeps_pool does.
if ($env:PSMUX_SERVER_MODE -eq 'shared') {
    Write-Host "  [SKIP] spare boot class and idle trim: shared server mode has no spare pool (one server per namespace, #798)" -ForegroundColor Yellow
    exit 0
}

if (-not $Binary -and $env:PSMUX_TEST_BIN) { $Binary = $env:PSMUX_TEST_BIN }
if (-not $Binary) {
    $local = Join-Path $PSScriptRoot "..\target\release\psmux.exe"
    if (Test-Path $local) { $Binary = (Resolve-Path $local).Path }
}
if (-not $Binary) { $c = Get-Command psmux -EA SilentlyContinue; if ($c) { $Binary = $c.Source } }
if (-not $Binary -or -not (Test-Path $Binary)) { Write-Host "[SKIP] no psmux binary"; exit 0 }
$Binary = (Resolve-Path $Binary).Path
Write-Info "binary under test: $Binary"

foreach ($v in 'PSMUX_SESSION', 'PSMUX_SESSION_NAME', 'PSMUX_TARGET_SESSION', 'TMUX', 'TMUX_PANE', 'PSMUX_CONFIG_FILE', 'SHELL',
    'PSMUX_WARM_TRIM_MS', 'PSMUX_WARM_SURGE_CLASS', 'PSMUX_WARM_CLAIM_RAISE_MS', 'PSMUX_WARM_BOOT_CAP', 'PSMUX_WARM_SURGE_MAX', 'PSMUX_NO_WARM', 'PSMUX_WARM_POOL_SIZE') {
    Remove-Item "Env:\$v" -EA SilentlyContinue
}
$run = Join-Path ([IO.Path]::GetTempPath()) "psmux_sparetrim_$PID"
Remove-Item -Recurse -Force $run -EA SilentlyContinue
New-Item -ItemType Directory -Force $run | Out-Null
$savedDataDir = $env:PSMUX_DATA_DIR
$env:PSMUX_DATA_DIR = Join-Path $run "data"
New-Item -ItemType Directory -Force $env:PSMUX_DATA_DIR | Out-Null
$PromptRe = 'PS [A-Za-z]:\\'
$ShellRe = '^(pwsh|powershell)\.exe$'

function Tcp-Cmd($info, [string]$cmd) {
    $c = [Net.Sockets.TcpClient]::new(); $c.NoDelay = $true
    try {
        $c.Connect('127.0.0.1', $info.Port); $s = $c.GetStream(); $s.ReadTimeout = 5000
        $b = [Text.Encoding]::UTF8.GetBytes("AUTH $($info.Key)`n$cmd`n"); $s.Write($b, 0, $b.Length); $s.Flush()
        return ([IO.StreamReader]::new($s)).ReadToEnd()
    } catch { return '' } finally { $c.Close() }
}
function Start-Sess([string]$ns) {
    & $Binary -L $ns new-session -d -s main -x 120 -y 30 2>&1 | Out-Null
    $pf = Join-Path $env:PSMUX_DATA_DIR "${ns}__main.port"; $kf = Join-Path $env:PSMUX_DATA_DIR "${ns}__main.key"
    $sw = [Diagnostics.Stopwatch]::StartNew()
    while ($sw.ElapsedMilliseconds -lt 20000) {
        if ((Test-Path $pf) -and (Test-Path $kf)) {
            $p = 0; [void][int]::TryParse(((Get-Content $pf -Raw) + '').Trim(), [ref]$p); $k = ((Get-Content $kf -Raw) + '').Trim()
            if ($p -gt 0 -and $k) {
                $info = @{ Port = $p; Key = $k; Ns = $ns }
                $info.Pid = [int]((Tcp-Cmd $info "display-message -p '#{pid}'") -replace '[^\d]', '')
                if ($info.Pid -gt 0) { return $info }
            }
        }
        Start-Sleep -Milliseconds 50
    }
    return $null
}
function Wait-PanePrompt($info, [string]$target, [int]$ms = 30000) {
    $sw = [Diagnostics.Stopwatch]::StartNew()
    while ($sw.ElapsedMilliseconds -lt $ms) {
        if ((Tcp-Cmd $info "capture-pane -p -t $target") -match $PromptRe) { return $true }
        Start-Sleep -Milliseconds 50
    }
    return $false
}
function Get-PanePids($info) {
    @((Tcp-Cmd $info "list-panes -a -F '#{pane_pid}'") -split "`n" | ForEach-Object { $_.Trim() } | Where-Object { $_ -match '^\d+$' } | ForEach-Object { [int]$_ })
}
# Shell processes started by this server: panes and spares.
function Get-ServerShells($info) {
    @(Get-CimInstance Win32_Process -Filter "ParentProcessId=$($info.Pid)" -Property ProcessId, Name -EA SilentlyContinue | Where-Object { $_.Name -match $ShellRe } | ForEach-Object { [int]$_.ProcessId })
}
function Get-Spares($info) { $panes = Get-PanePids $info; @(Get-ServerShells $info | Where-Object { $panes -notcontains $_ }) }
function Get-Class([int]$id) { try { (Get-Process -Id $id -EA Stop).PriorityClass.ToString() } catch { 'gone' } }
function Get-WsMb([int]$id) { try { [math]::Round((Get-Process -Id $id -EA Stop).WorkingSet64 / 1MB, 1) } catch { -1 } }
# Wait until the pool holds $want spares and none of them is using the CPU.
function Wait-PoolSettled($info, [int]$want = 3, [int]$ms = 40000) {
    $sw = [Diagnostics.Stopwatch]::StartNew()
    while ($sw.ElapsedMilliseconds -lt $ms) {
        $sp = Get-Spares $info
        if ($sp.Count -ge $want) {
            $c1 = @($sp | ForEach-Object { try { (Get-Process -Id $_ -EA Stop).TotalProcessorTime.TotalMilliseconds } catch { 0 } })
            Start-Sleep -Milliseconds 700
            $c2 = @($sp | ForEach-Object { try { (Get-Process -Id $_ -EA Stop).TotalProcessorTime.TotalMilliseconds } catch { 0 } })
            $busy = 0; for ($j = 0; $j -lt $c1.Count; $j++) { if (($c2[$j] - $c1[$j]) -gt 15) { $busy++ } }
            if ($busy -eq 0) { return $sp }
        } else { Start-Sleep -Milliseconds 300 }
    }
    return @(Get-Spares $info)
}

Write-Host "=== Spare shells: boot class and idle working set ===" -ForegroundColor Cyan
$nsA = "sptrA$PID"; $nsB = "sptrB$PID"
try {
    # --- 1. a settled pool has handed its working set back -----------------
    # auto: the class of a surge follows who creates the panes (checks 2, 3).
    $env:PSMUX_WARM_SURGE_CLASS = 'auto'
    # The trim is opt in too: 2 s after a spare's prompt (checks 1, 4).
    $env:PSMUX_WARM_TRIM_MS = '2000'
    $a = Start-Sess $nsA
    Remove-Item Env:\PSMUX_WARM_SURGE_CLASS, Env:\PSMUX_WARM_TRIM_MS -EA SilentlyContinue
    if (-not $a) { Write-Fail "the session's server never registered"; throw "no server" }
    if (-not (Wait-PanePrompt $a "main")) { Write-Fail "the first pane never reached a prompt"; throw "no prompt" }
    $spares = Wait-PoolSettled $a 3
    # The trim comes 2 s after a spare reached its prompt.
    Start-Sleep -Milliseconds 3500
    $spares = @(Get-Spares $a)
    $ws = @($spares | ForEach-Object { Get-WsMb $_ })
    Write-Info "PSMUX_WARM_TRIM_MS=2000: $($spares.Count) spares, working set MB [$($ws -join ', ')], classes [$((@($spares | ForEach-Object { Get-Class $_ })) -join ', ')]"
    if ($spares.Count -ge 3) { Write-Pass "the pool holds $($spares.Count) spares" } else { Write-Fail "the pool holds $($spares.Count) spares, expected at least 3" }
    $fat = @($ws | Where-Object { $_ -gt $TrimmedMaxMb })
    if ($spares.Count -gt 0 -and $fat.Count -eq 0) { Write-Pass "every idle spare has handed its working set back (max $(($ws | Measure-Object -Maximum).Maximum) MB, limit $TrimmedMaxMb MB)" }
    else { Write-Fail "idle spares still hold their startup working set: MB [$($ws -join ', ')], limit $TrimmedMaxMb MB each" }
    $notBelow = @($spares | Where-Object { (Get-Class $_) -ne 'BelowNormal' })
    if ($spares.Count -gt 0 -and $notBelow.Count -eq 0) { Write-Pass "every idle spare is at BelowNormal class" }
    else { Write-Fail "$($notBelow.Count) idle spares are not at BelowNormal class" }
    $first = @(Get-PanePids $a)
    $firstCls = @($first | ForEach-Object { Get-Class $_ })
    if ($first.Count -eq 1 -and $firstCls[0] -eq 'Normal') { Write-Pass "the session's own pane runs at Normal class" } else { Write-Fail "the session's own pane class is [$($firstCls -join ', ')], expected Normal" }
    # Only spares are trimmed: a pane is somebody's shell, and its first keys
    # after a trim would pay the soft faults (keystroke gate p99).
    $firstWs = Get-WsMb $first[0]
    if ($firstWs -ge $UntrimmedMinMb) { Write-Pass "the session's own pane keeps its working set ($firstWs MB): only spares are trimmed" }
    else { Write-Fail "the session's own pane holds $firstWs MB, expected at least $UntrimmedMinMb MB: a pane must not be trimmed" }

    # --- a default server trims nothing --------------------------------------
    # No knob at all: the default.
    $b = Start-Sess $nsB
    if (-not $b) { Write-Fail "the default server never registered" }
    else {
        [void](Wait-PanePrompt $b "main")
        [void](Wait-PoolSettled $b 3)
        Start-Sleep -Milliseconds 3500
        $spB = @(Get-Spares $b); $wsB = @($spB | ForEach-Object { Get-WsMb $_ })
        Write-Info "default (no PSMUX_WARM_TRIM_MS): $($spB.Count) spares, working set MB [$($wsB -join ', ')]"
        $thin = @($wsB | Where-Object { $_ -lt $UntrimmedMinMb })
        if ($spB.Count -ge 3 -and $thin.Count -eq 0) { Write-Pass "by default the spares keep their working set (min $(($wsB | Measure-Object -Minimum).Minimum) MB): the trim is what frees it" }
        else { Write-Fail "by default the spares hold MB [$($wsB -join ', ')], expected at least $UntrimmedMinMb each" }
        & $Binary -L $nsB kill-server 2>&1 | Out-Null
    }

    # --- 4. a trimmed spare is a working shell ------------------------------
    $before = (Tcp-Cmd $a "display-message -p '#{pane_id}'") -replace '\s', ''
    Tcp-Cmd $a "new-window" | Out-Null
    $newPid = [int]((Tcp-Cmd $a "display-message -p '#{pane_pid}'") -replace '[^\d]', '')
    $after = (Tcp-Cmd $a "display-message -p '#{pane_id}'") -replace '[^%\d]', ''
    if ($spares -contains $newPid) { Write-Pass "new-window claimed a trimmed spare (pid $newPid, pane $after)" } else { Write-Fail "new-window did not claim one of the trimmed spares (pane pid $newPid, spares $($spares -join ','))" }
    $sw = [Diagnostics.Stopwatch]::StartNew()
    Tcp-Cmd $a "send-keys 'echo sp-$(7 * 6)-ok' Enter" | Out-Null
    $got = $false
    while ($sw.ElapsedMilliseconds -lt 15000) { if ((Tcp-Cmd $a "capture-pane -p") -match '(?m)^sp-42-ok\s*$') { $got = $true; break }; Start-Sleep -Milliseconds 10 }
    $ms = [int]$sw.ElapsedMilliseconds
    if ($got -and $ms -le $FirstCommandMaxMs) { Write-Pass "the first command in the claimed pane answered in $ms ms (limit $FirstCommandMaxMs)" }
    elseif ($got) { Write-Fail "the first command in the claimed pane took $ms ms (limit $FirstCommandMaxMs)" }
    else { Write-Fail "the first command typed into the claimed pane never answered" }
    if ((Get-Class $newPid) -eq 'Normal') { Write-Pass "the claimed pane's shell is at Normal class" } else { Write-Fail "the claimed pane's shell is at $(Get-Class $newPid) class, expected Normal" }

    # --- 2 and 3. a burst: spares boot below normal, no pane stays there ----
    [void](Wait-PoolSettled $a 3)
    Start-Sleep -Milliseconds 6000   # the surge of the creation above has ended
    $seenSpareClasses = @{}
    for ($i = 0; $i -lt $Burst; $i++) {
        # Through the psmux command, as a script does: that is what makes the
        # run command driven (spare_boot::note_oneshot_creation).
        & $Binary -L $nsA new-window -t main 2>&1 | Out-Null
        foreach ($s in (Get-Spares $a)) { $cl = Get-Class $s; if ($cl -ne 'gone') { $seenSpareClasses[$cl] = 1 + [int]$seenSpareClasses[$cl] } }
    }
    $sw = [Diagnostics.Stopwatch]::StartNew()
    Write-Info "spare classes sampled during the burst: $((@($seenSpareClasses.Keys | ForEach-Object { "$_ x$($seenSpareClasses[$_])" })) -join ', ')"
    $others = @($seenSpareClasses.Keys | Where-Object { $_ -ne 'BelowNormal' })
    if ($seenSpareClasses.Count -gt 0 -and $others.Count -eq 0) { Write-Pass "every spare sampled during a burst of $Burst psmux new-window commands was at BelowNormal class" }
    else { Write-Fail "spares at [$($others -join ', ')] class during the burst: a surge must not boot beside the command that asked for the pane at its class" }
    # every pane reaches its prompt and Normal class
    $ids = @((Tcp-Cmd $a "list-panes -a -F '#{pane_id}'") -split "`n" | ForEach-Object { $_.Trim() } | Where-Object { $_ -match '^%\d+$' })
    $noPrompt = @($ids | Where-Object { -not (Wait-PanePrompt $a $_ 30000) })
    if ($ids.Count -ge ($Burst + 2) -and $noPrompt.Count -eq 0) { Write-Pass "all $($ids.Count) panes show a prompt ($([int]$sw.ElapsedMilliseconds) ms after the burst)" }
    else { Write-Fail "$($noPrompt.Count) of $($ids.Count) panes never showed a prompt: $($noPrompt -join ', ')" }
    # The raise comes with the prompt, or 1500 ms after the claim at the latest.
    Start-Sleep -Milliseconds 2500
    $panePids = Get-PanePids $a
    $low = @($panePids | Where-Object { (Get-Class $_) -ne 'Normal' })
    if ($panePids.Count -ge ($Burst + 2) -and $low.Count -eq 0) { Write-Pass "all $($panePids.Count) pane shells are at Normal class after the burst" }
    else { Write-Fail "$($low.Count) of $($panePids.Count) pane shells are not at Normal class after the burst: $((@($low | ForEach-Object { "$_=$(Get-Class $_)" })) -join ', ')" }
    # what a pane starts inherits the pane's class
    Tcp-Cmd $a "send-keys 'echo cls-`$((Get-Process -Id `$PID).PriorityClass)-end' Enter" | Out-Null
    $cap = ''; $sw = [Diagnostics.Stopwatch]::StartNew()
    while ($sw.ElapsedMilliseconds -lt 15000) { $cap = Tcp-Cmd $a "capture-pane -p"; if ($cap -match '(?m)^cls-\w+-end\s*$') { break }; Start-Sleep -Milliseconds 50 }
    if ($cap -match '(?m)^cls-Normal-end\s*$') { Write-Pass "the last pane of the burst reports its own class as Normal" }
    else { Write-Fail "the last pane of the burst did not report Normal class: $(($cap -split "`n" | Where-Object { $_ -match 'cls-' } | Select-Object -Last 1))" }
} catch {
    Write-Info "aborted: $_"
} finally {
    & $Binary -L $nsA kill-server 2>&1 | Out-Null
    & $Binary -L $nsB kill-server 2>&1 | Out-Null
}

$env:PSMUX_DATA_DIR = $savedDataDir
Start-Sleep -Milliseconds 500
Remove-Item -Recurse -Force $run -EA SilentlyContinue
Write-Host ""
Write-Host "Tests passed: $($script:TestsPassed), failed: $($script:TestsFailed)"
exit $script:TestsFailed

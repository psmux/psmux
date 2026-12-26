# Issue #1217: rename-session can get its own server killed.
#
# Every psmux command starts with reap_orphaned_servers(), which terminates a
# server older than ORPHAN_REAP_MIN_AGE (10 s) that this data dir claims and no
# registry file names. RenameSession removed the old base's .port first and
# wrote the new one last, so a command that read the registry in between saw
# the renamed server unnamed and terminated it. Any tool that polls psmux while
# it renames a session hits this: before the fix the server died within a few
# renames.
#
# Both server modes: the renamed session is the only one of its server, and the
# polling commands go to another namespace's session in the same data dir.
# The test runs in its own data dir and -L namespaces, and cleans up only those.

$ErrorActionPreference = "Continue"
$PSMUX = if ($env:PSMUX_TEST_BIN) { $env:PSMUX_TEST_BIN } else { (Get-Command psmux -EA Stop).Source }
$script:TestsPassed = 0
$script:TestsFailed = 0

function Write-Pass($msg) { Write-Host "  [PASS] $msg" -ForegroundColor Green; $script:TestsPassed++ }
function Write-Fail($msg) { Write-Host "  [FAIL] $msg" -ForegroundColor Red; $script:TestsFailed++ }
function Write-Info($msg) { Write-Host "  [info] $msg" -ForegroundColor DarkGray }

$pollNs = "t1217poll_$PID"
$dataDir = Join-Path ([System.IO.Path]::GetTempPath()) "psmux_issue1217_$PID"
New-Item -ItemType Directory -Force $dataDir | Out-Null
$savedDataDir = $env:PSMUX_DATA_DIR
$env:PSMUX_DATA_DIR = $dataDir
$cfgShared = Join-Path $dataDir "shared.conf"
Set-Content $cfgShared "set -s server-mode shared" -Encoding ASCII
$stopFile = Join-Path $dataDir "stop-pollers"
$namespaces = @($pollNs)
$jobs = @()

function Test-Alive([int]$serverPid) { [bool](Get-Process -Id $serverPid -EA SilentlyContinue) }

function Test-Rename([string]$mode) {
    $ns = "t1217${mode}_$PID"
    $script:namespaces += $ns
    Write-Host "--- $mode server mode ---" -ForegroundColor Cyan
    $start = @("-L", $ns)
    if ($mode -eq "shared") { $start += @("-f", $cfgShared) }
    & $PSMUX @start new-session -d -s seat 2>&1 | Out-Null
    Start-Sleep -Seconds 1
    $answer = ((& $PSMUX -L $ns show -sv server-mode 2>$null) -join '').Trim()
    if ($mode -eq "shared" -and $answer -ne "shared") { Write-Fail "setup: server-mode answers '$answer', not shared"; return }
    $serverPid = [int](& $PSMUX -L $ns display-message -p -t =seat '#{pid}' 2>$null)
    if (-not $serverPid) { Write-Fail "setup: no server for session 'seat'"; return }
    Write-Info "server of 'seat': pid $serverPid; waiting 13 s so it is older than the reaper's 10 s limit"
    Start-Sleep -Seconds 13

    Remove-Item $stopFile -Force -EA SilentlyContinue
    # Other psmux commands, as any tool that polls psmux sends them.
    $script:jobs = @(foreach ($i in 1..3) {
        Start-Job -ScriptBlock {
            param($exe, $ns, $stop)
            $n = 0
            while (-not (Test-Path $stop)) { & $exe -L $ns display-message -p -t =other x 2>&1 | Out-Null; $n++ }
            $n
        } -ArgumentList $PSMUX, $pollNs, $stopFile
    })
    Start-Sleep -Seconds 3

    $from = "seat"; $to = "aside"; $done = 0; $refused = 0
    while ($done -lt 60 -and (Test-Alive $serverPid)) {
        & $PSMUX -L $ns rename-session -t "=$from" $to 2>&1 | Out-Null
        if ($LASTEXITCODE -ne 0) { $refused++ }
        $from, $to = $to, $from
        $done++
        Start-Sleep -Milliseconds 30
    }
    Start-Sleep -Milliseconds 500
    New-Item -ItemType File $stopFile -Force | Out-Null
    $asked = ($script:jobs | Wait-Job -Timeout 30 | Receive-Job | Measure-Object -Sum).Sum
    $script:jobs | Remove-Job -Force -EA SilentlyContinue
    $script:jobs = @()
    Write-Info "$done renames ($refused refused), $asked other commands"

    if (-not (Test-Alive $serverPid)) { Write-Fail "${mode}: BUG #1217: the server was terminated after $done renames" }
    elseif ($refused -or -not $asked) { Write-Fail "${mode}: $refused of $done renames refused and $asked other commands: not the run this test needs" }
    else { Write-Pass "${mode}: the renamed session's server survived $done renames beside $asked other commands" }
    & $PSMUX -L $ns has-session -t "=$from" 2>&1 | Out-Null
    if ($LASTEXITCODE -eq 0) { Write-Pass "${mode}: the session answers under its last name '$from'" }
    else { Write-Fail "${mode}: the session is gone under its last name '$from'" }

    # Another spelling of the same name lands on its own files (#774): writing
    # the new base before removing the old one must not delete them.
    $upper = $from.ToUpper()
    & $PSMUX -L $ns rename-session -t "=$from" $upper 2>&1 | Out-Null
    & $PSMUX -L $ns has-session -t "=$upper" 2>&1 | Out-Null
    $answered = $LASTEXITCODE -eq 0
    $portFile = Get-ChildItem $dataDir -Filter "${ns}__$upper.port" -EA SilentlyContinue
    if ($answered -and $portFile -and $portFile.Name -ceq "${ns}__$upper.port") {
        Write-Pass "${mode}: a case-only rename keeps the session and spells its .port as the new name"
    } else {
        Write-Fail "${mode}: case-only rename: answered=$answered, .port=$($portFile.Name)"
    }
}

try {
    Write-Host "=== Issue #1217: rename-session while other psmux commands run ===" -ForegroundColor Cyan
    & $PSMUX -L $pollNs new-session -d -s other 2>&1 | Out-Null
    Test-Rename "default"
    Test-Rename "shared"
} finally {
    New-Item -ItemType File $stopFile -Force -EA SilentlyContinue | Out-Null
    $jobs | Stop-Job -EA SilentlyContinue
    $jobs | Remove-Job -Force -EA SilentlyContinue
    foreach ($n in $namespaces) { & $PSMUX -L $n kill-server 2>&1 | Out-Null }
    Start-Sleep -Seconds 1
    $env:PSMUX_DATA_DIR = $savedDataDir
    Remove-Item -Recurse -Force $dataDir -EA SilentlyContinue
}

Write-Host ""
Write-Host "Passed: $script:TestsPassed  Failed: $script:TestsFailed"
exit [int]($script:TestsFailed -gt 0)

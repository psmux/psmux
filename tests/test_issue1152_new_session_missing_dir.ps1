# Issue #1152: `new-session -c <missing dir>` started the session in the
# caller's folder, while new-window and split-window with the same missing
# folder start in home. tmux starts all of them in home (spawn.c: chdir to the
# requested directory, else home, else /) and exits 0.
#
# Measured on master 05764f18 (caller folder ...\callerdir):
#   new-session -d -c <missing>                        -> callerdir, rc 0
#   new-session -d -c <missing>, first server of a -L  -> callerdir, rc 0
#   new-window  -c <missing> / split-window -c <missing> -> home
#
# Every route a new session can take is covered: the first server of a fresh
# namespace (cold spawn), a later session that claims the warm standby, and a
# later session with the warm pool off (cold spawn next to a running server).
# Each check reads both #{pane_current_path} and the directory the shell
# itself reports, so a format that only echoes the request cannot pass.
#
# Isolation: own -L namespaces and PSMUX_DATA_DIR; honours PSMUX_TEST_BIN.
$ErrorActionPreference = 'Continue'
$env:PSMUX_RUN_NOPAUSE = '1'
$PSMUX = if ($env:PSMUX_TEST_BIN) { $env:PSMUX_TEST_BIN } else { (Get-Command psmux -EA Stop).Source }
$script:Passed = 0; $script:Failed = 0
function Write-Pass($m) { Write-Host "  [PASS] $m" -ForegroundColor Green; $script:Passed++ }
function Write-Fail($m) { Write-Host "  [FAIL] $m" -ForegroundColor Red; $script:Failed++ }
foreach ($v in 'PSMUX_SESSION','PSMUX_SESSION_NAME','PSMUX_PANE','TMUX','TMUX_PANE','PSMUX','SHELL','PSMUX_NO_WARM') { Remove-Item "env:$v" -EA SilentlyContinue }

if (-not ('LongPath1152' -as [type])) {
    Add-Type -Namespace '' -Name LongPath1152 -MemberDefinition @'
[System.Runtime.InteropServices.DllImport("kernel32.dll", CharSet = System.Runtime.InteropServices.CharSet.Unicode)]
public static extern uint GetLongPathName(string s, System.Text.StringBuilder l, uint n);
'@
}
function Get-LongPath([string]$p) { $sb = New-Object System.Text.StringBuilder 1024; if ([LongPath1152]::GetLongPathName($p, $sb, 1024) -gt 0) { $sb.ToString() } else { $p } }
function Norm([string]$p) { ($p -replace '/', '\').TrimEnd('\') }

$origData = $env:PSMUX_DATA_DIR
$home_ = (Get-LongPath $env:USERPROFILE).TrimEnd('\')
$tag = [Guid]::NewGuid().ToString('N').Substring(0, 8)
$work = Join-Path (Get-LongPath $env:TEMP) "psmux-i1152-$tag"
$callerDir = Join-Path $work 'caller'
$existing = Join-Path $work 'existing dir'
New-Item -ItemType Directory -Force $callerDir, $existing | Out-Null
$env:PSMUX_DATA_DIR = Join-Path $work 'data'
New-Item -ItemType Directory -Force $env:PSMUX_DATA_DIR | Out-Null
$missing = Join-Path $work 'no_such_dir\sub'
$NS = "i1152a$tag"
$NS2 = "i1152b$tag"

function Get-Spot([string]$p) {
    $n = Norm $p
    if ($n -ieq $home_) { 'home' } elseif ($n -ieq $callerDir) { "the caller's folder" } elseif ($n -ieq (Norm $existing)) { 'the existing -c folder' } else { "[$p]" }
}
function Wait-Session([string]$ns, [string]$s) {
    for ($i = 0; $i -lt 60; $i++) { & $PSMUX -L $ns has-session -t $s 2>$null; if ($LASTEXITCODE -eq 0) { return $true }; Start-Sleep -Milliseconds 250 }
    return $false
}
# Where the shell in the target pane really is: it writes its own location.
function Get-ShellDir([string]$ns, [string]$target) {
    $f = Join-Path $work ("where_" + [Guid]::NewGuid().ToString('N').Substring(0, 6) + '.txt')
    for ($try = 0; $try -lt 3 -and -not (Test-Path $f); $try++) {
        & $PSMUX -L $ns send-keys -t $target "(Get-Location).Path | Set-Content -LiteralPath '$f'" Enter
        for ($i = 0; $i -lt 40 -and -not (Test-Path $f); $i++) { Start-Sleep -Milliseconds 250 }
    }
    if (Test-Path $f) { return (Get-Content -LiteralPath $f -Raw).Trim() }
    return '<no answer>'
}
function Check([string]$label, [string]$ns, [string]$target, [string]$want) {
    Start-Sleep -Seconds 2   # a claimed spare runs its rehome first
    $fmt = (& $PSMUX -L $ns display-message -p -t $target '#{pane_current_path}' 2>&1 | Out-String).Trim()
    $sh = Get-ShellDir $ns $target
    if ((Norm $sh) -ieq (Norm $want)) { Write-Pass "${label}: the shell is in $(Get-Spot $sh)" }
    else { Write-Fail "${label}: the shell is in $(Get-Spot $sh), want $(Get-Spot $want)" }
    if ((Norm $fmt) -ieq (Norm $want)) { Write-Pass "${label}: #{pane_current_path} is $(Get-Spot $fmt)" }
    else { Write-Fail "${label}: #{pane_current_path} is $(Get-Spot $fmt), want $(Get-Spot $want)" }
}
function New-Sess([string]$ns, [string]$name, [string]$dir, [string]$label) {
    & $PSMUX -L $ns new-session -d -s $name -x 120 -y 30 -c $dir
    $rc = $LASTEXITCODE
    if ($rc -eq 0) { Write-Pass "${label}: exit 0 (tmux accepts a missing -c folder too)" } else { Write-Fail "${label}: exit $rc" }
    if (-not (Wait-Session $ns $name)) { Write-Fail "${label}: session $name never appeared" }
}

try {
    Push-Location $callerDir

    Write-Host "`n=== #1152 new-session -c <missing> starts in home ===" -ForegroundColor Cyan
    New-Sess $NS 'first' $missing '1 first server of a fresh namespace'
    Check '1 first server of a fresh namespace' $NS 'first' $home_

    # The first server starts the warm standby; give it time to come up so the
    # next new-session claims it.
    Start-Sleep -Seconds 4
    New-Sess $NS 'claimed' $missing '2 later session (warm standby claim)'
    Check '2 later session (warm standby claim)' $NS 'claimed' $home_

    $env:PSMUX_NO_WARM = '1'
    New-Sess $NS 'cold' $missing '3 later session, warm pool off (cold spawn)'
    Check '3 later session, warm pool off (cold spawn)' $NS 'cold' $home_
    Remove-Item env:PSMUX_NO_WARM -EA SilentlyContinue

    Write-Host "`n=== new-window and split-window agree (they already went home) ===" -ForegroundColor Cyan
    & $PSMUX -L $NS new-window -d -t 'first:' -n nw -c $missing
    Check '4 new-window -c missing in that session' $NS 'first:nw' $home_
    & $PSMUX -L $NS split-window -d -t 'first:nw' -c $missing
    Check '4 split-window -c missing in that session' $NS 'first:nw.1' $home_

    Write-Host "`n=== controls ===" -ForegroundColor Cyan
    New-Sess $NS2 'ex' $existing '5 first server, -c existing folder'
    Check '5 first server, -c existing folder' $NS2 'ex' $existing
    Start-Sleep -Seconds 4
    New-Sess $NS2 'ex2' $existing '6 later session, -c existing folder'
    Check '6 later session, -c existing folder' $NS2 'ex2' $existing
    & $PSMUX -L $NS2 new-session -d -s 'nodir' -x 120 -y 30
    if (Wait-Session $NS2 'nodir') { Check '7 later session, no -c (caller folder)' $NS2 'nodir' $callerDir }
    else { Write-Fail '7 session nodir never appeared' }
    Pop-Location
} finally {
    & $PSMUX -L $NS kill-server 2>&1 | Out-Null
    & $PSMUX -L $NS2 kill-server 2>&1 | Out-Null
    $env:PSMUX_DATA_DIR = $origData
    Remove-Item env:PSMUX_NO_WARM -EA SilentlyContinue
    Start-Sleep -Milliseconds 500
    Remove-Item -Recurse -Force $work -EA SilentlyContinue
}
Write-Host "`nResults: $script:Passed passed, $script:Failed failed"
if ($script:Failed -gt 0) { exit 1 }
exit 0

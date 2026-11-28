# A -c directory that does not exist sends the pane to the home directory,
# as tmux does (spawn.c falls back to $HOME when the chdir fails).
#
# A claimed warm spare used to be sent a `cd` to the missing directory; the
# cd failed and the pane stayed where the pool had started it, the server's
# own working directory. So with the server started outside home every route
# below landed in the server's start directory instead of home.
#
# Cases (server started in a directory that is neither home nor the caller's):
#   1. new-window   -c <missing>               -> home
#   2. split-window -c <missing>               -> home
#   3. run-shell "psmux new-window -c <missing>" -> home
#   4. source-file with new-window -c <missing>  -> home
#   5. a missing directory whose parent is missing too -> home
#   6. control: new-window -c <existing dir>   -> that directory
#
# Isolation: own -L namespace and PSMUX_DATA_DIR; honours PSMUX_TEST_BIN.
$ErrorActionPreference = 'Continue'
$env:PSMUX_RUN_NOPAUSE = '1'
$PSMUX = if ($env:PSMUX_TEST_BIN) { $env:PSMUX_TEST_BIN } else { (Get-Command psmux -EA Stop).Source }
$script:Passed = 0; $script:Failed = 0
function Write-Pass($m) { Write-Host "  [PASS] $m" -ForegroundColor Green; $script:Passed++ }
function Write-Fail($m) { Write-Host "  [FAIL] $m" -ForegroundColor Red; $script:Failed++ }
foreach ($v in 'PSMUX_SESSION','PSMUX_SESSION_NAME','PSMUX_PANE','TMUX','TMUX_PANE','PSMUX','SHELL') { Remove-Item "env:$v" -EA SilentlyContinue }

# Long path forms, so a long Windows user name (8.3 %TEMP%) compares alike.
if (-not ('LongPathM' -as [type])) {
    Add-Type -Namespace '' -Name LongPathM -MemberDefinition @'
[System.Runtime.InteropServices.DllImport("kernel32.dll", CharSet = System.Runtime.InteropServices.CharSet.Unicode)]
public static extern uint GetLongPathName(string s, System.Text.StringBuilder l, uint n);
'@
}
function Get-LongPath([string]$p) { $sb = New-Object System.Text.StringBuilder 1024; if ([LongPathM]::GetLongPathName($p, $sb, 1024) -gt 0) { $sb.ToString() } else { $p } }

$origData = $env:PSMUX_DATA_DIR
$home_ = (Get-LongPath $env:USERPROFILE).TrimEnd('\')
$tag = [Guid]::NewGuid().ToString('N').Substring(0, 8)
$work = Join-Path (Get-LongPath $env:TEMP) "psmux-msd-$tag"
$serverDir = Join-Path $work 'server_start'
$callerDir = Join-Path $work 'caller'
$existing  = Join-Path $work 'existing dir'
New-Item -ItemType Directory -Force $serverDir, $callerDir, $existing | Out-Null
$env:PSMUX_DATA_DIR = Join-Path $work 'data'
New-Item -ItemType Directory -Force $env:PSMUX_DATA_DIR | Out-Null
$missing = Join-Path $home_ "psmux_no_such_dir_$tag"
$missingDeep = Join-Path $home_ "psmux_gone_$tag\deeper\project"
$NS = "msd_$tag"
function Norm([string]$p) { ($p -replace '/', '\').TrimEnd('\') }
function Get-Spot([string]$p) {
    $n = Norm $p
    if ($n -ieq $home_) { 'home' } elseif ($n -ieq $serverDir) { "the server's start directory" } elseif ($n -ieq $callerDir) { "the caller's directory" } else { "[$p]" }
}
function Get-PanePath([string]$target) {
    $p = ''
    for ($i = 0; $i -lt 40; $i++) {
        $p = (& $PSMUX -L $NS display-message -p -t $target '#{pane_current_path}' 2>&1 | Out-String).Trim()
        if ($p -and $p -notmatch "can't find") { break }
        Start-Sleep -Milliseconds 250
    }
    # Give a claimed spare time to run its rehome.
    Start-Sleep -Seconds 2
    return (& $PSMUX -L $NS display-message -p -t $target '#{pane_current_path}' 2>&1 | Out-String).Trim()
}
function Check([string]$label, [string]$target, [string]$want) {
    $got = Get-PanePath $target
    if ((Norm $got) -ieq (Norm $want)) { Write-Pass "${label}: the pane is in $(Get-Spot $got)" }
    else { Write-Fail "${label}: the pane is in $(Get-Spot $got), want $(Get-Spot $want)" }
}

try {
    Push-Location $serverDir
    & $PSMUX -L $NS new-session -d -s m -x 140 -y 40
    for ($i = 0; $i -lt 40; $i++) { & $PSMUX -L $NS has-session -t m 2>$null; if ($LASTEXITCODE -eq 0) { break }; Start-Sleep -Milliseconds 250 }
    Pop-Location
    Start-Sleep -Seconds 3   # the spare pool fills, so the windows below claim spares
    Push-Location $callerDir

    Write-Host "`n=== -c <missing directory> goes home ===" -ForegroundColor Cyan
    & $PSMUX -L $NS new-window -d -n W1 -c $missing
    Check '1 new-window -c missing' 'm:W1' $home_
    & $PSMUX -L $NS split-window -d -t m:W1 -c $missing
    Check '2 split-window -c missing' 'm:W1.1' $home_
    & $PSMUX -L $NS run-shell -t m "psmux new-window -d -n W3 -c '$missing'"
    Check '3 run-shell psmux new-window -c missing' 'm:W3' $home_
    $conf = Join-Path $work 'srv.conf'
    "new-window -d -n W4 -c '$missing'" | Set-Content $conf
    & $PSMUX -L $NS source-file $conf
    Check '4 source-file new-window -c missing' 'm:W4' $home_
    & $PSMUX -L $NS new-window -d -n W5 -c $missingDeep
    Check '5 new-window -c missing (parent missing too)' 'm:W5' $home_

    Write-Host "`n=== control ===" -ForegroundColor Cyan
    & $PSMUX -L $NS new-window -d -n W6 -c $existing
    Check '6 new-window -c existing' 'm:W6' $existing
    Pop-Location
} finally {
    & $PSMUX -L $NS kill-server 2>&1 | Out-Null
    $env:PSMUX_DATA_DIR = $origData
    Remove-Item -Recurse -Force $work -EA SilentlyContinue
}
Write-Host "`nResults: $script:Passed passed, $script:Failed failed"
if ($script:Failed -gt 0) { exit 1 }
exit 0

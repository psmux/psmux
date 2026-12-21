# Issue #1207: new-session -t makes the new session join a group in the per session mode.
#
# tmux's cmd_new_session_exec (cmd-new-session.c:142-160 and :313-325 at tag
# 3.8): a target session in a group brings the new session into that group; a
# target in no group gives a group named after it, which the target joins
# too; a name that is no session (-t is CMD_FIND_CANFAIL, :48) makes the group
# of that name. Measured on tmux 3.8: after `new -d -s a; new -d -s b -t a`,
# both a and b show #{session_group} a and #{session_grouped} 1, and
# `new -d -s c -t nope` exits 0.
#
# psmux's session-group is a name only (docs/configuration.md, Session
# Groups). The CLI took new-session's own -t as the routing target and cut it
# from the line, so no session ever joined a group; a standby server was
# claimed without one; the in server routes (a key binding or the command
# prompt, source-file, if-shell) made a session in no group.
#
#   [1] CLI, no standby (PSMUX_NO_WARM=1)
#   [2] CLI with a standby: the grouped session does not claim it, a plain
#       one still does
#   [3] the target is already in a group, or the target does not exist
#   [4] the control line a key binding or the command prompt sends, with and
#       without -d
#   [5] source-file and if-shell, where the target is the server running
#       the command
#
# The shared server keeps its own groups (test_issue798_shared_session_groups
# and the other 798 suites), so this suite runs only in the per session mode.
# Private USERPROFILE, PSMUX_DATA_DIR and config, a -L namespace per case;
# cleanup is `-L <ns> kill-server`. PSMUX_TEST_BIN or PSMUX_EXE picks the
# binary (defaults to target\release\psmux.exe).

$ErrorActionPreference = "Continue"
$PSMUX = if ($env:PSMUX_TEST_BIN) { $env:PSMUX_TEST_BIN } else { $env:PSMUX_EXE }
foreach ($name in @(Get-ChildItem Env: | Where-Object { $_.Name -like 'PSMUX_*' -and $_.Name -ne 'PSMUX_SERVER_MODE' -or $_.Name -like 'TMUX*' } | ForEach-Object Name)) {
    Remove-Item "Env:$name"
}
Remove-Item Env:SHELL -EA SilentlyContinue
if (-not $PSMUX) { $PSMUX = (Resolve-Path "$PSScriptRoot\..\target\release\psmux.exe" -EA SilentlyContinue).Path }
if (-not $PSMUX) { Write-Error "psmux binary not found"; exit 1 }

$script:TestsPassed = 0
$script:TestsFailed = 0
function Write-Pass($msg) { Write-Host "  [PASS] $msg" -ForegroundColor Green; $script:TestsPassed++ }
function Write-Fail($msg) { Write-Host "  [FAIL] $msg" -ForegroundColor Red; $script:TestsFailed++ }
function Write-Info($msg) { Write-Host "  [INFO] $msg" -ForegroundColor DarkGray }
function Check($name, $got, $want) {
    if ("$got" -ceq "$want") { Write-Pass "$name = '$got'" } else { Write-Fail "$name expected '$want', got '$got'" }
}

if ($env:PSMUX_SERVER_MODE -eq 'shared') {
    Write-Host "  [SKIP] the shared server keeps its own groups (test_issue798_shared_session_groups)"
    exit 0
}

$Root = Join-Path ([System.IO.Path]::GetTempPath()) ("psmux_nsg_" + [guid]::NewGuid().ToString('N').Substring(0, 8))
New-Item -ItemType Directory -Force $Root | Out-Null
$EmptyConf = Join-Path $Root 'empty.conf'
Set-Content -Path $EmptyConf -Value ''
$script:Namespaces = @()

# A fresh home and data dir for one case. -Warm leaves the standby on: no
# PSMUX_NO_WARM and no PSMUX_CONFIG_FILE (a config file keeps the standby
# out), with a home that has no config.
function New-Case($ns, [switch]$Warm) {
    $dir = Join-Path $Root $ns
    New-Item -ItemType Directory -Force $dir | Out-Null
    $env:USERPROFILE = $dir
    $env:HOME = $dir
    $env:PSMUX_DATA_DIR = $dir
    Remove-Item Env:PSMUX_NO_WARM, Env:PSMUX_CONFIG_FILE -EA SilentlyContinue
    if (-not $Warm) {
        $env:PSMUX_NO_WARM = '1'
        $env:PSMUX_CONFIG_FILE = $EmptyConf
    }
    $script:Namespaces += $ns
    $dir
}
function P($ns) { & $PSMUX -L $ns @args 2>&1 }
function Groups($ns) {
    $map = @{}
    foreach ($line in @(P $ns ls -F '#{session_name}=#{session_group}=#{session_grouped}')) {
        $parts = "$line".Split('=')
        if ($parts.Count -eq 3) { $map[$parts[0]] = "$($parts[1])/$($parts[2])" }
    }
    $map
}
function Wait-Session($ns, $name) {
    for ($i = 0; $i -lt 50; $i++) {
        P $ns has-session -t $name | Out-Null
        if ($LASTEXITCODE -eq 0) { return $true }
        Start-Sleep -Milliseconds 200
    }
    $false
}
function Warm-Pid($dir, $ns) {
    $f = Join-Path $dir "${ns}____warm__.pid"
    if (Test-Path $f) { ((Get-Content $f -Raw).Trim() -split ':')[0] }
}
function Wait-Warm($dir, $ns) {
    for ($i = 0; $i -lt 80; $i++) {
        if (Test-Path (Join-Path $dir "${ns}____warm__.port")) { return $true }
        Start-Sleep -Milliseconds 250
    }
    $false
}
# One line on a session's control connection, as a key binding or the
# command prompt sends it.
function Send-Line($dir, $base, $line) {
    $port = [int](Get-Content (Join-Path $dir "$base.port") -Raw).Trim()
    $key = (Get-Content (Join-Path $dir "$base.key") -Raw).Trim()
    $tcp = [Net.Sockets.TcpClient]::new('127.0.0.1', $port)
    try {
        $stream = $tcp.GetStream()
        $writer = [IO.StreamWriter]::new($stream)
        $writer.NewLine = "`n"
        $writer.WriteLine("AUTH $key")
        $writer.WriteLine($line)
        $writer.Flush()
        $stream.ReadTimeout = 8000
        $buf = New-Object byte[] 512
        try { $n = $stream.Read($buf, 0, 512); [Text.Encoding]::ASCII.GetString($buf, 0, $n).Trim() } catch { '' }
    } finally { $tcp.Close() }
}

Write-Host "[1] CLI new-session -t, no standby" -ForegroundColor Yellow
$ns = "nsg1_$PID"; $null = New-Case $ns
P $ns new-session -d -s a | Out-Null
$out = P $ns new-session -d -s b -t a
Check "new-session -d -s b -t a exit" $LASTEXITCODE 0
$g = Groups $ns
Check "b group/grouped" $g['b'] 'a/1'
Check "a group/grouped (the target joins)" $g['a'] 'a/1'
Check "show -v -t b session-group" ((P $ns show -v -t b session-group) -join ' ') 'a'
P $ns kill-server | Out-Null

Write-Host "[2] CLI new-session -t with a standby" -ForegroundColor Yellow
$ns = "nsg2_$PID"; $dir = New-Case $ns -Warm
P $ns new-session -d -s a | Out-Null
if (Wait-Warm $dir $ns) {
    $standby = Warm-Pid $dir $ns
    P $ns new-session -d -s b -t a | Out-Null
    Check "new-session -d -s b -t a exit" $LASTEXITCODE 0
    $g = Groups $ns
    Check "b group/grouped" $g['b'] 'a/1'
    Check "a group/grouped" $g['a'] 'a/1'
    Check "the standby was not claimed" (Warm-Pid $dir $ns) $standby
    P $ns new-session -d -s plain | Out-Null
    $g = Groups $ns
    Check "a plain new-session joins no group" $g['plain'] '/0'
    if ((Wait-Warm $dir $ns) -and (Warm-Pid $dir $ns) -ne $standby) { Write-Pass "a plain new-session still claims the standby" }
    else { Write-Fail "a plain new-session did not claim the standby ($standby)" }
} else {
    Write-Fail "no standby appeared"
}
P $ns kill-server | Out-Null

Write-Host "[3] the target in a group, a target in another group, no such target" -ForegroundColor Yellow
$ns = "nsg3_$PID"; $null = New-Case $ns
P $ns new-session -d -s a | Out-Null
P $ns new-session -d -s b -t a | Out-Null
P $ns new-session -d -s c -t b | Out-Null
P $ns new-session -d -s w | Out-Null
P $ns set -t w session-group work | Out-Null
P $ns new-session -d -s x -t w | Out-Null
$out = P $ns new-session -d -s d -t nope
Check "new-session -d -s d -t nope exit" $LASTEXITCODE 0
Check "new-session -d -s d -t nope output" ($out -join ' ') ''
$g = Groups $ns
Check "c joins b's group" $g['c'] 'a/1'
Check "x joins w's group" $g['x'] 'work/1'
Check "w keeps its group" $g['w'] 'work/1'
Check "d joins the group nope" $g['d'] 'nope/1'
P $ns kill-server | Out-Null

Write-Host "[4] the control line of a key binding or the command prompt" -ForegroundColor Yellow
$ns = "nsg4_$PID"; $dir = New-Case $ns
P $ns new-session -d -s a | Out-Null
P $ns new-session -d -s t | Out-Null
$reply = Send-Line $dir "${ns}__a" 'new-session -d -s c -t t'
Write-Info "reply to new-session -d: '$reply'"
$reply = Send-Line $dir "${ns}__a" 'new-session -s e -t a'
Write-Info "reply to new-session: '$reply'"
if (-not (Wait-Session $ns c)) { Write-Fail "session c never appeared" }
if (-not (Wait-Session $ns e)) { Write-Fail "session e never appeared" }
Start-Sleep -Milliseconds 500
$g = Groups $ns
Check "-d: c joins t's group" $g['c'] 't/1'
Check "-d: t joins it too" $g['t'] 't/1'
Check "attached: e joins the group of a (the server it was sent to)" $g['e'] 'a/1'
Check "attached: a joins it too" $g['a'] 'a/1'
P $ns kill-server | Out-Null

Write-Host "[5] source-file and if-shell on the target's own server" -ForegroundColor Yellow
$ns = "nsg5_$PID"; $dir = New-Case $ns
P $ns new-session -d -s a | Out-Null
P $ns new-session -d -s j | Out-Null
$file = Join-Path $dir 'group.conf'
Set-Content -Path $file -Value 'new-session -d -s k -t j'
P $ns source-file -t j $file | Out-Null
P $ns if-shell -t a true 'new-session -d -s m -t a' | Out-Null
if (-not (Wait-Session $ns k)) { Write-Fail "session k never appeared" }
if (-not (Wait-Session $ns m)) { Write-Fail "session m never appeared" }
Start-Sleep -Milliseconds 500
$g = Groups $ns
Check "source-file: k joins j's group" $g['k'] 'j/1'
Check "source-file: j joins it too" $g['j'] 'j/1'
Check "if-shell: m joins a's group" $g['m'] 'a/1'
Check "if-shell: a joins it too" $g['a'] 'a/1'
P $ns kill-server | Out-Null

foreach ($ns in $script:Namespaces) { & $PSMUX -L $ns kill-server 2>&1 | Out-Null }
Remove-Item -Recurse -Force $Root -EA SilentlyContinue
Write-Host "`n=== Results ===" -ForegroundColor Cyan
Write-Host "  Passed: $script:TestsPassed"
Write-Host "  Failed: $script:TestsFailed"
exit $script:TestsFailed

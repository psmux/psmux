# Issue #1180: the command line of `show-options`: -p with -A or a name that is no pane
# option, -H, -q with a target that is not there, and wrong flags.
#
# tmux 3.8 (7f2a35ad), cmd-show-options.c and options.c:
#   show -pA @w       a pane inherits from its window and the global window
#                     table, so a value of the session is an invalid option
#   show -p nosuch    invalid option: nosuch, exit 1 (it printed nothing)
#   show -H           the hooks of the scope too (it was an unknown flag)
#   show -g <hook>    the hook's commands (it printed the name only)
#   show -q -t gone   nothing, exit 0 (it printed the error, exit 1)
#   show -Z           unknown flag, over TCP and in control mode too
#
# Every route runs in the default mode and in PSMUX_SERVER_MODE=shared.
#
# Isolation: private USERPROFILE, PSMUX_DATA_DIR and config, a unique -L
# namespace per case, cleanup by `-L <ns> kill-server` only. Set
# PSMUX_TEST_BIN to test another binary.

$ErrorActionPreference = "Continue"
$PSMUX = if ($env:PSMUX_TEST_BIN) { $env:PSMUX_TEST_BIN } else { (Get-Command psmux -EA Stop).Source }
$script:TestsPassed = 0; $script:TestsFailed = 0

function Write-Pass($msg) { Write-Host "  [PASS] $msg" -ForegroundColor Green; $script:TestsPassed++ }
function Write-Fail($msg) { Write-Host "  [FAIL] $msg" -ForegroundColor Red; $script:TestsFailed++ }
function Write-Head($msg) { Write-Host "`n--- $msg ---" -ForegroundColor Yellow }
function Is($name, $got, $want) {
    if ("$got" -ceq "$want") { Write-Pass "$name -> [$want]" } else { Write-Fail "$name gave [$got], expected [$want]" }
}

Write-Host "binary: $PSMUX ($(& $PSMUX -V))" -ForegroundColor Cyan
Get-ChildItem Env: | Where-Object Name -match '^(PSMUX_|TMUX)|^NO_COLOR$|^SHELL$' | ForEach-Object { Remove-Item "Env:$($_.Name)" }
$savedProfile = $env:USERPROFILE
$TAG  = [guid]::NewGuid().ToString('N').Substring(0, 6)
$root = Join-Path ([System.IO.Path]::GetTempPath()) ("psmux_soa_" + $TAG)
New-Item -ItemType Directory -Force (Join-Path $root 'data') | Out-Null
$env:USERPROFILE = $root
$env:PSMUX_DATA_DIR = Join-Path $root 'data'
$emptyConf = Join-Path $root 'empty.conf'
'' | Set-Content $emptyConf
$env:PSMUX_CONFIG_FILE = $emptyConf

$namespaces = New-Object System.Collections.Generic.List[string]
$processes = New-Object System.Collections.Generic.List[object]
$script:ns = ''
function New-Ns($name) { $script:ns = "soa$name$TAG"; $namespaces.Add($script:ns) }
# Run psmux in the current namespace and return its trimmed output.
function P { (& $PSMUX -L $script:ns @args 2>&1 | Out-String).Trim() }
function Wait-Until([scriptblock]$cond, [int]$ms = 10000) {
    $deadline = (Get-Date).AddMilliseconds($ms)
    while ((Get-Date) -lt $deadline) { if (& $cond) { return $true }; Start-Sleep -Milliseconds 100 }
    [bool](& $cond)
}
function Start-Session($name) {
    P new-session -d -s $name | Out-Null
    $up = Wait-Until { & $PSMUX -L $script:ns has-session -t $name 2>$null; $LASTEXITCODE -eq 0 }
    if (-not $up) { Write-Fail "session $name never appeared" }
    $up
}
# One raw line on a one-shot connection, as a script talking TCP sends it.
function Tcp($session, $line) {
    $pf = Get-ChildItem -Recurse -Force $root -Filter "$($script:ns)__$session.port" | Select-Object -First 1
    $c = New-Object System.Net.Sockets.TcpClient
    $c.Connect('127.0.0.1', [int](Get-Content $pf.FullName -Raw).Trim())
    $st = $c.GetStream(); $st.ReadTimeout = 5000
    $sw = New-Object System.IO.StreamWriter($st, (New-Object System.Text.UTF8Encoding($false))); $sw.AutoFlush = $true
    $sr = New-Object System.IO.StreamReader($st)
    $sw.WriteLine("AUTH " + (Get-Content (Join-Path $pf.DirectoryName "$($script:ns)__$session.key") -Raw).Trim()); $null = $sr.ReadLine()
    $sw.WriteLine($line)
    $text = try { $sr.ReadToEnd() } catch { '' }
    $c.Close()
    $text.Trim()
}
# A control mode client attached to $session. The attach itself answers with
# a block, which is read here so that each line's own block comes next.
function Start-Control($session) {
    $psi = [System.Diagnostics.ProcessStartInfo]::new($PSMUX, "-L $($script:ns) -C attach-session -t $session")
    $psi.UseShellExecute = $false; $psi.CreateNoWindow = $true
    $psi.RedirectStandardInput = $true; $psi.RedirectStandardOutput = $true; $psi.RedirectStandardError = $true
    $p = [System.Diagnostics.Process]::Start($psi)
    $processes.Add($p)
    $null = Read-Block $p
    $p
}
# Send one line and return the block it makes.
function Control($p, $line) {
    $p.StandardInput.Write("$line`n"); $p.StandardInput.Flush()
    Read-Block $p
}
# The next block as "end: body" or "error: body".
function Read-Block($p) {
    $body = @(); $in = $false
    $deadline = (Get-Date).AddSeconds(10)
    while ((Get-Date) -lt $deadline) {
        $read = $p.StandardOutput.ReadLineAsync()
        if (-not $read.Wait(10000) -or $null -eq $read.Result) { break }
        $l = $read.Result.TrimEnd("`r")
        if ($l -match '^%begin ') { $in = $true; $body = @(); continue }
        if ($in -and $l -match '^%(end|error) ') { return "$($Matches[1]): $($body -join '|')" }
        if ($in) { $body += $l }
    }
    'no reply'
}

# A command's output on one line and its exit code.
function Rc { $o = (& $PSMUX -L $script:ns @args 2>&1 | Out-String).Trim() -replace "`r?`n", '/'; "rc=$LASTEXITCODE $o".Trim() }

function Test-Args($mode) {
    New-Ns "a$mode"
    if (-not (Start-Session s)) { return }
    P rename-window -t s:0 one | Out-Null; P new-window -d -t s -n two | Out-Null
    P set -g '@g' G | Out-Null; P set -t s '@s' S | Out-Null; P set -s '@v' V | Out-Null
    P set -w -t s:one '@w' 'W x' | Out-Null; P set -w -t s:two '@w2' W2 | Out-Null; P set -gw '@gw' GW | Out-Null
    P set -p -t s:one '@p' P | Out-Null

    Write-Head "$mode 1. show -p reads the pane, and with -A its window tables"
    Is 'show -p @p'         (Rc show -p -t s:one '@p')         'rc=0 @p P'
    Is 'show -p @w'         (Rc show -p -t s:one '@w')         'rc=1 psmux: invalid option: @w'
    Is 'show -pA @w'        (Rc show -pA -t s:one '@w')        'rc=0 @w* "W x"'
    Is 'show -pAv @w'       (Rc show -pAv -t s:one '@w')       'rc=0 W x'
    Is 'show -pA @gw'       (Rc show -pA -t s:one '@gw')       'rc=0 @gw* GW'
    Is 'show -pA -t two @w2' (Rc show -pA -t s:two '@w2')      'rc=0 @w2* W2'
    Is 'show -pA -t two @w' (Rc show -pA -t s:two '@w')        'rc=1 psmux: invalid option: @w'
    foreach ($n in '@s', '@g', '@v') {
        Is "show -pA $n"    (Rc show -pA -t s:one $n)          "rc=1 psmux: invalid option: $n"
        Is "show -pqA $n"   (Rc show -pqA -t s:one $n)         'rc=0'
    }
    Is 'show -ps @v'        (Rc show -ps -t s:one '@v')        'rc=0 @v V'
    Is 'show -p nosuch'     (Rc show -p -t s:one nosuch)       'rc=1 psmux: invalid option: nosuch'
    Is 'show -pq nosuch'    (Rc show -pq -t s:one nosuch)      'rc=0'
    Is 'show -p remain-on-exit'  (Rc show -p -t s:one remain-on-exit)  'rc=0'
    Is 'show -pA remain-on-exit' (Rc show -pA -t s:one remain-on-exit) 'rc=0 remain-on-exit* off'
    Is 'show -p mode-keys'  (Rc show -p -t s:one mode-keys)    'rc=0'
    Is 'show -pA mode-keys' (Rc show -pA -t s:one mode-keys)   'rc=0 mode-keys* emacs'
    Is 'show -pA status-left-length' (Rc show -pA -t s:one status-left-length) 'rc=0 status-left-length* 10'
    P set -s escape-time 20 | Out-Null
    Is 'show -p escape-time' (Rc show -p -t s:one escape-time) 'rc=0 escape-time 20'
    Is 'show -p'            (Rc show -p -t s:one)              'rc=0 @p P'

    Write-Head "$mode 2. -H and hooks by name"
    Is 'show -H, none set'  (@(& $PSMUX -L $script:ns show -t s -H) -join '/') (@(& $PSMUX -L $script:ns show -t s) -join '/')
    P set-hook -g after-new-window 'display-message a' | Out-Null
    P set-hook -ga after-new-window 'display-message b' | Out-Null
    P set-hook -gw window-resized 'display-message w' | Out-Null
    Is 'show -g hook'       (Rc show -g after-new-window)      'rc=0 after-new-window[0] display-message a/after-new-window[1] display-message b'
    Is 'show -gv hook[1]'   (Rc show -gv 'after-new-window[1]') 'rc=0 display-message b'
    Is 'show -gH hook'      (Rc show -gH after-new-window)     'rc=0 after-new-window[0] display-message a/after-new-window[1] display-message b'
    Is 'show -g, an empty hook' (Rc show -g after-kill-pane)   'rc=0 after-kill-pane'
    Is 'show, an empty hook' (Rc show -t s after-kill-pane)    'rc=0'
    foreach ($scope in @('-g'), @('-t', 's'), @('-gw'), @('-w', '-t', 's:one'), @('-s'), @('-p', '-t', 's:one'), @('-gv')) {
        $plain = @(& $PSMUX -L $script:ns show @scope)
        $flags = @($scope | Where-Object { $_ -ne '-gv' })
        $hooks = if ($scope[0] -eq '-s') { @() } elseif ($scope[0] -eq '-gv') { @('display-message a', 'display-message b') } else { @(& $PSMUX -L $script:ns show-hooks @flags) }
        $all = @(& $PSMUX -L $script:ns show -H @scope)
        Is "show -H $scope is show $scope and its hooks" ($all -join '/') (($plain + $hooks) -join '/')
    }
    Is 'show -H -F'         (Rc show -w -t s:one -H -F '#{option_name}:#{option_is_hook}') 'rc=0 automatic-rename:0/@w:0/window-resized:1'

    Write-Head "$mode 3. -q hides a target that is not there"
    foreach ($case in @('show', '-t', 'gone'), @('show', '-t', 'gone', 'status'), @('show', '-w', '-t', 's:gone'),
                      @('show', '-w', '-t', 's:gone', 'mode-keys'), @('show', '-p', '-t', '%99'), @('show', '-p', '-t', '%99', '@p'),
                      @('show', '-p', '-t', 's:one.9'), @('show', '-t', '@99')) {
        $rest = $case[1..($case.Count - 1)]
        $loud = Rc show @rest
        if ($loud -match '^rc=1 psmux: (no such session|can''t find (window|pane)): ') { Write-Pass "$case -> [$loud]" } else { Write-Fail "$case gave [$loud], expected an error" }
        Is "show -q $rest"  (Rc show -q @rest)                 'rc=0'
    }
    Is 'show -q nosuch'     (Rc show -q nosuch)                'rc=0'
    Is 'the list goes on after -q' (Rc show -wq -t s:gone ';' show -gv status-left-length) 'rc=0 10'

    Write-Head "$mode 4. a wrong command line"
    Is 'show -Z'            (Rc show -Z)                       'rc=1 psmux: show-options: unknown flag -Z'
    Is 'show -q -Z'         (Rc show -q -Z)                    'rc=1 psmux: show-options: unknown flag -Z'
    Is 'two names'          (Rc show -g status mouse)          'rc=1 psmux: show-options: too many arguments (need at most 1)'
    Is 'flags after the name still work' (Rc show -v -w '@w' -t s:one) 'rc=0 W x'

    Write-Head "$mode 5. TCP and control mode"
    Is 'TCP -Z'             (Tcp s 'show-options -Z')          'ERROR: unknown flag -Z'
    Is 'TCP two names'      (Tcp s 'show-options -g status mouse') 'ERROR: too many arguments (need at most 1)'
    Is 'TCP -H'             (Tcp s 'show-options -wH -t s:one') "automatic-rename off`n@w `"W x`"`nwindow-resized[0] display-message w"
    Is 'TCP -pA @w'         (Tcp s 'show-options -pA -t s:one @w') '@w* "W x"'
    Is 'TCP -q -t'          (Tcp s 'show-options -wq -t s:gone') ''
    $c = Start-Control s
    Is 'control -Z'         (Control $c 'show-options -Z')     'error: unknown flag -Z'
    Is 'control two names'  (Control $c 'show-options -g status mouse') 'error: too many arguments (need at most 1)'
    Is 'control -H'         (Control $c 'show-options -wH -t s:one') 'end: automatic-rename off|@w "W x"|window-resized[0] display-message w'
    Is 'control -g hook'    (Control $c 'show-options -g after-new-window') 'end: after-new-window[0] display-message a|after-new-window[1] display-message b'
    Is 'control -pA @w'     (Control $c 'show-options -pA -t s:one @w') 'end: @w* "W x"'
    Is 'control -pA @s'     (Control $c 'show-options -pA -t s:one @s') 'error: invalid option: @s'
    Is 'control -p nosuch'  (Control $c 'show-options -p nosuch') 'error: invalid option: nosuch'
    Is 'control -t'         (Control $c 'show-options -w -t s:gone') "error: can't find window: gone"
    Is 'control -q -t'      (Control $c 'show-options -wq -t s:gone') 'end: '
}

try {
    Test-Args 'default'
    $env:PSMUX_SERVER_MODE = 'shared'
    Test-Args 'shared'
}
finally {
    foreach ($p in $processes) { try { if (-not $p.HasExited) { $p.Kill() } } catch {} }
    foreach ($mode in 'shared', $null) {
        if ($mode) { $env:PSMUX_SERVER_MODE = $mode } else { Remove-Item Env:PSMUX_SERVER_MODE -EA SilentlyContinue }
        foreach ($n in $namespaces) { & $PSMUX -L $n kill-server 2>$null | Out-Null }
    }
    Remove-Item Env:PSMUX_DATA_DIR, Env:PSMUX_CONFIG_FILE -ErrorAction SilentlyContinue
    $env:USERPROFILE = $savedProfile
    Start-Sleep -Milliseconds 500
    Remove-Item -Recurse -Force $root -ErrorAction SilentlyContinue
}

Write-Host "`nResults: $($script:TestsPassed) passed, $($script:TestsFailed) failed" -ForegroundColor Cyan
exit $script:TestsFailed

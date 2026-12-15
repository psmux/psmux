# Issue #1171: `show-options -F format` and `show-window-options -F format` (tmux 3.8,
# cmd-show-options.c:185-258): one line per option, made by the format, with
# the option's name, value, array key and kind in the `option_*` variables.
# Before it, every form was refused with `unknown flag -F`.
#
# THE ORACLE: the values expected in parts 1, 2, 4 and 5 were printed by tmux
# 3.8 (7f2a35ad) for the same commands. Listings keep psmux's own order.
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
$root = Join-Path ([System.IO.Path]::GetTempPath()) ("psmux_sof_" + $TAG)
New-Item -ItemType Directory -Force (Join-Path $root 'data') | Out-Null
$env:USERPROFILE = $root
$env:PSMUX_DATA_DIR = Join-Path $root 'data'
$emptyConf = Join-Path $root 'empty.conf'
'' | Set-Content $emptyConf
$env:PSMUX_CONFIG_FILE = $emptyConf

$namespaces = New-Object System.Collections.Generic.List[string]
$processes = New-Object System.Collections.Generic.List[object]
$script:ns = ''
function New-Ns($name) { $script:ns = "sof$name$TAG"; $namespaces.Add($script:ns) }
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

$ALL = '#{option_name}|#{option_array_key}|#{option_has_array_key}|#{option_has_value}|#{option_is_array}|#{option_is_hook}|#{option_is_parent}|#{option_is_string}|#{option_is_user}|#{option_value_only}|#{option_value}'
# The same without trimming: output as it is, line ends as |.
function Raw { (& $PSMUX -L $script:ns @args 2>&1 | Out-String) -replace "`r", '' -replace "`n", '/' }

function Test-Format($mode) {
    Write-Head "$mode 1. every variable, for a user option in each table"
    New-Ns "a$mode"
    if (-not (Start-Session s)) { return }
    P set -g '@g' 'G "q" v' | Out-Null; P set -t s '@s' S | Out-Null; P set -s '@v' V | Out-Null
    P set -w -t s '@w' W | Out-Null; P set -p -t s '@p' P | Out-Null; P set -gw '@gw' GW | Out-Null
    Is 'show -g @g'    (P show -g -F $ALL '@g')          '@g||0|1|0|0|0|1|1|0|G "q" v'
    Is 'show @s'       (P show -t s -F $ALL '@s')        '@s||0|1|0|0|0|1|1|0|S'
    Is 'show -s @v'    (P show -s -F $ALL '@v')          '@v||0|1|0|0|0|1|1|0|V'
    Is 'show -w @w'    (P show -w -t s -F $ALL '@w')     '@w||0|1|0|0|0|1|1|0|W'
    Is 'show -p @p'    (P show -p -t s -F $ALL '@p')     '@p||0|1|0|0|0|1|1|0|P'
    Is 'show -gw @gw'  (P show -gw -F $ALL '@gw')        '@gw||0|1|0|0|0|1|1|0|GW'
    Is 'show -A @g'    (P show -A -t s -F $ALL '@g')     '@g||0|1|0|0|1|1|1|0|G "q" v'
    Is 'show -pA @w'   (P show -pA -t s -F $ALL '@w')    '@w||0|1|0|0|1|1|1|0|W'
    Is 'show -pA @gw'  (P show -pA -t s -F $ALL '@gw')   '@gw||0|1|0|0|1|1|1|0|GW'
    Is 'show -gv @g'   (P show -gv -F $ALL '@g')         '@g||0|1|0|0|0|1|1|1|G "q" v'

    Write-Head "$mode 2. options of the table, arrays and hooks"
    Is 'a choice is no string'  (P show -g -F $ALL status-justify)  'status-justify||0|1|0|0|0|0|0|0|left'
    P set -g default-size 80x24 | Out-Null
    Is 'a size is a string'     (P show -g -F $ALL default-size)    'default-size||0|1|0|0|0|1|0|0|80x24'
    Is 'a key is no string'     (P show -g -F $ALL prefix)          'prefix||0|1|0|0|0|0|0|0|C-b'
    Is 'one array element'      (P show -g -F $ALL 'update-environment[1]')  'update-environment|1|1|1|1|0|0|1|0|0|KRB5CCNAME'
    Is 'an inherited element'   (P show -A -t s -F $ALL 'update-environment[1]')  'update-environment|1|1|1|1|0|1|1|0|0|KRB5CCNAME'
    Is 'an element not set'     (P show -g -F $ALL 'update-environment[99]') 'update-environment|99|1|1|1|0|0|1|0|0|'
    Is 'a line per element'     (@(& $PSMUX -L $script:ns show -s -F '#{option_name}#{option_array_key}' command-alias) -join ' ') 'command-alias0 command-alias1 command-alias2 command-alias3 command-alias4 command-alias5'
    Is 'an empty array'         (P show -s -F $ALL user-keys)       'user-keys||0|0|1|0|0|1|0|0|'
    Is 'an empty array with -v' (P show -sv -F $ALL user-keys)      'user-keys||0|0|1|0|0|1|0|1|'
    P set -gw 'pane-colours[3]' red | Out-Null
    Is 'pane-colours'           (P show -gw -F $ALL pane-colours)   'pane-colours|3|1|1|1|0|0|0|0|0|red'
    P set-hook -g after-new-window 'display-message x' | Out-Null
    Is 'a hook'                 (P show -g -F $ALL after-new-window) 'after-new-window|0|1|1|1|1|0|0|0|0|display-message x'
    Is 'an inherited option'    (P show -A -t s -F $ALL status-justify) 'status-justify||0|1|0|0|1|0|0|0|left'
    P set -w -t s mode-keys vi | Out-Null; P set -w -t s remain-on-exit on | Out-Null
    Is 'show -w, its own'       (P show -w -t s -F $ALL remain-on-exit) 'remain-on-exit||0|1|0|0|0|0|0|0|on'
    Is 'show -gw'               (P show -gw -F $ALL mode-keys)      'mode-keys||0|1|0|0|0|0|0|0|emacs'
    Is 'showw'                  (P showw -t s -F '#{option_name}=#{option_value}' remain-on-exit) 'remain-on-exit=on'
    Is 'show -w, not its own'   (P show -w -t s -F $ALL window-style) ''
    Is 'show -wA of it'         (P show -wA -t s -F '#{option_name}|#{option_is_parent}' window-style) 'window-style|1'
    Is 'show -w of an option of the session' (P show -w -t s -F $ALL status-left) ''
    Is 'show-window-options -g' (P show-window-options -g -F '#{option_name}=#{option_value}' mode-keys) 'mode-keys=emacs'

    Is 'show -p of an option of the session, not set there' (P show -p -t s -F $ALL status-left) ''
    Is 'show -pA of it'         (P show -pA -t s -F '#{option_name}|#{option_is_parent}' status-left) 'status-left|1'

    Write-Head "$mode 3. listings"
    Is 'show -w'  (Raw show -w -t s -F '#{option_name}=#{option_value}') 'remain-on-exit=on/@w=W/'
    Is 'show -p'  (Raw show -p -t s -F '#{option_name}=#{option_value}') '@p=P/'
    $bare = @(& $PSMUX -L $script:ns show -g | ForEach-Object { ($_ -split '[ \[]')[0] } | Select-Object -Unique) -join ' '
    $made = @(& $PSMUX -L $script:ns show -g -F '#{option_name}' | Select-Object -Unique) -join ' '
    Is 'show -g -F names the options show -g lists' $made $bare
    $bare = @(& $PSMUX -L $script:ns show -s | ForEach-Object { ($_ -split '[ \[]')[0] } | Select-Object -Unique) -join ' '
    $made = @(& $PSMUX -L $script:ns show -s -F '#{option_name}' | Select-Object -Unique) -join ' '
    Is 'show -s -F names the options show -s lists' $made $bare
    $session = @(& $PSMUX -L $script:ns show -t s -F '#{?option_is_user,#{option_name},}' | Where-Object { $_ }) -join ' '
    Is "show -F lists the session's own user options" $session '@s'

    Write-Head "$mode 4. the format"
    Is 'an empty format'        (Raw show -g -F '' status)          '/'
    Is 'no variable'            (P show -g -F 'lit' status)         'lit'
    Is 'no strftime'            (P show -g -F '%H %%' status)       '%H %%'
    Is 'spaces and quotes'      (P show -g -F 'a  "b" ''c'' #{option_name}' status) 'a  "b" ''c'' status'
    Is 'a backslash'            (P show -g -F 'C:\x\#{option_name}' status) 'C:\x\status'
    Is 'semicolons inside'      (P show -g -F 'a;b ; #{option_name}' status) 'a;b ; status'
    Is 'a conditional'          (P show -g -F '#{?option_is_string,str,other}' status-left) 'str'
    Is 'a modifier'             (P show -g -F '#{=3:option_value}' '@g') 'G "'
    Is 'expanded value'         (P show -t s -F '#{E:option_value}' -A status-left) '[s]'
    Is 'cluster -gF'            (P show -gF 'y#{option_name}' status) 'ystatus'
    Is 'attached -Fformat'      (P show -g '-Fx#{option_name}' status) 'xstatus'
    Is 'the last -F counts'     (P show -g -F a -F 'b#{option_name}' status) 'bstatus'
    Is '-F after the name'      (P show -g status -F 'x#{option_name}') 'xstatus'
    Is '-- before the name'     (P show -g -F '#{option_name}' -- status) 'status'
    Is 'letters in the format are no flags' (P show -g -F '-wsv' status) '-wsv'
    Is 'empty outside show'     (P display -p -t s '#{option_name}|#{option_value}|') '||'

    Write-Head "$mode 5. the target"
    P rename-window -t s:0 one | Out-Null; P new-window -d -t s -n two | Out-Null
    Wait-Until { (P list-windows -t s -F '#{window_name}') -match 'two' } | Out-Null
    P set -w -t s:two '@w' W2 | Out-Null
    Is '-t s:two'          (P show -w -t s:two -F '#{window_name} #{option_value}' '@w') 'two W2'
    Is '-t after the name'  (P show -w -F '#{window_name} #{option_value}' '@w' -t s:two) 'two W2'
    Is '-t s:one'          (P show -w -t s:one -F '#{window_name} #{option_value}' '@w') 'one W'
    Is '-F before -t'      (P show -w -F '#{window_name} #{option_value}' -t s:two '@w') 'two W2'
    $pane = P display -p -t s:two '#{pane_id}'
    P set -p -t $pane '@p' P2 | Out-Null
    Is "-p -t $pane"       (P show -p -t $pane -F '#{pane_id} #{option_value}' '@p') "$pane P2"
    Is '-p -t s:two.0'     (P show -p -t s:two.0 -F '#{option_value}' '@p') 'P2'

    Write-Head "$mode 6. refusals"
    Is 'a name no table holds'  (P show -t s -F x '@g') 'psmux: invalid option: @g'
    & $PSMUX -L $script:ns show -t s -F x '@g' 2>$null | Out-Null; Is 'its exit code' $LASTEXITCODE 1
    Is 'an unknown name'        (P show -g -F x nosuch) 'psmux: invalid option: nosuch'
    Is '-q'                     (P show -q -t s -F x '@g') ''
    & $PSMUX -L $script:ns show -q -t s -F x '@g' 2>$null | Out-Null; Is '-q exit code' $LASTEXITCODE 0
    & $PSMUX -L $script:ns show -g -F 2>$null | Out-Null; Is '-F with no format, exit code' $LASTEXITCODE 1
    Is 'another unknown flag'   (P show -g -Z -F x status) 'psmux: show-options: unknown flag -Z'

    Write-Head "$mode 7. other routes"
    Is 'one shot TCP'           (Tcp s "show-options -g -F `"#{option_name} = #{option_value}`" status-justify") 'status-justify = left'
    Is 'one shot TCP, refused'  (Tcp s 'show-options -g -F x nosuch') 'ERROR: invalid option: nosuch'
    $c = Start-Control s
    Is 'control mode'           (Control $c 'show-options -g -F "#{option_name} = #{option_value}" status-justify') 'end: status-justify = left'
    Is 'control mode, -v'       (Control $c 'show -gv -F "#{option_name}" status-justify') 'end: status-justify'
    Is 'control mode, listing'  (Control $c 'show-options -w -F "#{option_name}=#{option_value}"') 'end: automatic-rename=off|remain-on-exit=on|@w=W'
    Is 'control mode, refused'  (Control $c 'show-options -F x @nosuch') 'error: invalid option: @nosuch'
    Is 'a list on the CLI'      (@(& $PSMUX -L $script:ns show -g -F 'a#{option_name}' status ';' show -g -F 'b#{option_name}' mouse) -join ' ') 'astatus bmouse'

    Write-Head "$mode 8. without -F nothing changes"
    Is 'show -g'                (P show -g status-justify)          'status-justify left'
    Is 'show -gv'               (P show -gv status-justify)         'left'
    Is 'show -g @g'             (P show -g '@g')                    '@g "G \"q\" v"'
    Is 'show -gw pane-colours'  (P show -gw pane-colours)           'pane-colours[3] red'
}

try {
    Test-Format 'default'
    $env:PSMUX_SERVER_MODE = 'shared'
    Test-Format 'shared'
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

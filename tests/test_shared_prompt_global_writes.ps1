# #798 shared server: a server wide write typed at an attached client's
# command prompt, or run by a key binding, reaches every session of the
# server. tmux keeps one server option table and one global table
# (options.c, cmd-set-option.c), so `set -s`, `set -g`, `setw -g` and
# `set -g @user` typed in session A are what `show -t B` reads too. The CLI
# and hooks already spread them in the shared server; the prompt and a
# binding go over the client's persistent connection, and stayed in A.
#
# In the default mode every session is its own server, so B keeps its own
# values there: that is checked too, so the default path stays unchanged.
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
$script:Namespaces = @()
function Write-Pass($msg) { Write-Host "  [PASS] $msg" -ForegroundColor Green; $script:TestsPassed++ }
function Write-Fail($msg) { Write-Host "  [FAIL] $msg" -ForegroundColor Red; $script:TestsFailed++ }
function Check($name, $got, $want) {
    if ("$got" -ceq "$want") { Write-Pass "$name = '$got'" } else { Write-Fail "$name`n      expected: [$want]`n      got:      [$got]" }
}

$TempHome = Join-Path ([System.IO.Path]::GetTempPath()) ("psmux_sgw_" + [guid]::NewGuid().ToString('N').Substring(0, 8))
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
# C-b : LINE Enter, as typed.
function Prompt([string]$line) { "02,w400,3a,w500,$(Hex $line),w300,0d,w800" }
# C-b KEY.
function Key([string]$k) { "02,w400,$(Hex $k),w800" }
function Wait-Session($ns, $s) {
    for ($i = 0; $i -lt 60; $i++) { & $PSMUX -L $ns has-session -t $s 2>$null; if ($LASTEXITCODE -eq 0) { return }; Start-Sleep -Milliseconds 250 }
}
function Show($ns, [string[]]$a) { ((& $PSMUX -L $ns @a 2>$null) | ForEach-Object { "$_" }) -join '|' }

$clientVars = @("PSMUX_SESSION", "PSMUX_SESSION_NAME", "PSMUX_PANE", "PSMUX_TARGET_SESSION", "TMUX", "TMUX_PANE", "PSMUX_VT_INPUT")

# One run: B detached, then a client of A under the pseudoconsole host types
# the prompt lines and presses the bound keys. Returns the namespace.
function Run-Mode($mode) {
    $env:PSMUX_SERVER_MODE = $mode
    $ns = "sgw_" + [guid]::NewGuid().ToString('N').Substring(0, 6)
    $script:Namespaces += $ns
    $conf = Join-Path $TempHome "c_$ns.conf"
    @(
        "set -g default-shell '$POWERSHELL -NoLogo -NoProfile'",
        'bind y set -g @bound yes',
        'bind z set -s user-keys[3] zzz'
    ) -join "`n" | Set-Content $conf -Encoding ASCII
    $env:PSMUX_CONFIG_FILE = $conf
    # The server logs one `shared-spread` line per write it spreads.
    $env:PSMUX_SERVER_DEBUG = "1"
    & $PSMUX -L $ns new-session -d -s B 2>&1 | Out-Null
    Remove-Item Env:PSMUX_SERVER_DEBUG -EA SilentlyContinue
    Wait-Session $ns B
    $steps = @(
        (Prompt 'set -s user-keys[0] abc'),
        (Prompt 'set -g @g yes'),
        (Prompt 'set -g status-left XYZ'),
        (Prompt 'setw -g mode-keys vi'),
        (Prompt 'set @local yes'),
        (Prompt 'set -ga @app x'),
        (Prompt 'set -ga -t B: @appb y'),
        (Key 'y'),
        (Key 'z')
    ) -join ','
    foreach ($k in $clientVars) { Remove-Item "Env:\$k" -EA SilentlyContinue }
    $env:PSMUX_VT_INPUT = "1"
    $p = Start-Process -FilePath $VTHOST -WindowStyle Hidden -PassThru `
        -ArgumentList @("w7000,$steps,h1500", "`"$PSMUX`"", "-L", $ns, "new-session", "-A", "-s", "A")
    $script:OpenedPids += $p.Id
    Remove-Item Env:PSMUX_VT_INPUT -EA SilentlyContinue
    if (-not $p.WaitForExit(60000)) { Stop-Process -Id $p.Id -Force -EA SilentlyContinue }
    # The CLI's own route, after the client's: spread on the listener only.
    & $PSMUX -L $ns set -ga -t A: '@cli' 'z' 2>&1 | Out-Null
    Start-Sleep -Milliseconds 500
    return $ns
}

function Values($ns, $t) {
    [ordered]@{
        'user-keys[0] (prompt, set -s)' = Show $ns @('show-options', '-sv', '-t', $t, 'user-keys[0]')
        '@g (prompt, set -g)'           = Show $ns @('show', '-gqv', '-t', $t, '@g')
        'status-left (prompt, set -g)'  = Show $ns @('show', '-gv', '-t', $t, 'status-left')
        'mode-keys (prompt, setw -g)'   = Show $ns @('show', '-gwv', '-t', $t, 'mode-keys')
        '@bound (binding, set -g)'      = Show $ns @('show', '-gqv', '-t', $t, '@bound')
        'user-keys[3] (binding, set -s)' = Show $ns @('show-options', '-sv', '-t', $t, 'user-keys[3]')
        '@local (prompt, session only)' = Show $ns @('show', '-qv', '-t', $t, '@local')
        '@app (prompt, set -ga, once)' = Show $ns @('show', '-gqv', '-t', $t, '@app')
        '@appb (prompt, set -ga -t B:, once)' = Show $ns @('show', '-gqv', '-t', $t, '@appb')
        '@cli (CLI, set -ga, once)' = Show $ns @('show', '-gqv', '-t', $t, '@cli')
    }
}

$set = [ordered]@{
    'user-keys[0] (prompt, set -s)' = 'abc'; '@g (prompt, set -g)' = 'yes'; 'status-left (prompt, set -g)' = 'XYZ'
    'mode-keys (prompt, setw -g)' = 'vi'; '@bound (binding, set -g)' = 'yes'; 'user-keys[3] (binding, set -s)' = 'zzz'
    '@local (prompt, session only)' = 'yes'; '@app (prompt, set -ga, once)' = 'x'; '@appb (prompt, set -ga -t B:, once)' = 'y'; '@cli (CLI, set -ga, once)' = 'z'
}
$untouched = [ordered]@{
    'user-keys[0] (prompt, set -s)' = ''; '@g (prompt, set -g)' = ''; 'status-left (prompt, set -g)' = '[#S] '
    'mode-keys (prompt, setw -g)' = 'emacs'; '@bound (binding, set -g)' = ''; 'user-keys[3] (binding, set -s)' = ''
    '@local (prompt, session only)' = ''; '@app (prompt, set -ga, once)' = ''; '@appb (prompt, set -ga -t B:, once)' = 'y'; '@cli (CLI, set -ga, once)' = ''
}

Write-Host "`n=== #798 shared: server wide writes from the prompt and bindings ===" -ForegroundColor Cyan
Write-Host "  Binary: $PSMUX"
$savedMode = $env:PSMUX_SERVER_MODE
try {
    Write-Host "`n[1] shared server: B sees what A's prompt and bindings set" -ForegroundColor Yellow
    $ns = Run-Mode 'shared'
    $a = Values $ns A; $b = Values $ns B
    foreach ($k in $set.Keys) { Check "A $k" $a[$k] $set[$k] }
    foreach ($k in $set.Keys) {
        # A session option without -g stays in A, as in tmux.
        $want = if ($k -like '@local*') { '' } else { $set[$k] }
        Check "B $k" $b[$k] $want
    }
    # Each write is spread once, whichever route it came by: the prompt's
    # (the attached client's connection), the forward of `-t B:` (B's
    # listener) and the CLI's (A's listener). A second spread would also
    # be a second delivery: a sibling's delivered line must not spread again.
    $log = Get-ChildItem $TempHome -Recurse -Filter 'server_debug.log' -EA SilentlyContinue | Select-Object -First 1
    if (-not $log) {
        Write-Fail "no server_debug.log under the private data dir"
    } else {
        $lines = @(Get-Content $log.FullName | Where-Object { $_ -like '*shared-spread*' })
        foreach ($w in @('@g', '@app', '@appb', '@cli', '@bound', 'status-left', 'user-keys[0]', 'user-keys[3]')) {
            # The logged line quotes its words (`set -ga "@cli" "z"`).
            $n = @($lines | Where-Object { ($_ -split '\s+' | ForEach-Object { $_.Trim('"', "'") }) -contains $w }).Count
            Check "the write of $w was spread once" $n 1
        }
        Check "the session option @local was not spread" @($lines | Where-Object { ($_ -split '\s+' | ForEach-Object { $_.Trim('"', "'") }) -contains '@local' }).Count 0
    }
    & $PSMUX -L $ns kill-server 2>&1 | Out-Null

    Write-Host "`n[2] default mode: a server per session, B keeps its own (unchanged)" -ForegroundColor Yellow
    $ns = Run-Mode 'per-session'
    $a = Values $ns A; $b = Values $ns B
    foreach ($k in $set.Keys) {
        # -t B: went to B's own server; A's globals are A's server's.
        $want = if ($k -like '@appb*') { '' } else { $set[$k] }
        Check "A $k" $a[$k] $want
    }
    foreach ($k in $untouched.Keys) { Check "B $k" $b[$k] $untouched[$k] }
    & $PSMUX -L $ns kill-server 2>&1 | Out-Null
}
catch {
    Write-Fail "exception: $_"
}
finally {
    $env:PSMUX_SERVER_MODE = $savedMode
    foreach ($n in $script:Namespaces) {
        foreach ($m in 'shared', 'per-session') { $env:PSMUX_SERVER_MODE = $m; & $PSMUX -L $n kill-server 2>&1 | Out-Null }
    }
    $env:PSMUX_SERVER_MODE = $savedMode
    Start-Sleep -Milliseconds 500
    foreach ($id in $script:OpenedPids) { try { Stop-Process -Id $id -Force -EA SilentlyContinue } catch {} }
    Remove-Item -Recurse -Force $TempHome -EA SilentlyContinue
}

Write-Host "`n=== Results: $($script:TestsPassed) passed, $($script:TestsFailed) failed ===" -ForegroundColor Cyan
exit $script:TestsFailed

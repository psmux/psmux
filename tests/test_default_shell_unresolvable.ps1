# A default-shell that names no program falls back to psmux's default shell.
#
# tmux 3.8 never fails a pane over default-shell: set-option refuses one that
# is not a suitable shell (options.c, checkshell), and spawn replaces a stored
# one that fails checkshell with _PATH_BSHELL (spawn.c). psmux takes a bare
# name looked up on PATH as well (a psmux extension), and when that name
# found nothing every spawn failed: new-session with
#   spawn shell error: CreateProcessW `"bash -l"` ... cannot find the file
# and new-window and split-window with "create window failed". That is what
# a bare `default-shell bash` does on a machine with Git for Windows (which
# puts no bash on PATH) and no WSL. Now the pane gets the default shell.
#
# The shell name below exists nowhere, so the suite means the same on every
# machine. Own -L namespace and PSMUX_DATA_DIR; cleanup with -L <ns> kill-server.

$ErrorActionPreference = "Continue"
$script:Pass = 0; $script:Fail = 0
function Write-Pass($m) { Write-Host "  [PASS] $m" -ForegroundColor Green; $script:Pass++ }
function Write-Fail($m) { Write-Host "  [FAIL] $m" -ForegroundColor Red; $script:Fail++ }

$PSMUX = if ($env:PSMUX_TEST_BIN) { $env:PSMUX_TEST_BIN } else { (Get-Command psmux -EA Stop).Source }
$work = Join-Path $env:TEMP "psmux_dsu_$PID"
New-Item -ItemType Directory -Force $work | Out-Null
$env:PSMUX_DATA_DIR = Join-Path $work "data"; New-Item -ItemType Directory -Force $env:PSMUX_DATA_DIR | Out-Null
$env:PSMUX_CONFIG_FILE = Join-Path $work "psmux.conf"
foreach ($v in 'PSMUX_SESSION','PSMUX_SESSION_NAME','PSMUX_PANE','TMUX','TMUX_PANE') { Remove-Item "env:$v" -EA SilentlyContinue }
$MISSING = "psmux-no-such-shell-$(Get-Random)"
$namespaces = @()
Write-Host "=== default-shell that names no program ($MISSING) ===" -ForegroundColor Cyan
Write-Host "psmux: $PSMUX ($(& $PSMUX -V | Select-Object -Last 1))"

function Test-DefaultShellPane([string]$ns, [string]$target, [string]$what) {
    $sw = [Diagnostics.Stopwatch]::StartNew(); $img = ''
    while ($sw.ElapsedMilliseconds -lt 10000) {
        $pp = (& $PSMUX -L $ns display-message -p -t $target '#{pane_pid}' 2>$null)
        if ($pp -match '^\d+$') { $img = [string](Get-CimInstance Win32_Process -Filter "ProcessId=$pp" -EA SilentlyContinue).ExecutablePath; if ($img) { break } }
        Start-Sleep -Milliseconds 200
    }
    if ($img -match '\\(pwsh|powershell)\.exe$') { Write-Pass "$what runs the default shell ($img)" }
    else { Write-Fail "${what}: pane image '$img'" }
}

# 1. Cold: the config names the missing shell, new-session -d.
# automatic-rename off: the window names checked below are the ones given at creation.
Set-Content $env:PSMUX_CONFIG_FILE "set -g default-shell $MISSING`nset -g automatic-rename off"
$ns = "dsu1_$PID"; $namespaces += $ns
$out = (& $PSMUX -L $ns new-session -d -s s -x 100 -y 20 2>&1 | Out-String).Trim()
if ($LASTEXITCODE -eq 0) { Write-Pass "cold new-session succeeds" } else { Write-Fail "cold new-session rc=$LASTEXITCODE : $out" }
Test-DefaultShellPane $ns 's' 'the cold session pane'
$out = (& $PSMUX -L $ns new-window -t s 2>&1 | Out-String).Trim()
if ($LASTEXITCODE -eq 0) { Write-Pass "new-window succeeds" } else { Write-Fail "new-window rc=$LASTEXITCODE : $out" }
Test-DefaultShellPane $ns 's:1' 'the new window'
$out = (& $PSMUX -L $ns split-window -t s:1 2>&1 | Out-String).Trim()
if ($LASTEXITCODE -eq 0) { Write-Pass "split-window succeeds" } else { Write-Fail "split-window rc=$LASTEXITCODE : $out" }
Test-DefaultShellPane $ns 's:1.1' 'the split pane'
# The windows are named after the shell that runs, not the configured name.
foreach ($w in 0, 1) {
    $name = (& $PSMUX -L $ns display-message -p -t "s:$w" '#{window_name}' 2>&1 | Out-String).Trim()
    if ($name -match '^(pwsh|powershell)$') { Write-Pass "window $w is named '$name'" }
    else { Write-Fail "window $w is named '$name', expected the default shell's name" }
}
# A start directory on the fallback pane gets the PowerShell re-home, not
# bash's: the pane must answer in it.
$dir = Join-Path $work "start dir"; New-Item -ItemType Directory -Force $dir | Out-Null
& $PSMUX -L $ns new-window -t s -c $dir 2>&1 | Out-Null
Start-Sleep -Seconds 3
$cur = (& $PSMUX -L $ns display-message -p -t s:2 '#{pane_current_path}' 2>&1 | Out-String).Trim()
# Compared by a marker file, not by text: %TEMP% may be an 8.3 short path
# (PSMUXT~1) while psmux reports the long form.
$mark = "dsu_mark_$PID.txt"; Set-Content (Join-Path $dir $mark) 'x'
if ($cur -and (Test-Path -LiteralPath (Join-Path $cur $mark))) { Write-Pass "new-window -c lands in the start directory ($cur)" }
else { Write-Fail "new-window -c: pane_current_path '$cur', expected '$dir'" }
& $PSMUX -L $ns kill-server 2>&1 | Out-Null

# 2. Runtime: the option is set on a running server, then new-window.
Set-Content $env:PSMUX_CONFIG_FILE ""
$ns = "dsu2_$PID"; $namespaces += $ns
& $PSMUX -L $ns new-session -d -s s -x 100 -y 20 2>&1 | Out-Null
Start-Sleep -Seconds 2
& $PSMUX -L $ns set -g default-shell $MISSING 2>&1 | Out-Null
$out = (& $PSMUX -L $ns new-window -t s 2>&1 | Out-String).Trim()
if ($LASTEXITCODE -eq 0) { Write-Pass "new-window after a runtime set succeeds" } else { Write-Fail "new-window after a runtime set rc=$LASTEXITCODE : $out" }
Test-DefaultShellPane $ns 's:1' 'the window after a runtime set'
& $PSMUX -L $ns kill-server 2>&1 | Out-Null

foreach ($n in $namespaces) { & $PSMUX -L $n kill-server 2>&1 | Out-Null }
Remove-Item -Recurse -Force $work -EA SilentlyContinue
Write-Host "`nPASS: $script:Pass  FAIL: $script:Fail"
exit $script:Fail

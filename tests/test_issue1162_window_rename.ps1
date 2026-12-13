# Issue #1162: window (tab) names changed when they should not, or did not
# change back. tmux rules (names.c, input.c, options-table.c):
#   * automatic-rename on: the name follows #{pane_current_command} (the
#     foreground process of the active pane), re-evaluated after pane output,
#     at most every 500 ms.
#   * automatic-rename off: the program never renames the window.
#   * OSC 0 / OSC 2 (what SetConsoleTitle produces through ConPTY) set the
#     PANE title only. Only `ESC k name ESC \` renames a window, and only with
#     allow-rename on (default off).
#
# Cases (stand in programs from issue1162_standin.cs; farx sets a title like Far):
#   C1 auto off, attached new session: name stays pwsh (issue: became the pwsh.exe path)
#   C2 auto on, nvimx then q: nvimx, then back to pwsh
#   C3 auto on, `fzfx && farx` then q in fzfx: farx without a key press
#   C4 auto off, fzfx: stays pwsh
#   C5 auto off, nvimx: stays pwsh
#   C6 auto off, farx sets title "Far Title": name stays pwsh, pane_title is the title
#   C7 auto on, farx sets title: name is farx (the command, not the title)
#
# Names are read only after a quiet wait with no queries, then once.
# Isolation: own -L namespace per case, own PSMUX_DATA_DIR and config.
$ErrorActionPreference = 'Continue'
$env:PSMUX_RUN_NOPAUSE = '1'
$PSMUX = if ($env:PSMUX_TEST_BIN) { $env:PSMUX_TEST_BIN } elseif ($env:PSMUX_VMFARM_BIN) { "$env:PSMUX_VMFARM_BIN\psmux.exe" } else { (Get-Command psmux -EA Stop).Source }
$script:Passed = 0; $script:Failed = 0
function Write-Pass($m) { Write-Host "  [PASS] $m" -ForegroundColor Green; $script:Passed++ }
function Write-Fail($m) { Write-Host "  [FAIL] $m" -ForegroundColor Red; $script:Failed++ }
function Write-Info($m) { Write-Host "  [INFO] $m" -ForegroundColor DarkCyan }
foreach ($v in 'PSMUX_SESSION','PSMUX_SESSION_NAME','PSMUX_PANE','TMUX','TMUX_PANE','PSMUX','SHELL') { Remove-Item "env:$v" -EA SilentlyContinue }
Write-Host "psmux: $PSMUX  $(& $PSMUX -V)"

$tag = [Guid]::NewGuid().ToString('N').Substring(0, 6)
$work = Join-Path $env:TEMP "psmux-i1162-$tag"
$bin = Join-Path $work 'bin'
New-Item -ItemType Directory -Force $bin | Out-Null
$env:PSMUX_DATA_DIR = Join-Path $work 'data'
New-Item -ItemType Directory -Force $env:PSMUX_DATA_DIR | Out-Null

$csc = 'C:\Windows\Microsoft.NET\Framework64\v4.0.30319\csc.exe'
$src = Join-Path $PSScriptRoot 'issue1162_standin.cs'
foreach ($n in 'nvimx', 'fzfx', 'farx') { & $csc /nologo /out:"$bin\$n.exe" $src 2>&1 | Out-Null }
if (-not (Test-Path "$bin\farx.exe")) { Write-Fail 'could not build the stand in programs'; exit 1 }

$clients = @()
function Start-Case([string]$name, [string[]]$lines) {
    $ns = "i1162$tag$name"
    $conf = Join-Path $work "$name.conf"
    Set-Content -Path $conf -Value ($lines -join "`n")
    $env:PSMUX_CONFIG_FILE = $conf
    $p = Start-Process -FilePath $PSMUX -ArgumentList '-L', $ns, 'new-session', '-s', 's' -PassThru
    $script:clients += $p
    for ($i = 0; $i -lt 80; $i++) { & $PSMUX -L $ns has-session -t s 2>$null | Out-Null; if ($LASTEXITCODE -eq 0) { break }; Start-Sleep -Milliseconds 250 }
    return $ns
}
function Wait-Prompt($ns) {
    for ($i = 0; $i -lt 60; $i++) { if ((& $PSMUX -L $ns capture-pane -p -t s 2>$null | Out-String) -match 'PS ') { return }; Start-Sleep -Milliseconds 250 }
}
function Name($ns) { ((& $PSMUX -L $ns display -p -t s '#{window_name}') | Out-String).Trim() }
function Expect($ns, [string]$label, [string]$want, [int]$quietMs = 2500) {
    Start-Sleep -Milliseconds $quietMs
    $got = Name $ns
    if ($got -eq $want) { Write-Pass "${label}: '$got'" } else {
        Write-Fail "${label}: '$got', want '$want'"
        $cc = ((& $PSMUX -L $ns display -p -t s '#{pane_current_command}|#{automatic-rename}|#{pane_pid}') | Out-String).Trim()
        Write-Info "  pane_current_command|automatic-rename|pane_pid: $cc"
        & $PSMUX -L $ns capture-pane -p -t s 2>$null | Where-Object { "$_".Trim() } | Select-Object -Last 4 | ForEach-Object { Write-Info "  | $_" }
    }
}
function Run($ns, [string]$cmd) { & $PSMUX -L $ns send-keys -t s $cmd Enter | Out-Null }
function Stop-Case($ns) { & $PSMUX -L $ns kill-server 2>&1 | Out-Null }

try {
    Write-Host "`n=== #1162 window names ===" -ForegroundColor Cyan

    # C1: automatic-rename off, the name a new session starts with must stay.
    $ns = Start-Case 'c1' @('set -g automatic-rename off')
    $first = Name $ns
    Write-Info "C1 name right after start: '$first'"
    $seen = @($first)
    foreach ($ms in 500, 1000, 1500, 2000, 3000) { Start-Sleep -Milliseconds 500; $seen += Name $ns }
    Start-Sleep -Seconds 3
    Expect $ns 'C1 auto off: name after 6 s is still the first name' $first 0
    Write-Info "C1 timeline: $($seen -join ' | ')"
    if ($first -ne 'pwsh') { Write-Fail "C1 first name '$first', want 'pwsh'" } else { Write-Pass "C1 first name pwsh" }
    Stop-Case $ns

    # C2: automatic-rename on, nvimx then quit: back to pwsh.
    $ns = Start-Case 'c2' @('set -g automatic-rename on')
    Wait-Prompt $ns
    Expect $ns 'C2 setup: shell' 'pwsh'
    Run $ns "& '$bin\nvimx.exe'"
    Expect $ns 'C2 nvimx running' 'nvimx'
    & $PSMUX -L $ns send-keys -t s q | Out-Null
    Expect $ns 'C2 after nvimx exits, back to pwsh' 'pwsh' 3000
    Stop-Case $ns

    # C3: automatic-rename on, fzfx then farx in one command line.
    $ns = Start-Case 'c3' @('set -g automatic-rename on')
    Wait-Prompt $ns
    # `;` would split the send-keys argument; pwsh's `&&` runs farx after fzfx.
    Run $ns "& '$bin\fzfx.exe' && & '$bin\farx.exe' --title 'Far Title'"
    Expect $ns 'C3 fzfx running' 'fzfx'
    & $PSMUX -L $ns send-keys -t s q | Out-Null
    Expect $ns 'C3 farx after fzfx, no key pressed' 'farx' 3000
    Stop-Case $ns

    # C4, C5: automatic-rename off, a program does not rename.
    $ns = Start-Case 'c45' @('set -g automatic-rename off')
    Wait-Prompt $ns
    Run $ns "& '$bin\fzfx.exe'"
    Expect $ns 'C4 auto off, fzfx: unchanged' 'pwsh'
    & $PSMUX -L $ns send-keys -t s q | Out-Null
    Start-Sleep -Milliseconds 500
    Run $ns "& '$bin\nvimx.exe'"
    Expect $ns 'C5 auto off, nvimx: unchanged' 'pwsh'
    & $PSMUX -L $ns send-keys -t s q | Out-Null
    Stop-Case $ns

    # C6: automatic-rename off, a program that sets the console title.
    $ns = Start-Case 'c6' @('set -g automatic-rename off')
    Wait-Prompt $ns
    Run $ns "& '$bin\farx.exe' --title 'Far Title'"
    Expect $ns 'C6 auto off, farx sets a title: window name unchanged' 'pwsh'
    $pt = ((& $PSMUX -L $ns display -p -t s '#{pane_title}') | Out-String).Trim()
    if ($pt -like '*Far Title*') { Write-Pass "C6 pane_title carries the title: '$pt'" } else { Write-Info "C6 pane_title: '$pt'" }
    Stop-Case $ns

    # C7: automatic-rename on, title set: name is the command.
    $ns = Start-Case 'c7' @('set -g automatic-rename on')
    Wait-Prompt $ns
    Run $ns "& '$bin\farx.exe' --title 'Far Title'"
    Expect $ns 'C7 auto on, farx sets a title: name is the command' 'farx'
    Stop-Case $ns
}
finally {
    foreach ($c in $clients) { if ($c -and -not $c.HasExited) { try { $c.Kill() } catch {} } }
    Get-ChildItem $env:PSMUX_DATA_DIR -Filter '*.port' -EA SilentlyContinue | ForEach-Object {
        $n = $_.BaseName -replace '__.*$', ''; & $PSMUX -L $n kill-server 2>&1 | Out-Null }
    Remove-Item Env:PSMUX_CONFIG_FILE -EA SilentlyContinue
    Remove-Item -Recurse -Force $work -EA SilentlyContinue
}
Write-Host "`nResult: $script:Passed passed, $script:Failed failed"
if ($script:Failed -gt 0) { exit 1 } else { exit 0 }

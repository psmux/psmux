# Issue #1230: the server's prompts (the copy mode search and goto line prompts, a
# command-prompt a copy mode key opens, and customize mode's prompts) take
# their keys, typed text and pastes through the one prompt every prompt shares
# (src/prompt.rs), so `status-keys vi`, the history and the paste rule are the
# ones every prompt has, as in tmux.
#
# THE ORACLE: tmux 3.8a (f07aba2f9), measured with the same keys in a nested
# client. Every prompt there is the same prompt (prompt.c at tag 3.8a): under
# `status-keys vi` Escape enters command mode and `x` deletes, at the copy mode
# prompts and at customize mode's (mode-tree.c:1798). A paste is the keys it is
# made of: its line end is Enter, and what follows is copy mode keys once the
# prompt has closed.
#
#   tmux 3.8a, measured                                        expected here
#   `status-keys vi`, copy mode `/` `abc` Escape `x`            (search down) ab
#   `status-keys vi`, goto line `12` Escape `x`                 (goto line) 1
#   copy mode `?`, paste `line3<newline>q`                      searched line3, q left copy mode
#   customize mode `C-s`, `abc` Escape `x` (vi)                 (search) ab
#   customize mode `C-s`, paste `abc<newline>def`               the search ran, the prompt closed
#   customize mode `C-s` `status` Enter, then `C-s` Up          (search) status
#
# customize mode's search and filter walk the search history the copy mode
# search walks (PROMPT_TYPE_SEARCH, mode-tree.c:1786 and :1799). tmux's goto
# line prompt walks the command history, which psmux keeps in the client;
# psmux's goto line prompt, which the server runs, keeps a history of its own,
# and the check below is for that.
#
# The copy mode prompts are drawn on the status line, so those checks read the
# console of the attached client (tests\conread.cs). Customize mode's prompt
# is read from `dump-state`. Keys go in through tests\injector.cs. A paste
# goes in as a bracketed paste on the VT route (PSMUX_VT_INPUT=1, as WezTerm
# and ssh reach psmux) through tests\paste_host_injector.cs.
#
# Every check runs in the default server mode and with PSMUX_SERVER_MODE=shared.
# Set PSMUX_TEST_BIN to test a binary that is not on PATH.

[Console]::OutputEncoding = [System.Text.Encoding]::UTF8
$OutputEncoding = [System.Text.Encoding]::UTF8
$ErrorActionPreference = "Continue"
$PSMUX = if ($env:PSMUX_TEST_BIN) { $env:PSMUX_TEST_BIN } else { (Get-Command psmux -EA Stop).Source }
$script:TestsPassed = 0; $script:TestsFailed = 0; $script:TestsSkipped = 0

function Write-Pass($m) { Write-Host "  [PASS] $m" -ForegroundColor Green; $script:TestsPassed++ }
function Write-Fail($m) { Write-Host "  [FAIL] $m" -ForegroundColor Red; $script:TestsFailed++ }
function Write-Head($m) { Write-Host "`n--- $m ---" -ForegroundColor Yellow }
function Is($label, $got, $want) {
    if ([string]$got -ceq [string]$want) { Write-Pass "$label -> [$want]" } else { Write-Fail "$label gave [$got], expected [$want]" }
}

Write-Host "binary: $PSMUX ($((& $PSMUX -V) -join ' '))" -ForegroundColor Cyan
Get-ChildItem Env: | Where-Object Name -match '^(PSMUX_|TMUX)|^NO_COLOR$|^SHELL$' | ForEach-Object { Remove-Item "Env:$($_.Name)" }
$savedProfile = $env:USERPROFILE
$TAG  = [guid]::NewGuid().ToString('N').Substring(0, 6)
$root = Join-Path ([System.IO.Path]::GetTempPath()) ("psmux_psv_" + $TAG)
New-Item -ItemType Directory -Force (Join-Path $root 'data') | Out-Null
$env:USERPROFILE = $root
$env:PSMUX_DATA_DIR = Join-Path $root 'data'
$conf = Join-Path $root 'psv.conf'
$shell = Join-Path $env:SystemRoot 'System32\WindowsPowerShell\v1.0\powershell.exe'
"set -g default-shell $shell`nset -g status-interval 0`nset -g mode-keys vi" | Set-Content $conf -Encoding ascii
$env:PSMUX_CONFIG_FILE = $conf
$env:PSMUX_NO_WARM = '1'
Push-Location $root

$csc = Join-Path ([Runtime.InteropServices.RuntimeEnvironment]::GetRuntimeDirectory()) 'csc.exe'
if (-not (Test-Path $csc)) { $csc = "$env:SystemRoot\Microsoft.NET\Framework64\v4.0.30319\csc.exe" }
foreach ($tool in 'conread', 'injector', 'paste_host_injector') {
    & $csc /nologo /optimize "/out:$root\$tool.exe" (Join-Path $PSScriptRoot "$tool.cs") 2>&1 | Out-Null
    if (-not (Test-Path "$root\$tool.exe")) {
        Write-Fail "could not build tests\$tool.cs"
        $env:USERPROFILE = $savedProfile
        exit 1
    }
}

$S = 'm'
$script:ns = ''; $script:client = $null
$namespaces = New-Object System.Collections.Generic.List[string]
$clients = New-Object System.Collections.Generic.List[object]

function P { (& $PSMUX -L $script:ns @args 2>&1 | Out-String).TrimEnd("`r", "`n") }
function Wait-Until([scriptblock]$cond, [int]$ms = 10000) {
    $deadline = (Get-Date).AddMilliseconds($ms)
    while ((Get-Date) -lt $deadline) { if (& $cond) { return $true }; Start-Sleep -Milliseconds 80 }
    [bool](& $cond)
}
function Keys([string]$spec, [int]$settle = 300) {
    & "$root\injector.exe" $script:client.Id $spec | Out-Null
    Start-Sleep -Milliseconds $settle
}
function Screen {
    $o = Join-Path $root 'screen.txt'
    Start-Process -FilePath "$root\conread.exe" -ArgumentList "$($script:client.Id)", '-u' -Wait -WindowStyle Hidden -RedirectStandardOutput $o | Out-Null
    Get-Content $o -Encoding UTF8
}
# The copy mode prompt on the status line, label and text, or <none>.
function CopyPrompt {
    foreach ($l in Screen) {
        if ($l -match '(\((?:search (?:up|down)|goto line)\) .*?)\s*$') { return $Matches[1] }
    }
    '<none>'
}
# One command over a connection of its own; the reply as text.
function Tcp([string]$line) {
    $port = (Get-Content (Join-Path $env:PSMUX_DATA_DIR "$($script:ns)__$S.port") -Raw).Trim()
    $key  = (Get-Content (Join-Path $env:PSMUX_DATA_DIR "$($script:ns)__$S.key") -Raw).Trim()
    $t = [System.Net.Sockets.TcpClient]::new('127.0.0.1', [int]$port)
    $t.ReceiveTimeout = 5000
    $st = $t.GetStream()
    $bytes = [Text.Encoding]::UTF8.GetBytes("AUTH $key`n$line`n")
    $st.Write($bytes, 0, $bytes.Length); $st.Flush()
    $t.Client.Shutdown([System.Net.Sockets.SocketShutdown]::Send)
    $r = [IO.StreamReader]::new($st, [Text.Encoding]::UTF8)
    $text = try { $r.ReadToEnd() } catch { '' }
    $t.Close()
    $text
}
function State {
    foreach ($l in ((Tcp 'dump-state') -split "`n")) {
        if ($l.StartsWith('{')) { return $l | ConvertFrom-Json }
    }
}
# customize mode's open prompt and its text, or <none>.
function CustPrompt {
    $s = State
    if (-not $s.customize_active) { return '<none>' }
    if (-not $s.customize_prompt) { return '<closed>' }
    "$($s.customize_prompt): $($s.customize_edit_buf)"
}
function InMode { P display-message -p -t $S '#{pane_in_mode}' }
function Enter-Copy {
    P copy-mode -t $S | Out-Null
    Wait-Until { (InMode) -eq '1' } 3000 | Out-Null
}
function Leave-Copy {
    for ($i = 0; $i -lt 3 -and (InMode) -eq '1'; $i++) { P send-keys -t $S -X cancel | Out-Null; Start-Sleep -Milliseconds 300 }
}
# A bracketed paste, as a terminal sends one to a client on the VT route.
function BPaste([string]$text) {
    $f = Join-Path $root 'bp.txt'; $e = [char]27
    [IO.File]::WriteAllText($f, "$e[200~$text$e[201~", (New-Object Text.UTF8Encoding($false)))
    & "$root\paste_host_injector.exe" $script:client.Id host 60 "@$f" | Out-Null
    Start-Sleep -Milliseconds 1000
}
function Start-Client([switch]$Vt) {
    if ($script:client -and -not $script:client.HasExited) { $script:client.Kill(); Start-Sleep -Milliseconds 800 }
    if ($Vt) { $env:PSMUX_VT_INPUT = '1' }
    $script:client = Start-Process -FilePath $PSMUX -ArgumentList '-L', $script:ns, 'attach-session', '-t', $S -PassThru
    Remove-Item Env:PSMUX_VT_INPUT -ErrorAction SilentlyContinue
    $clients.Add($script:client)
    if (-not (Wait-Until { (P display-message -p -t $S '#{session_attached}') -eq '1' } 20000)) { Write-Fail 'the client never attached'; return $false }
    Start-Sleep -Milliseconds 800
    $true
}

function Test-Mode([string]$mode) {
    Write-Host "`n========== $mode ==========" -ForegroundColor Cyan
    $script:ns = "psv$mode$TAG"; $namespaces.Add($script:ns)
    P new-session -d -s $S -n first -x 110 -y 30 | Out-Null
    P bind -T copy-mode-vi Z command-prompt -p 'zz' "set -g @z '%%'" | Out-Null
    $script:client = $null
    if (-not (Start-Client)) { return }
    Wait-Until { (P capture-pane -p -t $S) -match 'PS [A-Z]:\\' } 20000 | Out-Null
    for ($i = 1; $i -le 8; $i++) { P send-keys -t $S "echo line$i" Enter | Out-Null }
    Start-Sleep -Milliseconds 800

    Write-Head 'status-keys vi at the copy mode prompts'
    P set -g status-keys vi | Out-Null
    Start-Sleep -Milliseconds 300
    Enter-Copy
    Keys '/abc{ESC}x'
    Is 'search: abc Escape x (Escape is command mode, x deletes)' (CopyPrompt) '(search down) ab'
    Keys '{ESC}q'
    Is 'q in command mode closes the prompt, copy mode stays' "$(CopyPrompt) / $(InMode)" '<none> / 1'
    Keys ':12{ESC}x'
    Is 'goto line: 12 Escape x' (CopyPrompt) '(goto line) 1'
    Keys '{ESC}q'
    Keys 'Zabc{ESC}x{ENTER}' 500
    Is 'a binding prompt: abc Escape x Enter' "$(P show -gv '@z') / $(InMode)" 'ab / 1'
    P set -g status-keys emacs | Out-Null
    Start-Sleep -Milliseconds 300

    Write-Head 'the goto line prompt has a history'
    Keys ':3{ENTER}' 500
    Keys ':{UP}'
    Is 'goto line: Up recalls the line number last given' (CopyPrompt) '(goto line) 3'
    Keys '{ESC}'
    Leave-Copy

    Write-Head 'status-keys vi at customize mode''s prompt'
    P set -g status-keys vi | Out-Null
    Tcp 'customize-mode' | Out-Null
    if (-not (Wait-Until { (CustPrompt) -ne '<none>' } 5000)) { Write-Fail 'customize-mode did not open' }
    Keys '^s' 500
    Keys 'abc{ESC}x' 500
    Is 'search: abc Escape x' (CustPrompt) 'search: ab'
    Keys '{ESC}q' 500
    Is 'q in command mode closes the prompt, the list stays' (CustPrompt) '<closed>'
    P set -g status-keys emacs | Out-Null

    Write-Head 'customize mode''s search walks the search history'
    Keys '^s' 500
    Keys 'status{ENTER}' 500
    Keys '^s' 500
    Keys '{UP}' 500
    Is 'search: Up recalls the search last given' (CustPrompt) 'search: status'
    Keys '{ESC}' 500

    Write-Head 'a bracketed paste on the VT route'
    if (-not (Start-Client -Vt)) { return }
    Wait-Until { (CustPrompt) -ne '<none>' } 3000 | Out-Null
    Keys '^s' 500
    BPaste "line`rdef"
    Is 'customize mode: the line end answers the search' (CustPrompt) '<closed>'
    Keys 'q' 500
    Wait-Until { (CustPrompt) -eq '<none>' } 3000 | Out-Null
    Enter-Copy
    Keys '/abcd{LEFT}{LEFT}'
    BPaste 'XY'
    Is 'copy mode search: the paste goes in at the cursor' (CopyPrompt) '(search down) abXYcd'
    Keys '{ESC}'
    Keys '?'
    BPaste "line3`rq"
    Is 'its line end runs the search, and q is copy mode''s again' "$(P display-message -p -t $S '#{pane_search_string}') / $(InMode)" 'line3 / 0'
    Enter-Copy
    Keys ':'
    BPaste "2`rq"
    Is 'goto line: the line end goes to the line, and q is copy mode''s again' "$(CopyPrompt) / $(InMode)" '<none> / 0'
    Leave-Copy
}

try {
    Test-Mode 'default'
    $env:PSMUX_SERVER_MODE = 'shared'
    Test-Mode 'shared'
}
finally {
    foreach ($c in $clients) { try { if (-not $c.HasExited) { $c.Kill() } } catch {} }
    foreach ($mode in 'shared', $null) {
        if ($mode) { $env:PSMUX_SERVER_MODE = $mode } else { Remove-Item Env:PSMUX_SERVER_MODE -EA SilentlyContinue }
        foreach ($n in $namespaces) { & $PSMUX -L $n kill-server 2>$null | Out-Null }
    }
    Start-Sleep -Milliseconds 500
    Remove-Item Env:PSMUX_DATA_DIR, Env:PSMUX_CONFIG_FILE, Env:PSMUX_NO_WARM, Env:PSMUX_VT_INPUT -ErrorAction SilentlyContinue
    $env:USERPROFILE = $savedProfile
    Pop-Location
    Remove-Item -Recurse -Force $root -ErrorAction SilentlyContinue
}

Write-Host "`nResults: $script:TestsPassed passed, $script:TestsFailed failed, 0 skipped"
exit $script:TestsFailed

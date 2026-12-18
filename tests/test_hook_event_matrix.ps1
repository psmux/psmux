# Which notification hooks fire for which command, compared with tmux.
#
# Part A: every tmux 3.8 hook name (options-table.c) is accepted by set-hook.
# Part B: one global hook per notification name appends "<name>," to @log;
#         each step runs one command and prints the hooks it fired. The
#         expected column is what tmux 3.4 (WSL, own -L) fired for the same
#         step, plus the 3.8 source where 3.8 adds a hook.
# Part C (tmux 3.8 source; tmux 3.4 still fired notification hooks from a
#         hook's commands, 3.8 hooks_event_cb skips them): the named gaps: rename-session fires session-renamed once, and not
#         for an unchanged name; rename-window fires window-renamed once; in
#         shared mode a hook's new-session fires no session-created.
# Runs in default mode and PSMUX_SERVER_MODE=shared, isolated: private
# USERPROFILE, PSMUX_DATA_DIR, a unique -L namespace, cleanup by -L kill-server.
param([string]$Exe)
$ErrorActionPreference = 'Continue'
if (-not $Exe) { $Exe = (Get-Command psmux -ErrorAction SilentlyContinue).Source }
if (-not $Exe) { $Exe = Join-Path $PSScriptRoot '..\target\release\psmux.exe' }
$Exe = (Resolve-Path $Exe).Path
"psmux = $Exe"
& $Exe -V

$root = Join-Path $env:TEMP ("hookmatrix-" + [guid]::NewGuid().ToString('N').Substring(0, 8))
New-Item -ItemType Directory $root | Out-Null
$savedProfile = $env:USERPROFILE
$savedData = $env:PSMUX_DATA_DIR
$savedMode = $env:PSMUX_SERVER_MODE
$fail = 0; $pass = 0
function Ok([string]$m) { "PASS $m"; $script:pass++ }
function Bad([string]$m) { "FAIL $m"; $script:fail++ }

$notify = @('alert-activity','alert-bell','alert-silence','client-active','client-attached','client-created','client-closed','client-detached','client-focus-in','client-focus-out','client-resized','client-session-changed','client-light-theme','client-dark-theme','command-error','marked-pane-changed','pane-activity','pane-bell','pane-command-finished','pane-command-started','pane-created','pane-died','pane-exited','pane-focus-in','pane-focus-out','pane-mode-changed','pane-mode-entered','pane-mode-exited','pane-moved','pane-prompt-closed','pane-prompt-opened','pane-resized','pane-set-clipboard','pane-shell-prompt','pane-title-changed','session-closed','session-created','session-added-to-group','session-renamed','session-removed-from-group','session-window-changed','window-created','window-closed','window-layout-changed','window-linked','window-pane-changed','window-renamed','window-resized','window-unzoomed','window-zoomed','window-unlinked')
$after = @('bind-key','capture-pane','copy-mode','display-message','display-panes','kill-pane','list-buffers','list-clients','list-keys','list-panes','list-sessions','list-windows','load-buffer','lock-server','new-session','new-window','paste-buffer','pipe-pane','refresh-client','rename-session','rename-window','resize-pane','resize-window','save-buffer','select-layout','select-pane','select-window','send-keys','set-buffer','set-environment','set-hook','set-option','show-environment','show-messages','show-options','split-window','unbind-key') | ForEach-Object { "after-$_" }

# Hooks to watch in Part B (no client is attached, so client-* and focus
# hooks cannot fire; they are still installed to catch a wrong firing).
function Get-Log([string]$ns) {
    Start-Sleep -Milliseconds 900
    $v = & $Exe -L $ns show-options -gv '@log' 2>$null
    & $Exe -L $ns set-option -g '@log' '' 2>&1 | Out-Null
    if (-not $v) { return '' }
    # Sorted unique set, counts kept as name*N.
    $names = ([string]$v).Trim().TrimEnd(',').Split(',') | Where-Object { $_ }
    ($names | Group-Object | Sort-Object Name | ForEach-Object { if ($_.Count -gt 1) { "$($_.Name)*$($_.Count)" } else { $_.Name } }) -join ' '
}
# Only rows marked strict count; the others print what fired next to what
# tmux 3.4 fired (and 3.8 adds) so the gaps can be listed.
function Step([string]$ns, [string]$label, [string]$want, [scriptblock]$do, [string]$want38 = '', [switch]$Strict) {
    & $do 2>&1 | Out-Null
    $got = Get-Log $ns
    $w = (($want.Split(' ') | Where-Object { $_ } | Sort-Object) -join ' ')
    if ($Strict) {
        if ($got -eq $w) { Ok "B $label [$mode]: '$got'" }
        else { Bad "B $label [$mode]: got '$got' want '$w'" }
    } elseif ($got -eq $w) { "SAME B $label [$mode]: '$got'" }
    else { "DIFF B $label [$mode]: got '$got' tmux3.4 '$w' tmux3.8 adds '$want38'" }
}

foreach ($mode in 'default', 'shared') {
    $ns = "hookmx$mode" + (Get-Random -Max 99999)
    $env:PSMUX_DATA_DIR = Join-Path $root "data-$mode"; New-Item -ItemType Directory $env:PSMUX_DATA_DIR -Force | Out-Null
    $env:USERPROFILE = Join-Path $root "home-$mode"; New-Item -ItemType Directory $env:USERPROFILE -Force | Out-Null
    if ($mode -eq 'shared') { $env:PSMUX_SERVER_MODE = 'shared' } else { Remove-Item Env:PSMUX_SERVER_MODE -ErrorAction SilentlyContinue }
    "===== mode $mode ns $ns"
    & $Exe -L $ns -f NUL new-session -d -s A -x 120 -y 40 2>&1
    Start-Sleep -Milliseconds 1500

    # ---- Part A
    $missing = @()
    foreach ($h in $notify + $after) {
        $o = & $Exe -L $ns set-hook -g $h "set-option -ga @log $h," 2>&1
        if ($LASTEXITCODE -ne 0 -or $o) { $missing += $h; "-- set-hook $h -> $o" }
    }
    if ($missing.Count -eq 0) { Ok "A all $($notify.Count + $after.Count) tmux hook names accepted [$mode]" }
    else { Bad "A set-hook refused $($missing.Count) name(s) [$mode]: $($missing -join ' ')" }
    $sh = @(& $Exe -L $ns show-hooks -g 2>&1)
    $shown = $sh | ForEach-Object { ($_ -split '[\[ ]')[0] } | Sort-Object -Unique
    $notShown = @(($notify + $after) | Where-Object { $shown -notcontains $_ })
    "-- show-hooks -g does not list: $($notShown -join ' ')"
    # Part B keeps only notification hooks.
    foreach ($h in $after) { & $Exe -L $ns set-hook -gu $h 2>&1 | Out-Null }
    & $Exe -L $ns set-option -g '@log' '' 2>&1 | Out-Null
    Start-Sleep -Milliseconds 500
    $null = Get-Log $ns

    # ---- Part B (want = tmux 3.4 in WSL; [3.8] marks hooks 3.8 adds)
    Step $ns 'new-window' 'window-linked' { & $Exe -L $ns new-window -d -t A: -n w1 } 'window-created pane-created'
    Step $ns 'rename-window' 'window-renamed' { & $Exe -L $ns rename-window -t A:1 r1 } -Strict
    Step $ns 'rename-window-same' 'window-renamed' { & $Exe -L $ns rename-window -t A:1 r1 } -Strict
    Step $ns 'select-window' 'session-window-changed' { & $Exe -L $ns select-window -t A:1 }
    Step $ns 'split-window' 'window-layout-changed' { & $Exe -L $ns split-window -d -t A:1 } 'pane-created'
    Step $ns 'select-pane' 'window-pane-changed' { & $Exe -L $ns select-pane -t A:1.1 }
    Step $ns 'zoom' 'window-layout-changed' { & $Exe -L $ns resize-pane -Z -t A:1.1 } 'window-zoomed'
    Step $ns 'unzoom' 'window-layout-changed' { & $Exe -L $ns resize-pane -Z -t A:1.1 } 'window-unzoomed'
    Step $ns 'select-layout' 'window-layout-changed window-layout-changed' { & $Exe -L $ns select-layout -t A:1 even-vertical }
    Step $ns 'copy-mode' 'pane-mode-changed' { & $Exe -L $ns copy-mode -t A:1.0 } 'pane-mode-entered'
    Step $ns 'copy-mode-cancel' 'pane-mode-changed' { & $Exe -L $ns send-keys -t A:1.0 -X cancel } 'pane-mode-exited'
    Step $ns 'kill-pane' 'window-layout-changed window-pane-changed' { & $Exe -L $ns kill-pane -t A:1.1 }
    Step $ns 'rename-session' 'session-renamed' { & $Exe -L $ns rename-session -t A B } -Strict
    Step $ns 'rename-session-back' 'session-renamed' { & $Exe -L $ns rename-session -t B A } -Strict
    Step $ns 'rename-session-same' '' { & $Exe -L $ns rename-session -t A A } -Strict
    Step $ns 'new-session' 'session-created window-linked' { & $Exe -L $ns new-session -d -s other -x 80 -y 24 } 'window-created pane-created'
    Step $ns 'kill-session' 'session-closed window-unlinked' { & $Exe -L $ns kill-session -t other } 'window-closed'
    Step $ns 'kill-window' 'session-window-changed window-unlinked' { & $Exe -L $ns kill-window -t A:1 } 'window-closed' 

    # ---- Part C
    foreach ($h in $notify) { & $Exe -L $ns set-hook -gu $h 2>&1 | Out-Null }
    & $Exe -L $ns set-option -g '@c' '' 2>&1 | Out-Null
    & $Exe -L $ns set-hook -g session-renamed 'set-option -ga @c x' 2>&1
    & $Exe -L $ns rename-session -t A C1 2>&1
    Start-Sleep -Milliseconds 900
    $n = ("$(& $Exe -L $ns show-options -gv '@c' 2>$null)").Trim().Length
    if ($n -eq 1) { Ok "C session-renamed ran once [$mode]" } else { Bad "C session-renamed ran $n time(s), want 1 [$mode]" }
    & $Exe -L $ns rename-session -t C1 C1 2>&1
    Start-Sleep -Milliseconds 900
    $n = ("$(& $Exe -L $ns show-options -gv '@c' 2>$null)").Trim().Length
    if ($n -eq 1) { Ok "C session-renamed not fired for the same name [$mode]" } else { Bad "C session-renamed same name: total $n, want 1 [$mode]" }
    & $Exe -L $ns rename-session -t C1 A 2>&1
    & $Exe -L $ns set-hook -gu session-renamed 2>&1

    & $Exe -L $ns set-option -g '@c' '' 2>&1 | Out-Null
    & $Exe -L $ns set-hook -g window-renamed 'set-option -ga @c x' 2>&1
    & $Exe -L $ns rename-window -t A:0 wr 2>&1
    Start-Sleep -Milliseconds 900
    $n = ("$(& $Exe -L $ns show-options -gv '@c' 2>$null)").Trim().Length
    if ($n -eq 1) { Ok "C window-renamed ran once [$mode]" } else { Bad "C window-renamed ran $n time(s), want 1 [$mode]" }
    # A rename the pane makes itself (allow-rename, OSC 2 title): tmux
    # input.c renames through window_set_name, so window-renamed fires too.
    & $Exe -L $ns new-window -d -t A:7 -n oscw 2>&1
    Start-Sleep -Milliseconds 2500
    & $Exe -L $ns set-option -w -t A:7 automatic-rename off 2>&1
    & $Exe -L $ns set-option -g allow-rename on 2>&1
    & $Exe -L $ns set-option -g '@c' '' 2>&1 | Out-Null
    & $Exe -L $ns send-keys -t A:7 'Write-Host -NoNewline "$([char]27)]2;osct$([char]7)"' Enter 2>&1
    $wn = ''
    for ($i = 0; $i -lt 20; $i++) {
        Start-Sleep -Milliseconds 300
        $wn = & $Exe -L $ns display-message -p -t A:7 '#{window_name}' 2>&1
        if ($wn -eq 'osct') { break }
    }
    Start-Sleep -Milliseconds 900
    $n = ("$(& $Exe -L $ns show-options -gv '@c' 2>$null)").Trim().Length
    if ($wn -ne 'osct') { "-- OSC rename did not land (window name '$wn'), skipped" }
    elseif ($n -ge 1) { Ok "C window-renamed fired for the pane's own rename ($n) [$mode]" }
    else { Bad "C window-renamed did not fire for the pane's own rename [$mode]" }
    & $Exe -L $ns set-hook -gu window-renamed 2>&1
    & $Exe -L $ns set-option -g allow-rename off 2>&1
    & $Exe -L $ns kill-window -t A:7 2>&1

    # A hook's new-session fires no session-created (tmux NOHOOKS).
    & $Exe -L $ns set-option -g '@c' '' 2>&1 | Out-Null
    & $Exe -L $ns set-hook -g session-created 'set-option -ga @c x' 2>&1
    & $Exe -L $ns set-hook -g after-new-window 'new-session -d -s fromhook -x 80 -y 24' 2>&1
    & $Exe -L $ns new-window -d -t A: 2>&1
    Start-Sleep -Milliseconds 3000
    & $Exe -L $ns set-hook -gu after-new-window 2>&1
    & $Exe -L $ns set-hook -gu session-created 2>&1
    $made = & $Exe -L $ns has-session -t fromhook 2>&1; $has = $LASTEXITCODE -eq 0
    $n = ("$(& $Exe -L $ns show-options -gv '@c' 2>$null)").Trim().Length
    if (-not $has) { Bad "C hook new-session did not create the session [$mode]: $made" }
    elseif ($n -eq 0) { Ok "C hook's new-session fired no session-created [$mode]" }
    else { Bad "C hook's new-session fired session-created $n time(s), want 0 [$mode]" }

    & $Exe -L $ns kill-server 2>&1
    Start-Sleep -Milliseconds 800
}

$env:USERPROFILE = $savedProfile
if ($savedData) { $env:PSMUX_DATA_DIR = $savedData } else { Remove-Item Env:PSMUX_DATA_DIR -ErrorAction SilentlyContinue }
if ($savedMode) { $env:PSMUX_SERVER_MODE = $savedMode } else { Remove-Item Env:PSMUX_SERVER_MODE -ErrorAction SilentlyContinue }
Remove-Item $root -Recurse -Force -ErrorAction SilentlyContinue
"TOTAL PASS = $pass FAIL = $fail"
exit $fail

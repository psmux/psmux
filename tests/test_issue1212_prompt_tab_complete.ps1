# Issue #1212: Tab at the command prompt and the rename prompts completes a
# word, as tmux 3.8a does (prompt.c:1311, prompt_replace_complete at :996
# and prompt_complete at :1690, tag 3.8a). Discussion #782, item 2.
#
# Measured in tmux 3.8a through a nested client (prefix :, then the keys):
#
#   s Tab            :s save-buffer select-layout select-pane ...   (underlined)
#   sp Tab           :split
#   sp Tab Tab       :split split-pane split-window splitp
#   ... then Left    :split                       (any key drops the list)
#   new-w Tab        :new-window                  (and a space)
#   " new-w" Tab X   : new-window X               (a later word, offset 1)
#   select-pane -t sp Tab                         :select-pane -t split
#   status-k Tab     :status-k                    (the first word: commands only)
#   set -g status-k Tab                           :set -g status-keys
#   set visual- Tab  :set visual- visual-activity visual-bell visual-silence
#   selectl ti Tab X :selectl tiledX              (also tiled-layout-max-columns)
#   set cursor-c Tab :set cursor-colour           (only tmux's own spelling)
#   zz Tab, with aliases zzfoo and zzbar          :zz zzbar zzfoo
#   prefix , (a command type prompt) spl Tab      (rename-window) split
#
# The first word completes from the command and alias names; a later word
# also from the option and layout names (prompt.c:1558 to :1613). Only a
# prompt of the `command` type completes, which every command-prompt without
# -T is (prompt.c:1695).
#
# GROUND TRUTH: the text of the attached client's console (tests\conread.cs)
# for what the prompt holds and shows, `capture-pane` for what reached the
# pane, and `display-message` for what a completed command did. Keys go in
# through tests\injector.cs; a Tab is the tab character, which it sends as
# the Tab key.
#
# Runs in its own -L namespace; works in the default and the shared mode.
# Set PSMUX_TEST_BIN to test a binary that is not on PATH.

$ErrorActionPreference = "Continue"
$PSMUX = if ($env:PSMUX_TEST_BIN) { $env:PSMUX_TEST_BIN } elseif ($env:PSMUX_TEST_EXE) { $env:PSMUX_TEST_EXE } else { (Get-Command psmux -EA Stop).Source }
$psmuxDir = if ($env:PSMUX_DATA_DIR) { $env:PSMUX_DATA_DIR } else { "$env:USERPROFILE\.psmux" }
$script:TestsPassed = 0; $script:TestsFailed = 0
$script:Opened = @()

function Write-Pass($msg) { Write-Host "  [PASS] $msg" -ForegroundColor Green; $script:TestsPassed++ }
function Write-Fail($msg) { Write-Host "  [FAIL] $msg" -ForegroundColor Red; $script:TestsFailed++ }
function Write-Info($msg) { Write-Host "  [INFO] $msg" -ForegroundColor DarkCyan }
function Write-Head($msg) { Write-Host "`n--- $msg ---" -ForegroundColor Yellow }
function Check($ok, $pass, $fail) { if ($ok) { Write-Pass $pass } else { Write-Fail $fail } }

Write-Host "binary: $PSMUX" -ForegroundColor Cyan

$env:PSMUX_SESSION_NAME = $null
$env:PSMUX_SESSION      = $null
$env:PSMUX_PANE         = $null
$env:TMUX               = $null
$env:TMUX_PANE          = $null

$NS   = "tc-" + [guid]::NewGuid().ToString('N').Substring(0, 6)
$SESS = "tc"
$TMP  = Join-Path ([System.IO.Path]::GetTempPath()) ("psmux_tc_" + [guid]::NewGuid().ToString('N').Substring(0, 8))
New-Item -ItemType Directory -Force $TMP | Out-Null

function P { & $PSMUX -L $NS @args 2>&1 }

$csc = Join-Path ([Runtime.InteropServices.RuntimeEnvironment]::GetRuntimeDirectory()) "csc.exe"
if (-not (Test-Path $csc)) {
    $csc = Get-ChildItem "C:\Windows\Microsoft.NET\Framework64\v4*\csc.exe" -EA SilentlyContinue |
           Select-Object -First 1 -ExpandProperty FullName
}
foreach ($tool in "conread", "injector") {
    $exe = Join-Path $TMP "$tool.exe"
    if ($csc -and (Test-Path $csc)) {
        & $csc /nologo /optimize /out:$exe (Join-Path $PSScriptRoot "$tool.cs") 2>&1 | Out-Null
    }
    if (-not (Test-Path $exe)) {
        Write-Fail "could not build tests\$tool.cs (csc.exe unavailable)"
        Remove-Item $TMP -Recurse -Force -EA SilentlyContinue
        exit 1
    }
}
$RD  = Join-Path $TMP "conread.exe"
$INJ = Join-Path $TMP "injector.exe"

function Stop-Opened {
    foreach ($id in $script:Opened) { try { Stop-Process -Id $id -Force -EA SilentlyContinue } catch {} }
    $script:Opened = @()
}

function Kill-Rig {
    & $PSMUX -L $NS kill-server 2>&1 | Out-Null
    Start-Sleep -Milliseconds 800
    Stop-Opened
    Get-ChildItem "$psmuxDir\${NS}__*" -EA SilentlyContinue | Remove-Item -Force -EA SilentlyContinue
}

$CONF = Join-Path $TMP "tc.conf"
$POWERSHELL = Join-Path $env:SystemRoot "System32\WindowsPowerShell\v1.0\powershell.exe"
@(
    "set -g default-shell $POWERSHELL",
    "set -g history-limit 2000",
    "set -g status-left ''",
    "set -g base-index 0"
) | Set-Content -Path $CONF -Encoding ASCII

function Start-Attached {
    $p = Start-Process -FilePath $PSMUX `
        -ArgumentList "-f",$CONF,"-L",$NS,"new-session","-s",$SESS,"-x","100","-y","30" -PassThru
    $script:Opened += $p.Id
    $portFile = Join-Path $psmuxDir "${NS}__${SESS}.port"
    for ($i = 0; $i -lt 80; $i++) {
        Start-Sleep -Milliseconds 250
        if (Test-Path $portFile) {
            $port = (Get-Content $portFile -Raw).Trim()
            try {
                $t = [System.Net.Sockets.TcpClient]::new("127.0.0.1", [int]$port); $t.Close()
                Start-Sleep -Milliseconds 2500
                return $p
            } catch {}
        }
    }
    return $null
}

function Inj($keys) { & $INJ $script:cpid $keys | Out-Null; Start-Sleep -Milliseconds 450 }

function Screen {
    $o = Join-Path $TMP "screen.txt"
    Start-Process -FilePath $RD -ArgumentList "$script:cpid" -Wait -WindowStyle Hidden -RedirectStandardOutput $o | Out-Null
    if (Test-Path $o) { return @(Get-Content $o) }
    return @()
}

# What the prompt HOLDS: the row below the box title. The border comes back
# from the screen reader as non ASCII, or as `+` and `-` through a code page
# best fit, so it is dropped before the title is read.
function Prompt-Value($want = 'command') {
    $screen = Screen
    for ($i = 0; $i -lt $screen.Count; $i++) {
        $title = (([string]$screen[$i]) -replace '[^ -~]', '' -replace '[+-]', '').Trim()
        if ($title -eq $want -and $i + 1 -lt $screen.Count) {
            $line = (([string]$screen[$i + 1]) -replace '[^ -~]', '').TrimEnd()
            $at = $line.IndexOf(':')
            if ($at -ge 0) { return $line.Substring($at + 1).Trim() }
            return ""
        }
    }
    return $null
}

function Pane-Text {
    $cap = (P capture-pane -t $SESS -p) -join "`n"
    return ($cap -split "`n" | Where-Object { $_.Trim() }) -join " | "
}

$TAB = "`t"

# Open the command prompt, type `text`, press `keys`, and read the prompt.
function Prompt-After($text, $keys) {
    Inj "^b{SLEEP:300}:{SLEEP:400}"
    Inj $text
    Inj $keys
    $v = Prompt-Value
    Inj "{ESC}"
    Start-Sleep -Milliseconds 300
    return $v
}

# -- Rig --

Kill-Rig
$proc = Start-Attached
if (-not $proc) {
    Write-Fail "the attached client never came up"
    Kill-Rig
    Remove-Item $TMP -Recurse -Force -EA SilentlyContinue
    exit 1
}
$script:cpid = $proc.Id
Start-Sleep -Milliseconds 800
P send-keys -t $SESS "echo MARKER_ONE" Enter | Out-Null
# A cold shell can take longer than two seconds to answer; a baseline taken
# before the echo is on screen makes section 7 fail on any build.
for ($i = 0; $i -lt 40; $i++) {
    Start-Sleep -Milliseconds 500
    if ((Pane-Text) -match '\| MARKER_ONE \|.*>$') { break }
}
$script:paneBefore = Pane-Text
Write-Info "the pane holds: $script:paneBefore"
$mode = if ($env:PSMUX_SERVER_MODE) { $env:PSMUX_SERVER_MODE } else { "default" }
Write-Info "server mode: $mode"

# -- 1. the line, against tmux 3.8a --

Write-Head "1. what Tab does to the line, against tmux 3.8a"
$cases = @(
    @{ Label = "one match goes in with a space"; Text = "new-w";             Keys = "${TAB}X";              Want = "new-window X" },
    @{ Label = "several put in what they share"; Text = "sp";                Keys = "$TAB";                 Want = "split" },
    @{ Label = "a second Tab lists them";        Text = "sp";                Keys = "$TAB{SLEEP:200}$TAB";  Want = "split split-pane split-window splitp" },
    @{ Label = "a key drops the list";           Text = "sp";                Keys = "$TAB{SLEEP:200}${TAB}{SLEEP:200}{LEFT}"; Want = "split" },
    @{ Label = "a typed key too";                Text = "sp";                Keys = "$TAB{SLEEP:200}${TAB}{SLEEP:200}X";      Want = "splitX" },
    @{ Label = "a leading space: a later word";  Text = " new-w";            Keys = "${TAB}X";              Want = "new-window X" },
    @{ Label = "a later word";                   Text = "select-pane -t sp"; Keys = "$TAB";                 Want = "select-pane -t split" },
    @{ Label = "no option name first";           Text = "status-k";          Keys = "$TAB";                 Want = "status-k" },
    @{ Label = "an option name later";           Text = "set -g status-k";   Keys = "${TAB}X";              Want = "set -g status-keys X" },
    @{ Label = "options listed later";           Text = "set visual-";       Keys = "$TAB";                 Want = "set visual- visual-activity visual-bell visual-silence" },
    @{ Label = "a layout name later";            Text = "selectl ti";        Keys = "${TAB}X";              Want = "selectl tiledX" },
    @{ Label = "only tmux's own spelling";       Text = "set cursor-c";      Keys = "${TAB}X";              Want = "set cursor-colour X" },
    @{ Label = "the word past the cursor";       Text = "split-wx";          Keys = "{LEFT}{LEFT}$TAB";     Want = "split-wx" },
    @{ Label = "no match";                       Text = "zzz";               Keys = "$TAB";                 Want = "zzz" }
)
foreach ($c in $cases) {
    $v = Prompt-After $c.Text $c.Keys
    Check ($v -ceq $c.Want) "$($c.Label): [$v]" "$($c.Label): wanted [$($c.Want)], the prompt reads [$v]"
}

# -- 2. command-alias names --

Write-Head "2. names from command-alias complete too"
P set -s "command-alias[10]" "zzfoo=display-message foo" | Out-Null
P set -s "command-alias[11]" "zzbar=display-message bar" | Out-Null
Start-Sleep -Milliseconds 300
$v = Prompt-After "zz" "$TAB"
Check ($v -ceq "zz zzbar zzfoo") "zz, Tab: [$v]" "zz, Tab: wanted [zz zzbar zzfoo], the prompt reads [$v]"
$v = Prompt-After "zzf" "${TAB}X"
Check ($v -ceq "zzfoo X") "zzf, Tab: [$v]" "zzf, Tab: wanted [zzfoo X], the prompt reads [$v]"
P set -su "command-alias[10]" | Out-Null
P set -su "command-alias[11]" | Out-Null

# -- 3. a completed command runs --

Write-Head "3. a completed command runs as completed"
Inj "^b{SLEEP:300}:{SLEEP:400}"
Inj "new-w"
Inj "$TAB"
Inj "-d -n TABDONE"
$v = Prompt-Value
Check ($v -ceq "new-window -d -n TABDONE") "the prompt reads [$v]" "the prompt reads [$v]"
Inj "{ENTER}"
Start-Sleep -Milliseconds 800
$names = (P list-windows -t $SESS -F '#{window_name}') -join ','
Check ($names -match '(^|,)TABDONE(,|$)') "the window TABDONE was made: [$names]" "no window TABDONE: [$names]"

# -- 4. which prompts complete --

# A prompt with a template and no -T is of the command type too, so tmux
# completes there; -T search is not, and Tab does nothing (both measured in
# tmux 3.8a with command-prompt -b from the command line). tmux 3.8a knows
# no other type: -T window-target is "unknown type" there.
Write-Head "4. a command-prompt from the command line"
P command-prompt -b -t $SESS -p "say" "set -g @said '%%'" | Out-Null
Start-Sleep -Milliseconds 600
Inj "new-w"
Inj "$TAB"
$v = Prompt-Value 'say'
Check ($v -ceq "new-window") "no -T, Tab: [$v]" "no -T, Tab: the say prompt reads [$v]"
Inj "{ESC}"
Start-Sleep -Milliseconds 300
P command-prompt -b -t $SESS -T search -p "find" "set -g @said '%%'" | Out-Null
Start-Sleep -Milliseconds 600
Inj "new-w"
Inj "$TAB"
$v = Prompt-Value 'find'
Check ($v -ceq "new-w") "-T search, Tab does nothing: [$v]" "-T search, Tab: the find prompt reads [$v]"
Inj "{ESC}"
Start-Sleep -Milliseconds 300

# -- 5. the rename prompts --

# tmux renames through `command-prompt -I'#W'` and `-I'#S'`, prompts of the
# command type, so Tab completes there (measured with prefix , and $ in tmux
# 3.8a).
# psmux draws its own rename box, which takes the same editor.
Write-Head "5. the rename prompts"
function Rename-After($key, $title, $text, $keys) {
    Inj "^b{SLEEP:300}$key{SLEEP:500}"
    Inj "^u"
    Inj $text
    Inj $keys
    $v = Prompt-Value $title
    Inj "{ESC}"
    Start-Sleep -Milliseconds 300
    return $v
}
$name = (P display-message -t $SESS -p '#{window_name}') -join ''
$v = Rename-After "," "rename window" "new-w" "${TAB}X"
Check ($v -ceq "new-window X") "rename window, one match: [$v]" "rename window, one match: wanted [new-window X], the box reads [$v]"
$v = Rename-After "," "rename window" "sp" "$TAB{SLEEP:200}$TAB"
Check ($v -ceq "split split-pane split-window splitp") "rename window, the list: [$v]" "rename window, the list: wanted [split split-pane split-window splitp], the box reads [$v]"
$v = Rename-After "," "rename window" "sp" "$TAB{SLEEP:200}${TAB}{SLEEP:200}{LEFT}"
Check ($v -ceq "split") "rename window, a key drops the list: [$v]" "rename window, a key drops the list: wanted [split], the box reads [$v]"
$v = Rename-After '$' "rename session" "new-w" "${TAB}X"
Check ($v -ceq "new-window X") "rename session, one match: [$v]" "rename session, one match: wanted [new-window X], the box reads [$v]"
# Keys the box has no use for go to the shared editor and stop there: the
# text stays, and section 7 checks the pane. tmux 3.8a does the same, except
# for Down, which there walks its history to an empty line.
$v = Rename-After "," "rename window" "abc" "{UP}{DOWN}{PGUP}{PGDN}{F1}{F5}{F12}{MOD:09:0009:0010}X"
Check ($v -ceq "abcX") "rename window, keys with no use there: [$v]" "rename window, keys with no use there: wanted [abcX], the box reads [$v]"
$after = (P display-message -t $SESS -p '#{window_name}') -join ''
Check ($after -ceq $name) "Escape left the window name [$after]" "the window name went from [$name] to [$after]"

# -- 6. status-keys vi --

# tmux passes Tab through in vi insert mode and has no use for it in command
# mode (prompt_translate_key, prompt.c:784 to :830 at tag 3.8a; measured).
Write-Head "6. status-keys vi"
# Escape enters command mode here instead of closing the prompt, so C-c
# closes it.
P set -g status-keys vi | Out-Null
Start-Sleep -Milliseconds 600
Inj "^b{SLEEP:300}:{SLEEP:400}"
Inj "new-w"
Inj "$TAB"
$v = Prompt-Value
Check ($v -ceq "new-window") "insert mode, Tab: [$v]" "insert mode, Tab: the prompt reads [$v]"
Inj "^c"
Start-Sleep -Milliseconds 300
Inj "^b{SLEEP:300}:{SLEEP:400}"
Inj "new-w"
Inj "{ESC}"
Inj "$TAB"
$v = Prompt-Value
Check ($v -ceq "new-w") "command mode, Tab does nothing: [$v]" "command mode, Tab: the prompt reads [$v]"
Inj "^c"
Start-Sleep -Milliseconds 300
P set -g status-keys emacs | Out-Null

# -- 7. the keys stay at the prompt --

Write-Head "7. no Tab reached the pane"
$after = Pane-Text
Check ($after -eq $script:paneBefore) "the pane is unchanged" "the pane changed: [$after]"

# -- Done --

Kill-Rig
Remove-Item $TMP -Recurse -Force -EA SilentlyContinue

Write-Host ""
Write-Host "=== Results: $($script:TestsPassed) passed, $($script:TestsFailed) failed ===" -ForegroundColor Cyan
exit $script:TestsFailed

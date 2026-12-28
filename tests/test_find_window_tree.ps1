# find-window opened a text popup of matching windows. tmux
# (cmd-find-window.c) opens the window tree on a filter: every session, every
# window expanded, only the panes that match with the windows and sessions that
# hold them. With no match the whole tree stays and says "no matches".
# `psmux find-window` from a shell still prints its list and opens nothing.
#
# The tree is drawn by the client, so it is read from the console of an
# attached client (conread.cs) after real key records (injector.cs).
#
# Isolation: a unique -L namespace, a private PSMUX_DATA_DIR and config;
# cleanup only with `-L <ns> kill-server` and by the client's own process id.
# Pass -Exe or set PSMUX_TEST_EXE; -Mode shared runs the same steps on a
# shared server.
param([string]$Exe = $(if ($env:PSMUX_TEST_EXE) { $env:PSMUX_TEST_EXE } else { (Get-Command psmux -EA Stop).Source }),
      [ValidateSet("shared", "default")][string]$Mode = "default")

$ErrorActionPreference = "Continue"
$script:Passed = 0
$script:Failed = 0
function Write-Pass($m) { Write-Host "  [PASS] $m" -ForegroundColor Green; $script:Passed++ }
function Write-Fail($m) { Write-Host "  [FAIL] $m" -ForegroundColor Red; $script:Failed++ }

$saved = @{}
foreach ($k in "PSMUX_DATA_DIR", "PSMUX_SERVER_MODE", "PSMUX_CONFIG_FILE", "TMUX", "TMUX_PANE", "PSMUX_SESSION", "PSMUX_TARGET_SESSION", "PSMUX_TARGET_FULL") {
    $saved[$k] = [Environment]::GetEnvironmentVariable($k)
    Remove-Item "Env:\$k" -EA SilentlyContinue
}

$ns = "findtree$(Get-Random)"
$data = Join-Path $env:TEMP "psmux_$ns"
New-Item -ItemType Directory $data -Force | Out-Null
$env:PSMUX_DATA_DIR = $data
$env:PSMUX_CONFIG_FILE = Join-Path $data "test.conf"
@('bind-key F find-window needle', 'set-hook -g after-rename-window "find-window -N my"') |
    Set-Content -Encoding ascii $env:PSMUX_CONFIG_FILE
if ($Mode -eq "shared") { $env:PSMUX_SERVER_MODE = "shared" }

function P { & $Exe -L $ns @args 2>&1 }

$csc = "$env:WINDIR\Microsoft.NET\Framework64\v4.0.30319\csc.exe"
$injector = Join-Path $data "injector.exe"
$conread = Join-Path $data "conread.exe"
& $csc /nologo /optimize "/out:$injector" "$PSScriptRoot\injector.cs" | Out-Null
& $csc /nologo /optimize "/out:$conread" "$PSScriptRoot\conread.cs" | Out-Null

$client = $null
function Keys($keys) { & $injector $client.Id $keys 2>&1 | Out-Null }
function Screen { (& $conread $client.Id 2>&1) -join "`n" }

function Wait-Until([scriptblock]$cond, $tries = 100) {
    for ($i = 0; $i -lt $tries; $i++) { if (& $cond) { return $true }; Start-Sleep -Milliseconds 100 }
    return $false
}
function Wait-Text($target, $text) {
    if (Wait-Until { ((P capture-pane -p -t $target) -join "`n").Contains($text) }) { return $true }
    Write-Fail "$target never showed '$text'"
    return $false
}

# The open tree as "filter|row row ...", a row being s:<session>, w<index> or
# p<index>; "closed" without a tree.
function Tree {
    $lines = (Screen) -split "`n"
    $title = @($lines | Where-Object { $_ -match 'choose-tree' })
    if ($title.Count -eq 0) { return "closed" }
    $filter = if ($title[0] -match '\(filter: ([a-z ]+)\)') { $Matches[1] } else { "none" }
    $rows = foreach ($l in $lines) {
        if ($l -match '(?:\d|M-[a-z]) [-+]?(\w+): \d+ windows') { "s:$($Matches[1])" }
        elseif ($l -match '(?:\d|M-[a-z]) [-+]\s+(\d+): ') { "w$($Matches[1])" }
        elseif ($l -match '(?:\d|M-[a-z])\s{4,}(\d+): ') { "p$($Matches[1])" }
    }
    "$filter|$($rows -join ' ')"
}
function Check-Tree($what, $want) {
    $script:got = ""
    if (Wait-Until { $script:got = Tree; $script:got -ceq $want } 40) { Write-Pass "$what -> $want" }
    else { Write-Fail "$what -> '$($script:got)', expected '$want'"; Write-Host (Screen) }
}
function Close-Tree {
    Keys "{ESC}"
    if (-not (Wait-Until { (Tree) -eq "closed" } 40)) { Write-Fail "Esc did not close the tree" }
}
# Runs a command at the command prompt.
function Prompt-Run($command) { Keys "^b{SLEEP:300}:{SLEEP:500}$command{SLEEP:300}{ENTER}" }

$whole = "s:f w0 p0 w1 p0 w2 p0 p1 s:side w0 p0"

Write-Host "`n=== find-window: the filtered window tree ($Mode) ===" -ForegroundColor Cyan
try {
    # cmd.exe panes, so no profile or prompt theme adds text of its own.
    $lines = @{ p0 = "a needle here"; p1 = "second"; p2 = "third"; p3 = "otherpane"; p4 = "needle too" }
    foreach ($k in $lines.Keys) { "@prompt `$G`r`n@cls`r`n@echo $($lines[$k])" | Set-Content -Encoding ascii (Join-Path $data "$k.cmd") }
    P new-session -d -s f -n alpha -x 120 -y 30 cmd /d /k "$data\p0.cmd" | Out-Null
    P new-window -d -t f: -n "my logs" cmd /d /k "$data\p1.cmd" | Out-Null
    P new-window -d -t f: -n Beta cmd /d /k "$data\p2.cmd" | Out-Null
    P split-window -d -t f:2 cmd /d /k "$data\p3.cmd" | Out-Null
    P new-session -d -s side -n delta -x 120 -y 30 cmd /d /k "$data\p4.cmd" | Out-Null
    # Characters the wire and the prompt treat specially.
    P select-pane -t f:1.0 -T 'C:\x;[y] #z' | Out-Null
    $ready = (Wait-Text "f:0.0" "a needle here") -and (Wait-Text "f:1.0" "second") -and (Wait-Text "f:2.0" "third") -and (Wait-Text "f:2.1" "otherpane") -and (Wait-Text "side:0.0" "needle too")

    if ($ready) {
        $client = Start-Process -FilePath $Exe -ArgumentList @("-L", $ns, "attach", "-t", "f") -PassThru
        if (-not (Wait-Until { (Screen).Contains("a needle here") })) { throw "the client never drew the session" }

        Prompt-Run "find-window needle"
        Check-Tree "the prompt, text in two sessions" "active|s:f w0 p0 s:side w0 p0"
        Close-Tree
        Prompt-Run "find-window -C otherpane"
        Check-Tree "only the pane that matches" "active|s:f w2 p1"
        Close-Tree
        Prompt-Run "find-window -N Beta"
        Check-Tree "a window name matches for every pane" "active|s:f w2 p0 p1"
        Close-Tree
        Prompt-Run "find-window -T 'C:\x;[y] #z'"
        Check-Tree "a title with special characters" "active|s:f w1 p0"
        Close-Tree
        Prompt-Run "find-window nowhere"
        Check-Tree "no match keeps the whole tree" "no matches|$whole"
        Close-Tree
        Prompt-Run "find-window -r ("
        Check-Tree "neither does a broken regular expression" "no matches|$whole"
        Close-Tree

        Keys "^b{SLEEP:300}F"
        Check-Tree "a key binding" "active|s:f w0 p0 s:side w0 p0"
        Close-Tree
        Keys "^b{SLEEP:300}w"
        Check-Tree "prefix w afterwards has no filter" "none|s:f w0 w1 w2 s:side w0"
        Close-Tree
        P rename-window -t f:0 alpha | Out-Null
        Check-Tree "a hook" "active|s:f w1 p0"
        Close-Tree

        $out = (P find-window -t f needle) -join ' '
        Start-Sleep -Milliseconds 800
        if ($out -eq "0: alpha []" -and (Tree) -eq "closed") { Write-Pass "the CLI prints '$out' and opens nothing" }
        else { Write-Fail "the CLI: '$out', tree $(Tree)" }

        # Row 2 is pane 1 of window 2, which is not that window's active pane.
        Prompt-Run "find-window -C otherpane"
        Check-Tree "again" "active|s:f w2 p1"
        Keys "2"
        $script:at = ""
        if (Wait-Until { $script:at = (P display-message -p -t f: '#{window_index}.#{pane_index}') -join ''; $script:at -eq "2.1" } 40) { Write-Pass "a jump key goes to the pane found" }
        else { Write-Fail "the jump went to '$($script:at)', expected 2.1" }
    }
} catch {
    Write-Fail "unexpected error: $_"
} finally {
    if ($client) { Stop-Process -Id $client.Id -Force -EA SilentlyContinue }
    P kill-server | Out-Null
    foreach ($k in $saved.Keys) {
        if ($null -eq $saved[$k]) { Remove-Item "Env:\$k" -EA SilentlyContinue } else { Set-Item "Env:\$k" $saved[$k] }
    }
    Start-Sleep -Milliseconds 500
    Remove-Item -Recurse -Force $data -EA SilentlyContinue
}

Write-Host "`n=== Results ===" -ForegroundColor Cyan
Write-Host "  Passed: $($script:Passed)"
Write-Host "  Failed: $($script:Failed)"
exit $script:Failed

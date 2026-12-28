# find-window looked at window names only and ignored -C -N -T -i -r. tmux
# (cmd-find-window.c) matches the visible text, the window name and the pane
# title of every pane, -C -N -T pick among them, -i ignores case and -r takes
# a regular expression. A pattern with a space was also cut at the space.
#
# Isolation: a unique -L namespace, a private PSMUX_DATA_DIR, an empty config;
# cleanup only with `-L <ns> kill-server`. No client is attached.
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
foreach ($k in "PSMUX_DATA_DIR", "PSMUX_SERVER_MODE", "PSMUX_CONFIG_FILE", "TMUX", "TMUX_PANE", "PSMUX_TARGET_SESSION", "PSMUX_TARGET_FULL") {
    $saved[$k] = [Environment]::GetEnvironmentVariable($k)
    Remove-Item "Env:\$k" -EA SilentlyContinue
}

$ns = "findwin$(Get-Random)"
$data = Join-Path $env:TEMP "psmux_$ns"
New-Item -ItemType Directory $data -Force | Out-Null
$env:PSMUX_DATA_DIR = $data
$env:PSMUX_CONFIG_FILE = Join-Path $data "empty.conf"
"" | Set-Content $env:PSMUX_CONFIG_FILE
if ($Mode -eq "shared") { $env:PSMUX_SERVER_MODE = "shared" }

function P { & $Exe -L $ns @args 2>&1 }

# The window indexes find-window lists, as "0 2".
function Found { ((P find-window -t f @args) | Where-Object { "$_" -ne '' } | ForEach-Object { if ("$_" -match '^(\d+): ') { $Matches[1] } else { "?$_" } }) -join ' ' }

function Check($what, $want, [string[]]$words) {
    $got = Found @words
    if ($got -ceq $want) { Write-Pass "$what -> '$got'" } else { Write-Fail "$what -> '$got', expected '$want'" }
}

function Wait-Text($target, $text) {
    for ($i = 0; $i -lt 100; $i++) {
        if (((P capture-pane -p -t $target) -join "`n").Contains($text)) { return $true }
        Start-Sleep -Milliseconds 100
    }
    Write-Fail "$target never showed '$text'"
    return $false
}

Write-Host "`n=== find-window: what it matches ($Mode) ===" -ForegroundColor Cyan
try {
    # cmd.exe panes, so no profile or prompt theme adds text of its own. Each
    # runs a batch file: Windows PowerShell drops quotes inside an argument.
    $lines = @{ p0 = "Needle in text"; p1 = "second"; p2 = "third"; p3 = "otherpane"; p4 = "-zz dashes" }
    foreach ($k in $lines.Keys) { "@prompt `$G`r`n@cls`r`n@echo $($lines[$k])" | Set-Content -Encoding ascii (Join-Path $data "$k.cmd") }
    P new-session -d -s f -n alpha -x 100 -y 20 cmd /d /k "$data\p0.cmd" | Out-Null
    P new-window -d -t f: -n "my logs" cmd /d /k "$data\p1.cmd" | Out-Null
    P new-window -d -t f: -n Beta cmd /d /k "$data\p2.cmd" | Out-Null
    P split-window -d -t f:2 cmd /d /k "$data\p3.cmd" | Out-Null
    # Prints its second line only once the file "go" is there.
    Add-Content -Encoding ascii (Join-Path $data "p4.cmd") "@:wait`r`n@if not exist `"$data\go`" (ping -n 2 127.0.0.1 >nul & goto wait)`r`n@echo LATETEXT"
    P new-window -d -t f: -n gamma cmd /d /k "$data\p4.cmd" | Out-Null
    P select-pane -t f:1.0 -T titleword | Out-Null
    $ready = (Wait-Text "f:0.0" "Needle in text") -and (Wait-Text "f:1.0" "second") -and (Wait-Text "f:2.0" "third") -and (Wait-Text "f:2.1" "otherpane") -and (Wait-Text "f:3.0" "-zz dashes")

    if ($ready) {
        Check "visible text"                         "0" @("Needle")
        Check "text of a pane that is not active"    "2" @("otherpane")
        Check "window name"                          "2" @("Beta")
        Check "pane title"                           "1" @("titleword")
        Check "a pattern with a space"               "1" @("my logs")
        Check "a pattern with a space that matches nothing" "" @("my nothing")
        Check "-N leaves out the text"               ""  @("-N", "Needle")
        Check "-C leaves out the name"               ""  @("-C", "Beta")
        Check "-T finds the title"                   "1" @("-T", "titleword")
        Check "-T leaves out the name"               ""  @("-T", "Beta")
        Check "-CN leaves out the title"             ""  @("-CN", "titleword")
        Check "case counts without -i"               ""  @("beta")
        Check "-i ignores it"                        "2" @("-i", "beta")
        Check "-r is a regular expression"           "1" @("-Nr", "^my l.gs$")
        Check "without -r it is not"                 ""  @("-N", "^my l.gs$")
        Check "-ri does both"                        "2" @("-Nri", "^BETA$")
        Check "a glob star"                          "0" @("Need*text")
        Check "a pattern after --"                   "3" @("--", "-zz")

        P copy-mode -t f:3 | Out-Null
        $inCopy = (P display-message -p -t f:3.0 '#{pane_in_mode}') -join ''
        "" | Set-Content (Join-Path $data "go")
        if ($inCopy -ne '1') { Write-Fail "the pane is not in copy mode ('$inCopy')" }
        elseif (Wait-Text "f:3.0" "LATETEXT") { Check "text printed behind copy mode" "3" @("LATETEXT") }

        foreach ($case in @(@(), "too few arguments (need at least 1)"), @(@("a", "b"), "too many arguments (need at most 1)"), @(@("-x", "Beta"), "unknown flag -x")) {
            $words = $case[0]
            $out = (P find-window -t f @words) -join ' '; $rc = $LASTEXITCODE
            if ($rc -eq 1 -and $out.Contains($case[1])) { Write-Pass "'$words' is refused ($out)" }
            else { Write-Fail "'$words': rc=$rc '$out'" }
        }
    }
} catch {
    Write-Fail "unexpected error: $_"
} finally {
    P kill-server | Out-Null
    foreach ($k in $saved.Keys) {
        if ($null -eq $saved[$k]) { Remove-Item "Env:\$k" -EA SilentlyContinue } else { Set-Item "Env:\$k" $saved[$k] }
    }
    Remove-Item -Recurse -Force $data -EA SilentlyContinue
}

Write-Host "`n=== Results ===" -ForegroundColor Cyan
Write-Host "  Passed: $($script:Passed)"
Write-Host "  Failed: $($script:Failed)"
exit $script:Failed

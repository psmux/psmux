# Issue #1202: an APC string, ESC _ ... ST, sets the pane title, as tmux takes it the way
# it takes OSC 0 and OSC 2 (input_exit_apc, input.c:2793-2810 at tag 3.8).
# vte drops an APC without telling psmux's parser, so the title never
# changed. The string ends at ESC, CAN or SUB, not at BEL, and control
# characters inside it are dropped (input.c:731-740 and 368-371). One that
# starts with G is a kitty graphics command, which tmux after 3.8 hands to its
# image code instead (42374342); psmux draws no kitty images and drops it. An
# APC wrapped in a tmux passthrough is the outer terminal's and is not taken.
#
# Every expectation is what tmux 3.8 (`-f /dev/null`, WSL) showed for the same
# bytes with allow-set-title on, which psmux ships off (docs/pane-titles.md).
#
# OpenConsole (PSMUX_CONPTY_DIR_FOR_TEST, skipped without it) passes APC on.
# The inbox console host of Windows 11 drops it before psmux sees it, and the
# Windows 10 one (build 19045) has no APC parser and prints what is inside as
# text, as it does with DECRQSS. On either the title stays, and the text
# around the APC is checked against what that host shows.
#
# Each case is written as raw bytes by a program in a pane, which then prints
# a `.`, as the Windows 10 inbox conhost passes a sequence on only when it
# next draws. Private USERPROFILE, PSMUX_DATA_DIR and config, a -L namespace
# per case; cleanup is `-L <ns> kill-server`. PSMUX_TEST_BIN or PSMUX_EXE
# picks the binary (defaults to target\release\psmux.exe).

$ErrorActionPreference = "Continue"
[Console]::OutputEncoding = New-Object System.Text.UTF8Encoding($false)
$PSMUX = if ($env:PSMUX_TEST_BIN) { $env:PSMUX_TEST_BIN } else { $env:PSMUX_EXE }
$ConptyDir = $env:PSMUX_CONPTY_DIR_FOR_TEST
foreach ($name in @(Get-ChildItem Env: | Where-Object { $_.Name -like 'PSMUX_*' -and $_.Name -ne 'PSMUX_SERVER_MODE' -or $_.Name -like 'TMUX*' } | ForEach-Object Name)) {
    Remove-Item "Env:$name"
}
# The panes run pwsh; SHELL would make psmux start them in bash.
Remove-Item Env:SHELL -EA SilentlyContinue
if (-not $PSMUX) { $PSMUX = (Resolve-Path "$PSScriptRoot\..\target\release\psmux.exe" -EA SilentlyContinue).Path }
if (-not $PSMUX) { Write-Error "psmux binary not found"; exit 1 }

$script:TestsPassed = 0
$script:TestsFailed = 0
function Write-Pass($msg) { Write-Host "  [PASS] $msg" -ForegroundColor Green; $script:TestsPassed++ }
function Write-Fail($msg) { Write-Host "  [FAIL] $msg" -ForegroundColor Red; $script:TestsFailed++ }
function Write-Info($msg) { Write-Host "  [INFO] $msg" -ForegroundColor DarkGray }
function Check($name, $got, $want) {
    if ("$got" -ceq "$want") { Write-Pass "$name = '$got'" } else { Write-Fail "$name expected '$want', got '$got'" }
}

$TempHome = Join-Path ([System.IO.Path]::GetTempPath()) ("psmux_apc_" + [guid]::NewGuid().ToString('N').Substring(0, 8))
New-Item -ItemType Directory -Force $TempHome | Out-Null
$env:USERPROFILE = $TempHome
$env:PSMUX_DATA_DIR = $TempHome
$env:PSMUX_NO_WARM = "1"

$Pwsh = (Get-Command pwsh -EA SilentlyContinue).Source
if (-not $Pwsh) { Write-Fail "pwsh not found"; Remove-Item -Recurse -Force $TempHome -EA SilentlyContinue; exit $script:TestsFailed }
$HasOpenConsole = $ConptyDir -and (Test-Path (Join-Path $ConptyDir 'OpenConsole.exe'))
$Windows10 = [Environment]::OSVersion.Version.Build -lt 22000

# The pane writes the bytes of a hex file as they are, then a `.`.
$Pane = Join-Path $TempHome 'pane.ps1'
@'
param([string]$Bytes, [string]$Done)
[Console]::OutputEncoding = New-Object System.Text.UTF8Encoding($false)
$b = [IO.File]::ReadAllBytes($Bytes)
$o = [Console]::OpenStandardOutput(); $o.Write($b, 0, $b.Length); $o.Flush()
Start-Sleep -Milliseconds 300
[Console]::Out.Write("."); [Console]::Out.Flush()
Start-Sleep -Milliseconds 300
Set-Content -LiteralPath $Done -Value done
Start-Sleep -Seconds 60
'@ | Set-Content -Path $Pane

$script:Ns = $null
$script:N = 0
function P { & $PSMUX -L $script:Ns @args 2>&1 }

# Run one case: write `$text` from a pane, wait for it, leave the server up.
function Start-Case($route, [string]$text, [string[]]$conf) {
    $script:N++
    $script:Ns = "apc_$($script:N)_" + [guid]::NewGuid().ToString('N').Substring(0, 6)
    $conf = @('set -g status off') + $conf
    $cf = Join-Path $TempHome "c$($script:N).conf"
    $conf | Set-Content -Path $cf
    $env:PSMUX_CONFIG_FILE = $cf
    if ($route -eq 'OpenConsole') { $env:PSMUX_CONPTY_DIR = $ConptyDir } else { Remove-Item Env:PSMUX_CONPTY_DIR -EA SilentlyContinue }
    $bin = Join-Path $TempHome "b$($script:N).bin"
    $done = Join-Path $TempHome "d$($script:N).txt"
    [IO.File]::WriteAllBytes($bin, [Text.Encoding]::UTF8.GetBytes($text))
    P new-session -d -s s -x 80 -y 10 "`"$Pwsh`" -NoProfile -File `"$Pane`" -Bytes `"$bin`" -Done `"$done`"" | Out-Null
    $deadline = (Get-Date).AddSeconds(25)
    while (-not (Test-Path $done) -and (Get-Date) -lt $deadline) { Start-Sleep -Milliseconds 200 }
    if (-not (Test-Path $done)) { Write-Fail "[$route] the pane did not finish writing" }
    Start-Sleep -Milliseconds 500
}
function Stop-Case { P kill-server | Out-Null; Start-Sleep -Milliseconds 300 }
function Title { (P display -p '#{pane_title}') -join '' }
function Row0 { "$(@(P capture-pane -p) | Select-Object -First 1)".TrimEnd() }

$E = [string][char]27
$ST = "$E\"
$On = @('set -g allow-set-title on')

if (-not $HasOpenConsole) {
    Write-Info "PSMUX_CONPTY_DIR_FOR_TEST has no OpenConsole.exe: the OpenConsole cases are skipped"
} else {
    Write-Host "`n[1] OpenConsole: an APC sets the title" -ForegroundColor Yellow
    # name, bytes, expected title (tmux 3.8)
    $cases = @(
        @('plain', "${E}_apctitle$ST", 'apctitle'),
        @('BEL and TAB inside are dropped', "${E}_a$([char]7)b$([char]9)c$ST", 'abc'),
        @('semicolons are kept', "${E}_a;b;c$ST", 'a;b;c'),
        @('UTF-8', "${E}_$([char]0x65E5)$([char]0x672C)$ST", "$([char]0x65E5)$([char]0x672C)"),
        @('ended by CAN', "${E}_apccan$([char]0x18)", 'apccan'),
        @('ended by SUB', "${E}_apcsub$([char]0x1a)", 'apcsub'),
        @('APC then OSC 2', "${E}_first$ST${E}]2;second$ST", 'second'),
        @('OSC 2 then APC', "${E}]2;first$ST${E}_second$ST", 'second'),
        @('two APCs', "${E}_a${E}_b$ST", 'b'),
        @('a kitty graphics command is not a title', "${E}]2;before$ST${E}_Gf=100;AAAA$ST", 'before'),
        @('G alone is a title', "${E}_G$ST", 'G'),
        @('an APC in a passthrough is not taken', "${E}]2;before$ST${E}Ptmux;${E}${E}_inner${E}${E}\$ST", 'before')
    )
    foreach ($c in $cases) {
        Start-Case 'OpenConsole' $c[1] $On
        Check "[OpenConsole] $($c[0])" (Title) $c[2]
        Stop-Case
    }

    Write-Host "`n[2] OpenConsole: the text around it" -ForegroundColor Yellow
    Start-Case 'OpenConsole' "a${E}_hidden${ST}b" $On
    Check "[OpenConsole] its text is not printed" (Row0) 'ab.'
    Stop-Case
    Start-Case 'OpenConsole' "${E}_apcx${E}[mrest" $On
    Check "[OpenConsole] ended by another ESC: title" (Title) 'apcx'
    Check "[OpenConsole] ended by another ESC: what follows is printed" (Row0) 'rest.'
    Stop-Case

    Write-Host "`n[3] OpenConsole: allow-set-title off" -ForegroundColor Yellow
    Start-Case 'OpenConsole' "${E}_apctitle$ST" @()
    $t = Title
    if ($t -cne 'apctitle') { Write-Pass "[OpenConsole] the title stays ('$t')" } else { Write-Fail "[OpenConsole] allow-set-title off took the APC title" }
    Stop-Case
}

Write-Host "`n[4] inbox conhost: APC never reaches psmux" -ForegroundColor Yellow
Start-Case 'inbox' "a${E}_apctitle${ST}b" $On
$t = Title
if ($t -cne 'apctitle') { Write-Pass "[inbox] the title stays ('$t')" } else { Write-Fail "[inbox] took a title the inbox conhost was expected to drop" }
if ($Windows10) {
    Check "[inbox] the Windows 10 conhost prints its text" (Row0) 'aapctitleb.'
} else {
    Check "[inbox] its text is not printed" (Row0) 'ab.'
}
Stop-Case

Remove-Item -Recurse -Force $TempHome -EA SilentlyContinue
Write-Host "`n=== Results: $($script:TestsPassed) passed, $($script:TestsFailed) failed ==="
exit $script:TestsFailed

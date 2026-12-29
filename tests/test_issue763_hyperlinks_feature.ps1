# Issue #763: a client writes OSC 8 hyperlinks only when its terminal has the
# `hyperlinks` feature, from the client's own report, `-T`, `terminal-features`
# and the `Hls` capability in `terminal-overrides`.
#
# Real tmux 3.4 was measured under script(1) for the feature, a pattern for
# another TERM, `Hls@`, and `Hls=` with no feature. psmux differs in one way on
# purpose: a terminal it does not recognise has hyperlinks from the start, so
# nobody loses the links they had.
#
# A small program in each pane prints one link. tests/pipe_client_output_log.cs
# plays the outer terminal and keeps every byte the client writes, so nothing
# here depends on what the machine's own terminal can do. All cases run side by
# side, each in a namespace of its own.
#
# Private USERPROFILE, PSMUX_DATA_DIR and config; cleanup is
# `-L <ns> kill-server` and the loggers this suite started.
# -Exe, PSMUX_TEST_BIN or PSMUX_EXE picks the binary (defaults to
# target\release\psmux.exe). -Mode shared runs the shared server.
param(
    [string]$Exe,
    [ValidateSet('default', 'shared')][string]$Mode = 'default'
)

. "$PSScriptRoot\helpers\stop_own_tree.ps1"
$ErrorActionPreference = "Continue"
$PSMUX = if ($Exe) { $Exe } elseif ($env:PSMUX_TEST_BIN) { $env:PSMUX_TEST_BIN } else { $env:PSMUX_EXE }
foreach ($name in @(Get-ChildItem Env: | Where-Object { $_.Name -like 'PSMUX_*' -or $_.Name -like 'TMUX*' } | ForEach-Object Name)) {
    Remove-Item "Env:$name"
}
# What the client goes by to tell its terminal; each case sets its own.
$Hints = @('ConEmuPID', 'ConEmuANSI', 'WT_SESSION', 'WT_PROFILE_ID', 'TERM_PROGRAM', 'TERM_PROGRAM_VERSION',
    'TERMINAL_EMULATOR', 'WEZTERM_PANE', 'ALACRITTY_LOG', 'SSH_CONNECTION', 'SSH_CLIENT', 'SSH_TTY', 'TERM')
foreach ($name in $Hints + @('SHELL', 'NO_COLOR')) { Remove-Item "Env:$name" -EA SilentlyContinue }
if (-not $PSMUX) { $PSMUX = "$PSScriptRoot\..\target\release\psmux.exe" }
$PSMUX = (Resolve-Path $PSMUX -EA SilentlyContinue).Path
if (-not $PSMUX) { Write-Error "psmux binary not found"; exit 1 }

$script:TestsPassed = 0
$script:TestsFailed = 0
function Write-Pass($msg) { Write-Host "  [PASS] $msg" -ForegroundColor Green; $script:TestsPassed++ }
function Write-Fail($msg) { Write-Host "  [FAIL] $msg" -ForegroundColor Red; $script:TestsFailed++ }
function Check($name, $got, $want) {
    if ("$got" -ceq "$want") { Write-Pass "$name = '$got'" } else { Write-Fail "$name expected '$want', got '$got'" }
}

$TempHome = Join-Path ([System.IO.Path]::GetTempPath()) ("psmux_hl_" + [guid]::NewGuid().ToString('N').Substring(0, 8))
New-Item -ItemType Directory -Force $TempHome | Out-Null
$env:USERPROFILE = $TempHome
$env:PSMUX_DATA_DIR = $TempHome
$env:PSMUX_NO_WARM = "1"
if ($Mode -eq 'shared') { $env:PSMUX_SERVER_MODE = 'shared' }

$csc = Get-ChildItem "C:\Windows\Microsoft.NET\Framework64\v4*\csc.exe" -EA SilentlyContinue | Select-Object -Last 1
$TermExe = Join-Path $TempHome 'pipe_client_output_log.exe'
$LinkExe = Join-Path $TempHome 'print_link.exe'
$LinkSrc = Join-Path $TempHome 'print_link.cs'
@'
using System; using System.Runtime.InteropServices; using System.Text; using System.Threading;
class PrintLink {
    [DllImport("kernel32.dll")] static extern IntPtr GetStdHandle(int n);
    [DllImport("kernel32.dll")] static extern bool GetConsoleMode(IntPtr h, out uint m);
    [DllImport("kernel32.dll")] static extern bool SetConsoleMode(IntPtr h, uint m);
    [DllImport("kernel32.dll")] static extern bool WriteFile(IntPtr h, byte[] b, uint n, out uint w, IntPtr o);
    static void Main() {
        IntPtr o = GetStdHandle(-11); uint m, w;
        GetConsoleMode(o, out m); SetConsoleMode(o, m | 4);
        byte[] b = Encoding.ASCII.GetBytes("before \x1b]8;;https://example.com/i763\x1b\\LINKTEXT\x1b]8;;\x1b\\ after\r\n");
        WriteFile(o, b, (uint)b.Length, out w, IntPtr.Zero);
        Thread.Sleep(Timeout.Infinite);
    }
}
'@ | Set-Content $LinkSrc -Encoding ASCII
if ($csc) {
    & $csc.FullName /nologo /optimize /out:$TermExe (Join-Path $PSScriptRoot 'pipe_client_output_log.cs') 2>&1 | Out-Null
    & $csc.FullName /nologo /optimize /out:$LinkExe $LinkSrc 2>&1 | Out-Null
}
if (-not (Test-Path $TermExe) -or -not (Test-Path $LinkExe)) {
    Write-Fail "could not build the outer terminal and the link printer (csc.exe unavailable)"
    Remove-Item -Recurse -Force $TempHome -EA SilentlyContinue
    exit 1
}

function P($case) { & $PSMUX -L $case.NS @args 2>&1 }
function Size($case) { if (Test-Path $case.Log) { (Get-Item $case.Log).Length } else { 0 } }
# What the client wrote since byte $from.
function Written($case, $from = 0) {
    if (-not (Test-Path $case.Log)) { return '' }
    $f = [IO.File]::Open($case.Log, 'Open', 'Read', 'ReadWrite')
    try {
        $null = $f.Seek($from, 'Begin')
        $b = New-Object byte[] ($f.Length - $from)
        $n = $f.Read($b, 0, $b.Length)
        [Text.Encoding]::UTF8.GetString($b, 0, $n)
    } finally { $f.Close() }
}
$Link = [char]27 + ']8;;https://example.com/i763'
# 'link' (the text inside OSC 8), 'text' (the text alone) or 'nothing'.
function Seen($bytes) {
    if ($bytes.Contains($Link)) { 'link' } elseif ($bytes.Contains('LINKTEXT')) { 'text' } else { 'nothing' }
}
function Wait-Seen($case, $from, $want) {
    for ($k = 0; $k -lt 40; $k++) {
        $seen = Seen (Written $case $from)
        if ($seen -ceq $want) { break }
        Start-Sleep -Milliseconds 200
    }
    # A link is written after its text, so give a late one time to show.
    if ($want -eq 'text') { Start-Sleep -Milliseconds 700; $seen = Seen (Written $case $from) }
    $seen
}
function Listed($case) { "$(P $case display-message -p '#{client_termfeatures}')" -match '(^|,)hyperlinks($|,)' }

$ConEmu = @{ ConEmuPID = '12345'; ConEmuANSI = 'ON' }
$Hls = 'Hls=\E]8;%?%p1%l%tid=%p1%s%;;%p2%s\E\\'
$Cases = @(
    @{ Name = 'unknown terminal, default'; Seen = 'link'; Listed = $true }
    @{ Name = 'Windows Terminal, default'; Env = @{ WT_SESSION = 'x' }; Seen = 'link'; Listed = $true }
    @{ Name = 'ConEmu, default'; Env = $ConEmu; Seen = 'text'; Listed = $false }
    @{ Name = 'ConEmu, -T hyperlinks'; Env = $ConEmu; Flags = @('-T', 'hyperlinks'); Seen = 'link'; Listed = $true }
    @{ Name = 'ConEmu, feature added'; Env = $ConEmu; Config = "set -as terminal-features '*:hyperlinks'"; Seen = 'link'; Listed = $true }
    @{ Name = 'feature removed'; Config = "set -as terminal-features '*:hyperlinks@'"; Seen = 'text'; Listed = $false }
    @{ Name = 'removed for this TERM'; Env = @{ TERM = 'xterm-256color' }; Config = "set -as terminal-features 'xterm*:hyperlinks@'"; Seen = 'text'; Listed = $false }
    @{ Name = 'removed for another TERM'; Env = @{ TERM = 'xterm-256color' }; Config = "set -as terminal-features 'vt100:hyperlinks@'"; Seen = 'link'; Listed = $true }
    @{ Name = 'a list without it'; Config = "set -g terminal-features 'xterm*:title'"; Seen = 'link'; Listed = $true }
    @{ Name = 'Hls@'; Config = "set -as terminal-overrides '*:Hls@'"; Seen = 'text'; Listed = $true }
    @{ Name = 'ConEmu, Hls set'; Env = $ConEmu; Config = "set -as terminal-overrides '*:$Hls'"; Seen = 'link'; Listed = $false }
)

Write-Host "`n=== #763: hyperlinks follow the terminal's features ($Mode server) ===" -ForegroundColor Cyan
Write-Host "  Binary: $PSMUX"
try {
    $n = 0
    foreach ($case in $Cases) {
        $n++
        $case.NS = "hl${n}_" + [guid]::NewGuid().ToString('N').Substring(0, 8)
        $case.Log = Join-Path $TempHome "outer_$n.bin"
        $case.Conf = Join-Path $TempHome "conf_$n.conf"
        Set-Content -Path $case.Conf -Value "$($case.Config)" -Encoding ASCII
        $env:PSMUX_CONFIG_FILE = $case.Conf
        $case.Started = $true
        P $case new-session -d -s s -x 120 -y 30 -- $LinkExe | Out-Null
    }
    foreach ($case in $Cases) {
        if ($case.Env) { foreach ($k in $case.Env.Keys) { Set-Item "Env:$k" $case.Env[$k] } }
        $env:PSMUX_CONFIG_FILE = $case.Conf
        $line = @("`"$($case.Log)`"", "`"$PSMUX`"", '-L', $case.NS) + @($case.Flags | Where-Object { $_ }) + @('attach', '-t', 's')
        $case.Term = Start-Process -FilePath $TermExe -PassThru -WindowStyle Hidden -ArgumentList $line
        foreach ($name in $Hints) { Remove-Item "Env:$name" -EA SilentlyContinue }
    }
    foreach ($case in $Cases) {
        Check "$($case.Name): written" (Wait-Seen $case 0 $case.Seen) $case.Seen
        Check "$($case.Name): listed" (Listed $case) $case.Listed
    }

    Write-Host "  -- while a client is attached" -ForegroundColor DarkCyan
    $case = $Cases[0]
    $from = Size $case
    P $case set -as terminal-features '*:hyperlinks@' | Out-Null
    Check 'removed: the row is drawn again without the link' (Wait-Seen $case $from 'text') 'text'
    Check 'removed: listed' (Listed $case) $false
    $from = Size $case
    P $case set -g terminal-features '*:hyperlinks' | Out-Null
    Check 'given back: the link is written again' (Wait-Seen $case $from 'link') 'link'
    Check 'given back: listed' (Listed $case) $true
}
catch { Write-Fail "exception: $_" }
finally {
    foreach ($case in $Cases) {
        if ($case.Term -and -not $case.Term.HasExited) { Stop-OwnTree -RootPid $case.Term.Id }
        if ($case.Started) { P $case kill-server | Out-Null }
    }
    Start-Sleep -Milliseconds 500
    Remove-Item -Recurse -Force $TempHome -EA SilentlyContinue
}

Write-Host "`n=== Results: $($script:TestsPassed) passed, $($script:TestsFailed) failed ===" -ForegroundColor Cyan
exit $script:TestsFailed

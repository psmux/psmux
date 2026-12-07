# Issue #1154: conpty-host auto finds the pair VS Code keeps in node_modules.asar.unpacked
#
# VS Code keeps node-pty's conpty.dll + OpenConsole.exe in
#   <app>\<commit>\resources\app\node_modules.asar.unpacked\node-pty\build\Release\conpty
# (Electron packs node_modules into node_modules.asar and leaves the DLLs and
# EXEs beside it). auto looked only in resources\app\node_modules\node-pty\...,
# which VS Code 1.149 does not have, so it fell back to the inbox host with
# "auto found no conpty.dll + OpenConsole.exe pair".
#
# Fixture: a real Microsoft signed pair is copied (signature intact) into fake
# install roots, and the server runs with LOCALAPPDATA and ProgramFiles(x86)
# pointing at them, so a per user install on the machine does not take part.
# Windows sets ProgramFiles again for every new 64 bit process, so a per
# machine install under the real Program Files can still win; such a case is
# skipped, not failed. The pair comes from PSMUX_TEST_VSCODE_PAIR (a folder
# holding conpty.dll + OpenConsole.exe) or from an installed VS Code, VS Code
# Insiders or Cursor. With neither, the suite skips.
#
# Every psmux call uses its own -L namespace and a private PSMUX_DATA_DIR.

$ErrorActionPreference = "Continue"
[Console]::OutputEncoding = [System.Text.Encoding]::UTF8
$PSMUX = if ($env:PSMUX_TEST_BIN) { $env:PSMUX_TEST_BIN } elseif ($env:PSMUX_EXE) { $env:PSMUX_EXE } else { (Get-Command psmux -EA Stop).Source }
$rand = Get-Random -Maximum 999999

$script:TestsPassed = 0
$script:TestsFailed = 0
$script:TestsSkipped = 0
function Write-Pass($msg) { Write-Host "  [PASS] $msg" -ForegroundColor Green; $script:TestsPassed++ }
function Write-Fail($msg) { Write-Host "  [FAIL] $msg" -ForegroundColor Red; $script:TestsFailed++ }
function Write-Skip($msg) { Write-Host "  [SKIP] $msg" -ForegroundColor DarkYellow; $script:TestsSkipped++ }
function Write-Info($msg) { Write-Host "  [INFO] $msg" -ForegroundColor DarkGray }

foreach ($v in 'PSMUX_SESSION', 'PSMUX_PANE', 'TMUX', 'TMUX_PANE', 'PSMUX', 'PSMUX_CONPTY_DIR', 'PSMUX_CONFIG_FILE', 'PSMUX_TEST_CONPTY_HOST_MIN_VERSION', 'SHELL') {
    Remove-Item "env:$v" -EA SilentlyContinue
}
$ownData = $false
if (-not $env:PSMUX_DATA_DIR) {
    $env:PSMUX_DATA_DIR = Join-Path $env:TEMP "psmux_asar_data_$rand"
    New-Item -ItemType Directory -Force $env:PSMUX_DATA_DIR | Out-Null
    $ownData = $true
}
$work = Join-Path $env:TEMP "psmux_asar_$rand"
New-Item -ItemType Directory -Force $work | Out-Null
# %TEMP% can hold an 8.3 short name (C:\Users\LONGUS~1\...) while Windows
# reports a process's ExecutablePath in long form, so plant the pair under the
# long path or the pane host comparison below fails on such an account.
$work = (Get-Item $work).FullName
$script:Namespaces = New-Object System.Collections.Generic.List[string]

$unpacked = "resources\app\node_modules.asar.unpacked\node-pty\build\Release\conpty"
$plain = "resources\app\node_modules\node-pty\build\Release\conpty"

# ── source pair ──────────────────────────────────────────────────────────────

function Find-InstalledPairs {
    $out = @()
    foreach ($f in 'Microsoft VS Code', 'Microsoft VS Code Insiders', 'cursor') {
        $apps = @()
        if ($env:LOCALAPPDATA) { $apps += Join-Path $env:LOCALAPPDATA "Programs\$f" }
        if ($env:ProgramFiles) { $apps += Join-Path $env:ProgramFiles $f }
        foreach ($a in $apps) {
            if (-not (Test-Path $a)) { continue }
            $bases = @($a) + @(Get-ChildItem $a -Directory -EA SilentlyContinue | ForEach-Object FullName)
            foreach ($b in $bases) {
                foreach ($r in $unpacked, $plain) {
                    $d = Join-Path $b $r
                    if ((Test-Path (Join-Path $d 'conpty.dll')) -and (Test-Path (Join-Path $d 'OpenConsole.exe'))) { $out += $d }
                }
            }
        }
    }
    return $out
}

$installed = @(Find-InstalledPairs)
$source = $null
if ($env:PSMUX_TEST_VSCODE_PAIR -and (Test-Path (Join-Path $env:PSMUX_TEST_VSCODE_PAIR 'conpty.dll')) -and (Test-Path (Join-Path $env:PSMUX_TEST_VSCODE_PAIR 'OpenConsole.exe'))) {
    $source = $env:PSMUX_TEST_VSCODE_PAIR
} elseif ($installed.Count -gt 0) {
    $source = $installed[0]
}
Write-Host "build $([Environment]::OSVersion.Version.Build), $((& $PSMUX -V) -join ' '), source pair: $(if ($source) { $source } else { 'none' })"

# ── helpers ──────────────────────────────────────────────────────────────────

function New-Conf([string]$text) {
    $f = Join-Path $work ("conf_{0}.conf" -f (Get-Random -Maximum 99999))
    Set-Content -Path $f -Value $text -Encoding ASCII
    return $f
}
$confAuto = New-Conf "set -s conpty-host auto"

# Fake install roots: <root>\LocalAppData, <root>\ProgramFiles, <root>\ProgramFilesX86.
function New-Roots([string]$name) {
    $r = Join-Path $work $name
    foreach ($d in 'LocalAppData', 'ProgramFiles', 'ProgramFilesX86') { New-Item -ItemType Directory -Force (Join-Path $r $d) | Out-Null }
    return $r
}
function Set-Pair([string]$dir) {
    New-Item -ItemType Directory -Force $dir | Out-Null
    Copy-Item (Join-Path $source 'conpty.dll'), (Join-Path $source 'OpenConsole.exe') $dir -Force
}
function Get-RootsEnv([string]$r) {
    return @{
        'LOCALAPPDATA'      = Join-Path $r 'LocalAppData'
        'ProgramFiles'      = Join-Path $r 'ProgramFiles'
        'ProgramFiles(x86)' = Join-Path $r 'ProgramFilesX86'
    }
}

# Start a detached session (a cmd.exe pane) with a config and extra env for the server.
function Start-Sess([string]$ns, [string]$conf, [hashtable]$envs = @{}) {
    $script:Namespaces.Add($ns)
    $saved = @{}
    $envs['PSMUX_CONFIG_FILE'] = $conf
    foreach ($k in $envs.Keys) { $saved[$k] = [Environment]::GetEnvironmentVariable($k); [Environment]::SetEnvironmentVariable($k, $envs[$k]) }
    try {
        & $PSMUX -L $ns new-session -d -s s -x 120 -y 40 cmd.exe 2>&1 | Out-Null
    } finally {
        foreach ($k in $saved.Keys) { [Environment]::SetEnvironmentVariable($k, $saved[$k]) }
    }
    $deadline = (Get-Date).AddSeconds(20)
    while ((Get-Date) -lt $deadline) {
        if ((& $PSMUX -L $ns has-session -t s 2>&1 | Out-String).Trim() -eq '' -and $LASTEXITCODE -eq 0) { return $true }
        Start-Sleep -Milliseconds 200
    }
    return $false
}

function Fmt([string]$ns, [string]$f) { (& $PSMUX -L $ns display -p -t s $f 2>&1 | Out-String).Trim() }

# The pseudo console hosts the server started (with --headless).
function Get-Hosts([string]$ns) {
    $srv = Fmt $ns '#{pid}'
    if ($srv -notmatch '^\d+$') { return @() }
    return @(Get-CimInstance Win32_Process -Filter "ParentProcessId=$srv" -EA SilentlyContinue |
        Where-Object { $_.Name -in 'conhost.exe', 'OpenConsole.exe' -and $_.CommandLine -match '--headless' })
}
function Norm([string]$p) { if ($p -and $p.StartsWith('\\?\')) { $p.Substring(4) } else { "$p" } }

function Wait-Capture([string]$ns, [string]$pattern, [int]$sec = 15) {
    $deadline = (Get-Date).AddSeconds($sec)
    while ((Get-Date) -lt $deadline) {
        if ((& $PSMUX -L $ns capture-pane -p -t s 2>&1 | Out-String) -match $pattern) { return $true }
        Start-Sleep -Milliseconds 250
    }
    return $false
}

function Stop-Ns([string]$ns) { & $PSMUX -L $ns kill-server 2>&1 | Out-Null; Start-Sleep -Milliseconds 500 }

# auto with the given roots must pick $expect and host the pane in its OpenConsole.exe.
function Test-AutoPicks([string]$label, [hashtable]$envs, [string]$expect, [string]$tag) {
    $ns = "asar$tag$rand"
    if (-not (Start-Sess $ns $confAuto $envs)) { Write-Fail "$label : the session never came up"; return }
    $h = Fmt $ns '#{conpty_host}|#{conpty_host_path}|#{conpty_host_version}'
    $p = $h -split '\|'
    if ($p[0] -eq 'openconsole' -and $env:ProgramFiles -and (Norm $p[1]).StartsWith($env:ProgramFiles + '\', [StringComparison]::OrdinalIgnoreCase)) {
        Write-Skip "$label : auto picked the machine's own $(Norm $p[1]) (Program Files cannot be redirected for the server)"
        Stop-Ns $ns
        return
    }
    if ($p[0] -eq 'openconsole' -and (Norm $p[1]) -eq $expect) {
        Write-Pass "$label : auto picked it (OpenConsole $($p[2]))"
    } else {
        Write-Fail "$label : auto reports [$h], reason [$(Fmt $ns '#{conpty_host_reason}')], expected openconsole at $expect"
    }
    $hosts = Get-Hosts $ns
    $oc = Join-Path $expect 'OpenConsole.exe'
    if ($hosts.Count -ge 1 -and @($hosts | Where-Object { (Norm $_.ExecutablePath) -ne $oc }).Count -eq 0) {
        Write-Pass "$label : the pane host is that OpenConsole.exe"
    } else {
        Write-Fail "$label : pane hosts: $(($hosts | ForEach-Object { Norm $_.ExecutablePath }) -join ', ')"
    }
    & $PSMUX -L $ns send-keys -t s "echo ASAR_OK_$tag" Enter
    if (Wait-Capture $ns "(?m)^ASAR_OK_$tag") { Write-Pass "$label : the pane runs commands" } else { Write-Fail "$label : the pane did not echo" }
    Stop-Ns $ns
}

if (-not $source) {
    Write-Skip "no conpty.dll + OpenConsole.exe pair: set PSMUX_TEST_VSCODE_PAIR or install VS Code"
} else {

# ── 1. VS Code's layout: <app>\<commit>\...\node_modules.asar.unpacked ──────

Write-Host "`n[1] per user VS Code, versioned layout, node-pty in node_modules.asar.unpacked" -ForegroundColor Yellow
$r1 = New-Roots 'r1'
$app1 = Join-Path $r1 'LocalAppData\Programs\Microsoft VS Code\fd90a6deb0'
$d1 = Join-Path $app1 $unpacked
Set-Pair $d1
# What else VS Code has there: the packed archive and a node_modules without node-pty.
Set-Content (Join-Path $app1 'resources\app\node_modules.asar') 'packed'
New-Item -ItemType Directory -Force (Join-Path $app1 'resources\app\node_modules\zod') | Out-Null
Test-AutoPicks "versioned node_modules.asar.unpacked" (Get-RootsEnv $r1) $d1 'a'

# ── 2. classic layout, per machine ───────────────────────────────────────────

# Windows sets ProgramFiles again for every new 64 bit process, so a changed
# ProgramFiles never reaches the server; ProgramFiles(x86) is passed on as set.
Write-Host "`n[2] per machine VS Code, classic layout, node-pty in node_modules.asar.unpacked" -ForegroundColor Yellow
$r2 = New-Roots 'r2'
$d2 = Join-Path $r2 "ProgramFilesX86\Microsoft VS Code\$unpacked"
Set-Pair $d2
Test-AutoPicks "classic node_modules.asar.unpacked" (Get-RootsEnv $r2) $d2 'b'

# ── 3. node_modules still found ──────────────────────────────────────────────

Write-Host "`n[3] node-pty in a plain node_modules is still found" -ForegroundColor Yellow
$r3 = New-Roots 'r3'
$d3 = Join-Path $r3 "LocalAppData\Programs\cursor\$plain"
Set-Pair $d3
Test-AutoPicks "plain node_modules" (Get-RootsEnv $r3) $d3 'c'

# ── 4. nothing in either place: inbox, with the reason ──────────────────────

Write-Host "`n[4] an app folder with neither: inbox, with the reason" -ForegroundColor Yellow
$r4 = New-Roots 'r4'
New-Item -ItemType Directory -Force (Join-Path $r4 'LocalAppData\Programs\Microsoft VS Code\fd90a6deb0\resources\app\node_modules.asar.unpacked\node-pty') | Out-Null
$ns = "asard$rand"
if (Start-Sess $ns $confAuto (Get-RootsEnv $r4)) {
    $h = Fmt $ns '#{conpty_host}|#{conpty_host_reason}'
    if ($h -eq 'inbox|auto found no conpty.dll + OpenConsole.exe pair; using inbox') { Write-Pass "inbox: $h" } else { Write-Fail "reports [$h]" }
    Stop-Ns $ns
} else { Write-Fail "the session never came up" }

# ── 5. the machine's own install ─────────────────────────────────────────────

Write-Host "`n[5] auto with the machine's own roots" -ForegroundColor Yellow
$realUnpacked = @($installed | Where-Object { $_ -like "*\node_modules.asar.unpacked\*" })
if ($realUnpacked.Count -eq 0) {
    Write-Skip "no installed VS Code style app keeps the pair in node_modules.asar.unpacked"
} else {
    $ns = "asare$rand"
    if (Start-Sess $ns $confAuto) {
        $h = Fmt $ns '#{conpty_host}|#{conpty_host_path}'
        $p = $h -split '\|'
        if ($p[0] -eq 'openconsole' -and $installed -contains (Norm $p[1])) { Write-Pass "auto picked the installed $(Norm $p[1])" } else { Write-Fail "auto reports [$h], reason [$(Fmt $ns '#{conpty_host_reason}')]; installed: $($installed -join ', ')" }
        Stop-Ns $ns
    } else { Write-Fail "the session never came up" }
}

}

# ── cleanup ──────────────────────────────────────────────────────────────────

foreach ($ns in $script:Namespaces) { & $PSMUX -L $ns kill-server 2>&1 | Out-Null }
Start-Sleep -Seconds 1
for ($i = 0; $i -lt 10 -and (Test-Path $work); $i++) {
    Remove-Item $work -Recurse -Force -EA SilentlyContinue
    if (Test-Path $work) { Start-Sleep -Milliseconds 500 }
}
if ($ownData) { Remove-Item $env:PSMUX_DATA_DIR -Recurse -Force -EA SilentlyContinue }

Write-Host "`nResults: $($script:TestsPassed) passed, $($script:TestsFailed) failed, $($script:TestsSkipped) skipped"
exit $script:TestsFailed

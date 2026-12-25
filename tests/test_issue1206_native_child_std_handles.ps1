# Issue #1206: a console program run straight from the shell in a pane must
# get the pane's console as stdin, stdout and stderr, as it does with
# Start-Process -NoNewWindow in the same pane and as it does outside psmux.
# The report: wsl.exe started from PowerShell in a pane saw pipe:[...] on
# fds 0, 1 and 2 (bash `read` returned at once, choice.exe said its input was
# empty), while Start-Process -NoNewWindow gave /dev/pts/N.
#
# THE ORACLE: Windows Terminal / conhost outside psmux. wsl.exe hands the
# Linux side a pty only for std handles that pass GetFileType == FILE_TYPE_CHAR
# and GetConsoleMode (microsoft/WSL svccomm.cpp, IsConsoleHandle), so the WSL
# free check here is the same test run on the handles a child receives.
#
# For every server mode (default and PSMUX_SERVER_MODE=shared), every shell
# (powershell.exe, and pwsh.exe when installed) and every pane kind (the first
# pane of a session and a new window, which takes a warm spare when the pool
# has one, plus a cold window with the pool off) the pane runs:
#   SELF   the probe in the pane shell itself
#   CHILD  powershell.exe -File probe, typed straight at the prompt
#   SP     the same through Start-Process -NoNewWindow -Wait
# Each writes "in=<type>/<console|noconsole> out=... err=..." to a file, so the
# check never reads the screen. All three must say char/console.
# When wsl.exe has a distribution, the WSL probe of the report runs as well
# (readlink of fds 0..2 of the Linux shell, written to a file from inside Linux).
#
# Set PSMUX_TEST_BIN to test a binary that is not on PATH.

$ErrorActionPreference = 'Continue'
$PSMUX = if ($env:PSMUX_TEST_BIN) { $env:PSMUX_TEST_BIN } else { (Get-Command psmux -EA Stop).Source }
$script:TestsPassed = 0; $script:TestsFailed = 0; $script:TestsSkipped = 0
function Write-Pass($m) { Write-Host "  [PASS] $m" -ForegroundColor Green; $script:TestsPassed++ }
function Write-Fail($m) { Write-Host "  [FAIL] $m" -ForegroundColor Red; $script:TestsFailed++ }
function Write-Skip($m) { Write-Host "  [SKIP] $m" -ForegroundColor Yellow; $script:TestsSkipped++ }

Write-Host "binary: $PSMUX ($((& $PSMUX -V) -join ' '))" -ForegroundColor Cyan
Get-ChildItem Env: | Where-Object Name -match '^(PSMUX_|TMUX)|^SHELL$' | ForEach-Object { Remove-Item "Env:$($_.Name)" }
$savedProfile = $env:USERPROFILE
$TAG = [guid]::NewGuid().ToString('N').Substring(0, 6)
$root = Join-Path ([System.IO.Path]::GetTempPath()) ("psmux_1206_" + $TAG)
New-Item -ItemType Directory -Force (Join-Path $root 'data'), (Join-Path $root 'out') | Out-Null
$env:USERPROFILE = $root
$env:PSMUX_DATA_DIR = Join-Path $root 'data'
Push-Location $root

$probe = Join-Path $root 'probe.ps1'
@'
param([string]$Out, [string]$Tag)
Add-Type -Namespace P1206 -Name K -MemberDefinition @"
[DllImport("kernel32.dll")] public static extern System.IntPtr GetStdHandle(int n);
[DllImport("kernel32.dll")] public static extern int GetFileType(System.IntPtr h);
[DllImport("kernel32.dll")] public static extern bool GetConsoleMode(System.IntPtr h, out int m);
"@
$t = @{ 0 = 'unknown'; 1 = 'disk'; 2 = 'char'; 3 = 'pipe' }
$parts = foreach ($n in -10, -11, -12) {
    $h = [P1206.K]::GetStdHandle($n); $m = 0
    $c = if ([P1206.K]::GetConsoleMode($h, [ref]$m)) { 'console' } else { 'noconsole' }
    '{0}={1}/{2}' -f @{ -10 = 'in'; -11 = 'out'; -12 = 'err' }[$n], $t[[int][P1206.K]::GetFileType($h)], $c
}
# PowerShell starts a native program with all three streams piped once its own
# IsServerSide flag is set, and any process that connects into this shell
# (Enter-PSHostProcess, a NamedPipeConnectionInfo runspace) sets it for good,
# with or without psmux. The affected panes of #1206 had it set, so it is recorded.
$f = [psobject].Assembly.GetType('System.Management.Automation.NativeCommandProcessor').GetProperty('IsServerSide', [Reflection.BindingFlags]'NonPublic,Static')
Set-Content -Path "$Out.flag" -Value $(if ($f) { $f.GetValue($null) } else { 'unknown' }) -Encoding ascii
# Written to a side file and renamed, so the reader never sees half a line.
Set-Content -Path "$Out.tmp" -Value ("$Tag " + ($parts -join ' ')) -Encoding ascii
Move-Item -Force "$Out.tmp" $Out
'@ | Set-Content $probe -Encoding ascii

$want = 'in=char/console out=char/console err=char/console'
$ps51 = Join-Path $env:SystemRoot 'System32\WindowsPowerShell\v1.0\powershell.exe'
$shells = [ordered]@{ powershell = $ps51 }
$pw = Get-Command pwsh.exe -ErrorAction SilentlyContinue
if ($pw) { $shells['pwsh'] = $pw.Source } else { Write-Skip 'pwsh.exe not installed: powershell.exe only' }

# A WSL distribution for the probe of the report, if this machine has one.
$distro = $null
if (Get-Command wsl.exe -ErrorAction SilentlyContinue) {
    # The inbox wsl.exe of a machine without WSL may offer to install it and
    # wait, so the listing gets 20 s and is stopped by its own PID after that.
    $lf = Join-Path $root 'wsl-list.txt'
    $wp = Start-Process wsl.exe -ArgumentList '-l', '-q' -RedirectStandardOutput $lf -RedirectStandardError (Join-Path $root 'wsl-list.err') -WindowStyle Hidden -PassThru
    if (-not $wp.WaitForExit(20000)) { Stop-Process -Id $wp.Id -Force -ErrorAction SilentlyContinue }
    $list = if (Test-Path $lf) { [IO.File]::ReadAllText($lf, [Text.Encoding]::Unicode) -replace "`0", '' } else { '' }
    $distro = @($list -split "`r?`n" | ForEach-Object { $_.Trim() } | Where-Object { $_ -and $_ -notmatch '^(docker-desktop|podman-machine)' })[0]
    # Without WSL the listing prints a message, not names: keep the name only
    # if that distribution really runs a command.
    if ($distro) {
        $vf = Join-Path $root 'wsl-check.txt'
        $wp = Start-Process wsl.exe -ArgumentList '-d', $distro, '--exec', 'echo', 'r1206ok' -RedirectStandardOutput $vf -RedirectStandardError (Join-Path $root 'wsl-check.err') -WindowStyle Hidden -PassThru
        if (-not $wp.WaitForExit(60000)) { Stop-Process -Id $wp.Id -Force -ErrorAction SilentlyContinue }
        if (-not ((Test-Path $vf) -and (Get-Content $vf -Raw) -match 'r1206ok')) { $distro = $null }
    }
}
if (-not $distro) { Write-Skip 'no WSL distribution: the wsl.exe readlink probe is left out' }

$namespaces = New-Object System.Collections.Generic.List[string]
function P { & $PSMUX -L $script:ns @args 2>&1 }
function Wait-File([string]$f, [int]$ms = 30000) {
    $deadline = (Get-Date).AddMilliseconds($ms)
    while ((Get-Date) -lt $deadline) {
        if ((Test-Path $f) -and (Get-Item $f).Length -gt 0) {
            # The writer may still hold the file (the wsl.exe probe writes it in place).
            try { return ([IO.File]::ReadAllText($f)).Trim() } catch { }
        }
        Start-Sleep -Milliseconds 150
    }
    $null
}
function Wait-Prompt([string]$t) {
    $deadline = (Get-Date).AddSeconds(30)
    while ((Get-Date) -lt $deadline) {
        if ((P capture-pane -p -t $t | Out-String) -match 'PS [A-Z]:\\') { return $true }
        Start-Sleep -Milliseconds 200
    }
    $false
}

function Test-Pane([string]$label, [string]$t) {
    if (-not (Wait-Prompt $t)) { Write-Fail "$label`: no prompt in $t"; return }
    $o = Join-Path $root "out\$($label -replace '[^\w]', '_')"
    $checks = [ordered]@{
        SELF  = "& '$probe' -Out '$o.self' -Tag SELF"
        CHILD = "& '$ps51' -NoProfile -ExecutionPolicy Bypass -File '$probe' -Out '$o.child' -Tag CHILD"
        SP    = "Start-Process '$ps51' -ArgumentList '-NoProfile','-ExecutionPolicy','Bypass','-File','$probe','-Out','$o.sp','-Tag','SP' -NoNewWindow -Wait"
    }
    foreach ($k in $checks.Keys) {
        P send-keys -t $t -l $checks[$k] | Out-Null
        P send-keys -t $t Enter | Out-Null
        $got = Wait-File "$o.$($k.ToLower())"
        if ($null -eq $got) { Write-Fail "$label $k`: the probe wrote nothing"; continue }
        $got = $got -replace '^\w+ ', ''
        if ($got -ceq $want) { Write-Pass "$label $k -> $got" } else {
            $flag = if (Test-Path "$o.self.flag") { (Get-Content "$o.self.flag" -Raw).Trim() } else { 'not read' }
            Write-Fail "$label $k gave [$got], expected [$want] (IsServerSide in the pane shell: $flag; True means another process connected into it, see #1206)"
        }
    }
    if (-not $script:controlDone) {
        # Control: the same child with its input and output piped must read as
        # pipes, which proves the probe tells a pipe from the console.
        $script:controlDone = $true
        P send-keys -t $t -l "'' | & '$ps51' -NoProfile -ExecutionPolicy Bypass -File '$probe' -Out '$o.ctl' -Tag CTL | Out-Host" | Out-Null
        P send-keys -t $t Enter | Out-Null
        $got = Wait-File "$o.ctl"
        if ($got -match 'in=pipe/noconsole out=pipe/noconsole') { Write-Pass "control: a piped child reads as [$($got -replace '^\w+ ', '')]" }
        else { Write-Fail "control: a piped child gave [$got], expected in and out as pipes" }
    }
    if ($distro) {
        $wf = "$o.wsl"
        # The default automount path, worked out here so no untimed wsl.exe call is needed.
        $lin = '/mnt/' + $wf.Substring(0, 1).ToLower() + ($wf.Substring(2) -replace '\\', '/')
        # readlink reads the fds of sh ($$), which stay as wsl.exe set them up:
        # only the echo that follows writes to the file.
        $cmd = "wsl.exe -d $distro --exec sh -c 'x=`$(readlink /proc/`$`$/fd/0 /proc/`$`$/fd/1 /proc/`$`$/fd/2); echo `$x > $lin'"
        P send-keys -t $t -l $cmd | Out-Null
        P send-keys -t $t Enter | Out-Null
        $got = Wait-File $wf 60000
        if ($null -eq $got) { Write-Fail "$label WSL: nothing written"; return }
        $fds = @($got -split '\s+' | Where-Object { $_ })
        if ($fds.Count -eq 3 -and @($fds | Where-Object { $_ -notmatch '^/dev/pts/\d+$' }).Count -eq 0) {
            Write-Pass "$label WSL fds 0..2 -> $($fds -join ' ')"
        } else { Write-Fail "$label WSL fds 0..2 gave [$($fds -join ' ')], expected /dev/pts/N on all three" }
    }
}

try {
    foreach ($mode in 'default', 'shared') {
        foreach ($sh in $shells.Keys) {
            foreach ($pool in 'warm', 'nowarm') {
                Write-Host "`n========== mode=$mode shell=$sh pool=$pool ==========" -ForegroundColor Cyan
                if ($mode -eq 'shared') { $env:PSMUX_SERVER_MODE = 'shared' } else { Remove-Item Env:PSMUX_SERVER_MODE -ErrorAction SilentlyContinue }
                if ($pool -eq 'nowarm') { $env:PSMUX_NO_WARM = '1' } else { Remove-Item Env:PSMUX_NO_WARM -ErrorAction SilentlyContinue }
                $script:ns = "i1206$TAG$($mode[0])$($sh[1])$($pool[0])"; $namespaces.Add($script:ns)
                $conf = Join-Path $root "$($script:ns).conf"
                "set -g default-shell `"$($shells[$sh])`"`nset -g status-interval 0" | Set-Content $conf -Encoding ascii
                P -f $conf new-session -d -s s -x 160 -y 40 | Out-Null
                Test-Pane "$mode/$sh/$pool first-pane" 's:0'
                # The pool fills in the background; give it the time a user has.
                Start-Sleep -Seconds 3
                P new-window -t s | Out-Null
                Test-Pane "$mode/$sh/$pool new-window" 's:1'
                P kill-server | Out-Null
            }
        }
    }
} finally {
    foreach ($n in $namespaces) { & $PSMUX -L $n kill-server 2>$null | Out-Null }
    Pop-Location
    $env:USERPROFILE = $savedProfile
    Start-Sleep -Milliseconds 500
    Remove-Item -Recurse -Force $root -ErrorAction SilentlyContinue
}

Write-Host "`nResults: $($script:TestsPassed) passed, $($script:TestsFailed) failed, $($script:TestsSkipped) skipped"
exit $script:TestsFailed

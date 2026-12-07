# conpty-host: the server option that picks the panes' console host.
#
#   inbox (default)  the system conhost, exactly as before the option existed
#   auto             an installed Microsoft signed conpty.dll + OpenConsole.exe
#                    1.22+ pair where VS Code style apps keep node-pty's copy
#   <directory>      that pair, checked the same way
#
# Why: the inbox conhost holds every PSReadLine keystroke for one 16 ms frame;
# OpenConsole 1.22+ passes it through (pwsh echo 17 ms -> 3 ms through psmux).
#
# Fixture: an installed VS Code is used as is. Without one, the suite plants
# the pair from PSMUX_TEST_VSCODE_PAIR (a folder holding a VS Code
# node-pty conpty.dll + OpenConsole.exe) into a VS Code style path under
# %LOCALAPPDATA%\Programs\Microsoft VS Code\<commit>\... and removes it at
# the end. With neither, the auto cases that need a pair are skipped.
#
# Every psmux call uses its own -L namespace and a private PSMUX_DATA_DIR.

$ErrorActionPreference = "Continue"
[Console]::OutputEncoding = [System.Text.Encoding]::UTF8
$PSMUX = if ($env:PSMUX_TEST_BIN) { $env:PSMUX_TEST_BIN } elseif ($env:PSMUX_EXE) { $env:PSMUX_EXE } else { (Get-Command psmux -EA Stop).Source }
$Tests = Split-Path -Parent $MyInvocation.MyCommand.Path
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
    $env:PSMUX_DATA_DIR = Join-Path $env:TEMP "psmux_conpty_host_$rand"
    New-Item -ItemType Directory -Force $env:PSMUX_DATA_DIR | Out-Null
    $ownData = $true
}
$work = Join-Path $env:TEMP "psmux_conpty_host_work_$rand"
New-Item -ItemType Directory -Force $work | Out-Null
$script:Namespaces = New-Object System.Collections.Generic.List[string]

# ── fixture ──────────────────────────────────────────────────────────────────

# VS Code keeps node-pty in node_modules.asar.unpacked (Electron packs
# node_modules into node_modules.asar and leaves the DLLs and EXEs beside it);
# an app that does not pack keeps it in node_modules. The pair is planted
# where VS Code has it.
$rels = @("resources\app\node_modules.asar.unpacked\node-pty\build\Release\conpty",
          "resources\app\node_modules\node-pty\build\Release\conpty")
$rel = $rels[0]
function Find-VSCodePairs {
    $out = @()
    $apps = @()
    foreach ($f in 'Microsoft VS Code', 'Microsoft VS Code Insiders', 'cursor') {
        if ($env:LOCALAPPDATA) { $apps += Join-Path $env:LOCALAPPDATA "Programs\$f" }
        if ($env:ProgramFiles) { $apps += Join-Path $env:ProgramFiles $f }
    }
    foreach ($a in $apps) {
        if (-not (Test-Path $a)) { continue }
        $bases = @($a) + @(Get-ChildItem $a -Directory -EA SilentlyContinue | ForEach-Object FullName)
        foreach ($d in @(foreach ($b in $bases) { foreach ($r in $rels) { Join-Path $b $r } })) {
            if ((Test-Path (Join-Path $d 'conpty.dll')) -and (Test-Path (Join-Path $d 'OpenConsole.exe'))) { $out += $d }
        }
    }
    return $out
}

$planted = $null
$pairs = @(Find-VSCodePairs)
if ($pairs.Count -eq 0 -and $env:PSMUX_TEST_VSCODE_PAIR -and (Test-Path (Join-Path $env:PSMUX_TEST_VSCODE_PAIR 'conpty.dll'))) {
    $appRoot = Join-Path $env:LOCALAPPDATA "Programs\Microsoft VS Code"
    if (-not (Test-Path $appRoot)) { $planted = $appRoot }
    $dst = Join-Path $appRoot "psmuxtest0\$rel"
    New-Item -ItemType Directory -Force $dst | Out-Null
    Copy-Item (Join-Path $env:PSMUX_TEST_VSCODE_PAIR 'conpty.dll'), (Join-Path $env:PSMUX_TEST_VSCODE_PAIR 'OpenConsole.exe') $dst -Force
    if (-not $planted) { $planted = Join-Path $appRoot "psmuxtest0" }
    Write-Info "planted the pair at $dst"
    $pairs = @(Find-VSCodePairs)
}
# The newest pair is what auto must pick.
$expect = $null; $expectVer = $null
foreach ($p in $pairs) {
    $v = [version]((Get-Item (Join-Path $p 'conpty.dll')).VersionInfo.FileVersion -replace '[^0-9.].*$', '')
    if ($null -eq $expectVer -or $v -gt $expectVer) { $expect = $p; $expectVer = $v }
}
Write-Host "build $([Environment]::OSVersion.Version.Build), $((& $PSMUX -V) -join ' '), pair: $(if ($expect) { "$expect ($expectVer)" } else { 'none' })"

# ── helpers ──────────────────────────────────────────────────────────────────

function New-Conf([string]$text) {
    $f = Join-Path $work ("conf_{0}.conf" -f (Get-Random -Maximum 99999))
    Set-Content -Path $f -Value $text -Encoding ASCII
    return $f
}

# Start a detached session with a config (and extra env for the server).
function Start-Sess([string]$ns, [string]$conf, [hashtable]$envs = @{}, [string[]]$cmd = @(), [string]$name = "s") {
    $script:Namespaces.Add($ns)
    $saved = @{}
    $envs['PSMUX_CONFIG_FILE'] = $conf
    foreach ($k in $envs.Keys) { $saved[$k] = [Environment]::GetEnvironmentVariable($k); [Environment]::SetEnvironmentVariable($k, $envs[$k]) }
    try {
        & $PSMUX -L $ns new-session -d -s $name -x 120 -y 40 @cmd 2>&1 | Out-Null
    } finally {
        foreach ($k in $saved.Keys) { [Environment]::SetEnvironmentVariable($k, $saved[$k]) }
    }
    $deadline = (Get-Date).AddSeconds(20)
    while ((Get-Date) -lt $deadline) {
        if ((& $PSMUX -L $ns has-session -t $name 2>&1 | Out-String).Trim() -eq '' -and $LASTEXITCODE -eq 0) { return $true }
        Start-Sleep -Milliseconds 200
    }
    return $false
}

function Fmt([string]$ns, [string]$t, [string]$f) { (& $PSMUX -L $ns display -p -t $t $f 2>&1 | Out-String).Trim() }

# The pseudo console hosts the server started (conhost.exe / OpenConsole.exe
# with --headless). The server's own console host (`conhost.exe 0x4`: it is a
# console program started without a window) is not a pane host.
function Get-Hosts([string]$ns, [string]$t) {
    $srv = Fmt $ns $t '#{pid}'
    if ($srv -notmatch '^\d+$') { return @() }
    return @(Get-CimInstance Win32_Process -Filter "ParentProcessId=$srv" -EA SilentlyContinue |
        Where-Object { $_.Name -in 'conhost.exe', 'OpenConsole.exe' -and $_.CommandLine -match '--headless' })
}
# conpty.dll starts OpenConsole.exe by its own module path, which psmux loads
# by its canonical \\?\ form.
function Norm([string]$p) { if ($p -and $p.StartsWith('\\?\')) { $p.Substring(4) } else { "$p" } }

function Wait-Capture([string]$ns, [string]$t, [string]$pattern, [int]$sec = 15) {
    $deadline = (Get-Date).AddSeconds($sec)
    $cap = ""
    while ((Get-Date) -lt $deadline) {
        $cap = (& $PSMUX -L $ns capture-pane -p -t $t 2>&1 | Out-String)
        if ($cap -match $pattern) { return $true }
        Start-Sleep -Milliseconds 250
    }
    $last = @(($cap -split "`r?`n") | Where-Object { $_.Trim() } | Select-Object -Last 4) -join ' | '
    Write-Info ("capture of {0} did not match /{1}/; last lines: {2}" -f $t, $pattern, $last)
    return $false
}

function Wait-Prompt([string]$ns, [string]$t) { Wait-Capture $ns $t 'PS [A-Z]:\\[^\r\n]*>\s*$|PS [A-Z]:\\.*>' 30 | Out-Null }

function Measure-BashResize([string]$ns, [string]$t) {
    $lost = 0
    for ($i = 0; $i -lt 8; $i++) {
        $w = if ($i % 2) { 120 } else { 80 }
        & $PSMUX -L $ns resize-window -t $t -x $w -y 40 2>&1 | Out-Null
        & $PSMUX -L $ns send-keys -t $t "echo R${i}_$rand" Enter
        if (-not (Wait-Capture $ns $t "(?m)^R${i}_$rand" 8)) { $lost++ }
    }
    return $lost
}

function Stop-Ns([string]$ns) { & $PSMUX -L $ns kill-server 2>&1 | Out-Null; Start-Sleep -Milliseconds 300 }

$confEmpty = New-Conf "# nothing"
$confAuto = New-Conf "set -s conpty-host auto"

# ── 1. unset: the inbox host, nothing probed or loaded ───────────────────────

Write-Host "`n[1] option unset: inbox host, as before" -ForegroundColor Yellow
$ns = "chA$rand"
if (Start-Sess $ns $confEmpty) {
    Wait-Prompt $ns "s"
    $h = Fmt $ns "s" '#{conpty_host}|#{conpty_host_path}|#{conpty_host_reason}'
    if ($h -eq 'inbox||conpty-host is inbox') { Write-Pass "#{conpty_host} = inbox, reason 'conpty-host is inbox'" } else { Write-Fail "unset reports [$h]" }
    $sv = (& $PSMUX -L $ns show -sv conpty-host 2>&1 | Out-String).Trim()
    if ($sv -eq 'inbox') { Write-Pass "show -sv conpty-host = inbox (the default)" } else { Write-Fail "show -sv conpty-host = [$sv]" }
    $hosts = Get-Hosts $ns "s"
    if ($hosts.Count -ge 1 -and @($hosts | Where-Object Name -ne 'conhost.exe').Count -eq 0) { Write-Pass "every pane host is the inbox conhost.exe ($($hosts.Count))" } else { Write-Fail "pane hosts: $(($hosts | ForEach-Object Name) -join ',')" }
    $srvPid = [int](Fmt $ns "s" '#{pid}')
    $mods = @((Get-Process -Id $srvPid).Modules | ForEach-Object { $_.ModuleName.ToLower() })
    if ($mods -notcontains 'conpty.dll') { Write-Pass "the server loaded no conpty.dll" } else { Write-Fail "the server loaded a conpty.dll with the option unset" }
    Write-Info ("server modules: wintrust.dll {0}, version.dll {1}, crypt32.dll {2} (loaded by Windows itself if present; psmux maps them only for auto or a directory)" -f `
        ($mods -contains 'wintrust.dll'), ($mods -contains 'version.dll'), ($mods -contains 'crypt32.dll'))
    & $PSMUX -L $ns send-keys -t s "echo INBOX_OK_$rand" Enter
    if (Wait-Capture $ns "s" "(?m)^INBOX_OK_$rand") { Write-Pass "the pwsh pane runs commands" } else { Write-Fail "the pwsh pane did not echo" }
    Stop-Ns $ns
} else { Write-Fail "session with no option never came up" }

# ── 2. auto with a pair ──────────────────────────────────────────────────────

Write-Host "`n[2] conpty-host auto picks the installed pair" -ForegroundColor Yellow
$autoOk = $false
if (-not $expect) {
    Write-Skip "no VS Code style pair on this machine and PSMUX_TEST_VSCODE_PAIR not set"
} else {
    $ns = "chB$rand"
    if (Start-Sess $ns $confAuto) {
        Wait-Prompt $ns "s"
        $h = Fmt $ns "s" '#{conpty_host}|#{conpty_host_path}|#{conpty_host_version}'
        $p = $h -split '\|'
        if ($p[0] -eq 'openconsole' -and $p[1] -eq $expect) { Write-Pass "auto picked $($p[1]) (OpenConsole $($p[2]))"; $autoOk = $true } else { Write-Fail "auto reports [$h], expected openconsole at $expect" }
        $reason = Fmt $ns "s" '#{conpty_host_reason}'
        if ($reason -like 'auto picked *') { Write-Pass "reason: $reason" } else { Write-Fail "reason: $reason" }
        $sv = (& $PSMUX -L $ns show -sv conpty-host 2>&1 | Out-String).Trim()
        if ($sv -eq 'auto') { Write-Pass "show -sv conpty-host = auto" } else { Write-Fail "show -sv conpty-host = [$sv]" }
        & $PSMUX -L $ns split-window -t s 2>&1 | Out-Null
        & $PSMUX -L $ns new-window -t s 2>&1 | Out-Null
        Start-Sleep -Seconds 3
        $hosts = Get-Hosts $ns "s"
        $panes = @((& $PSMUX -L $ns list-panes -s -t s -F '#{pane_id}' 2>&1)).Count
        $oc = @($hosts | Where-Object { $_.Name -eq 'OpenConsole.exe' -and (Norm $_.ExecutablePath) -eq (Join-Path $expect 'OpenConsole.exe') })
        $ch = @($hosts | Where-Object { $_.Name -eq 'conhost.exe' })
        Write-Info ("pane hosts: " + (@($hosts | ForEach-Object { "$($_.Name) $(Norm $_.ExecutablePath)" } | Sort-Object -Unique) -join '; '))
        if ($oc.Count -ge $panes -and $ch.Count -eq 0) { Write-Pass "all $panes panes (first window, split, new window) run on that OpenConsole.exe; no inbox conhost left (the pre config boot pane was retired)" } else { Write-Fail "panes $panes, OpenConsole $($oc.Count), conhost $($ch.Count)" }
        & $PSMUX -L $ns send-keys -t s:0.0 "echo AUTO_OK_$rand" Enter
        if (Wait-Capture $ns "s:0.0" "(?m)^AUTO_OK_$rand") { Write-Pass "window 0 pwsh runs commands on OpenConsole" } else { Write-Fail "window 0 pwsh did not echo" }

        # pwsh, cmd and Git bash panes
        & $PSMUX -L $ns new-window -t s -n cmdw cmd.exe 2>&1 | Out-Null
        Start-Sleep -Seconds 2
        & $PSMUX -L $ns send-keys -t s:cmdw "echo CMD_OK_$rand" Enter
        if (Wait-Capture $ns "s:cmdw" "(?m)^CMD_OK_$rand") { Write-Pass "cmd.exe pane works" } else { Write-Fail "cmd.exe pane did not echo" }
        $bash = "C:\Program Files\Git\bin\bash.exe"
        if (Test-Path $bash) {
            & $PSMUX -L $ns new-window -t s -n bashw $bash --login -i 2>&1 | Out-Null
            Start-Sleep -Seconds 3
            & $PSMUX -L $ns send-keys -t s:bashw "echo BASH_OK_$rand" Enter
            if (Wait-Capture $ns "s:bashw" "(?m)^BASH_OK_$rand") { Write-Pass "Git bash pane works" } else { Write-Fail "Git bash pane did not echo" }
            # #1145 (Git bash loses the first key typed after a resize; the fix
            # is PR 1146, not on this base). Measured on both hosts so a loss
            # that OpenConsole adds would show; the bug itself is not judged.
            $lostA = Measure-BashResize $ns "s:bashw"
            $nsI = "chGB$rand"
            $lostI = -1
            if (Start-Sess $nsI $confEmpty) {
                & $PSMUX -L $nsI new-window -t s -n bashw $bash --login -i 2>&1 | Out-Null
                Start-Sleep -Seconds 3
                $lostI = Measure-BashResize $nsI "s:bashw"
                Stop-Ns $nsI
            }
            Write-Info "Git bash first key after a resize lost (#1145, PR 1146 pending): OpenConsole $lostA of 8, inbox $lostI of 8"
            if ($lostI -ge 0 -and $lostA -le $lostI + 2) { Write-Pass "OpenConsole loses no more first keys after a resize than inbox ($lostA vs $lostI of 8)" } else { Write-Fail "OpenConsole lost $lostA of 8 against inbox $lostI of 8" }
            & $PSMUX -L $ns send-keys -t s:bashw "stty size" Enter
            if (Wait-Capture $ns "s:bashw" "(?m)^\d+ 120\s*$" 8) { Write-Pass "Git bash sees the resized width (stty size ... 120)" } else { Write-Fail "Git bash stty size did not show 120 columns" }
        } else { Write-Skip "Git bash not installed" }

        # resize seen by pwsh
        & $PSMUX -L $ns resize-window -t s:0 -x 97 -y 33 2>&1 | Out-Null
        Start-Sleep -Milliseconds 500
        & $PSMUX -L $ns select-pane -t s:0.0 2>&1 | Out-Null
        & $PSMUX -L $ns send-keys -t s:0.0 "'W=' + [Console]::WindowWidth" Enter
        $pw = [int](Fmt $ns "s:0.0" '#{pane_width}')
        if (Wait-Capture $ns "s:0.0" "(?m)^W=$pw\s*$" 10) { Write-Pass "pwsh sees the resized pane width ($pw)" } else { Write-Fail "pwsh width does not match pane_width $pw" }

        # Ctrl+C in pwsh and cmd
        & $PSMUX -L $ns send-keys -t s:0.0 "Start-Sleep 300" Enter
        Start-Sleep -Seconds 1
        & $PSMUX -L $ns send-keys -t s:0.0 C-c
        Start-Sleep -Seconds 2
        & $PSMUX -L $ns send-keys -t s:0.0 "echo AFTERC_$rand" Enter
        if (Wait-Capture $ns "s:0.0" "(?m)^AFTERC_$rand" 10) { Write-Pass "Ctrl+C ends Start-Sleep in pwsh and the prompt takes the next command" } else { Write-Fail "pwsh did not come back after Ctrl+C" }
        & $PSMUX -L $ns send-keys -t s:cmdw "ping -t 127.0.0.1" Enter
        Start-Sleep -Seconds 2
        & $PSMUX -L $ns send-keys -t s:cmdw C-c
        if (Wait-Capture $ns "s:cmdw" "Control-C" 8) { Write-Pass "cmd.exe shows the interrupt (Control-C)" } else { Write-Fail "cmd.exe shows no Control-C" }
        Start-Sleep -Seconds 1
        & $PSMUX -L $ns send-keys -t s:cmdw "echo AFTERC2_$rand" Enter
        if (Wait-Capture $ns "s:cmdw" "(?m)^AFTERC2_$rand" 10) { Write-Pass "Ctrl+C ends ping -t in cmd.exe" } else { Write-Fail "cmd.exe did not come back after Ctrl+C" }

        # bracketed paste into PSReadLine
        & $PSMUX -L $ns set-buffer -b cht "echo PASTE_OK_$rand" 2>&1 | Out-Null
        & $PSMUX -L $ns paste-buffer -p -b cht -t s:0.0 2>&1 | Out-Null
        Start-Sleep -Milliseconds 300
        & $PSMUX -L $ns send-keys -t s:0.0 Enter
        if (Wait-Capture $ns "s:0.0" "(?m)^PASTE_OK_$rand" 10) { Write-Pass "paste-buffer -p (bracketed) runs in pwsh" } else { Write-Fail "bracketed paste did not run" }

        # clipboard: OSC 52 from the pane lands in a psmux buffer
        & $PSMUX -L $ns set -g set-clipboard on 2>&1 | Out-Null
        $b64 = [Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes("CLIP_$rand"))
        & $PSMUX -L $ns send-keys -t s:0.0 "[Console]::Write(`"``e]52;c;$b64``a`")" Enter
        $got = $false
        for ($i = 0; $i -lt 30 -and -not $got; $i++) {
            Start-Sleep -Milliseconds 200
            if ((& $PSMUX -L $ns show-buffer 2>&1 | Out-String) -match "CLIP_$rand") { $got = $true }
        }
        if ($got) { Write-Pass "OSC 52 from the pane reached the psmux buffer" } else { Write-Fail "OSC 52 did not reach a buffer" }
        $clip = try { Get-Clipboard -Raw -EA Stop } catch { "" }
        Write-Info "Windows clipboard now: [$clip]"

        # alt screen: less and nvim
        $less = "C:\Program Files\Git\usr\bin\less.exe"
        $txt = Join-Path $work "lines.txt"
        1..200 | ForEach-Object { "LESSLINE_$_" } | Set-Content $txt
        if (Test-Path $less) {
            & $PSMUX -L $ns new-window -t s -n lessw $less $txt 2>&1 | Out-Null
            if ((Wait-Capture $ns "s:lessw" "LESSLINE_1\b" 10) -and (Fmt $ns "s:lessw" '#{alternate_on}') -eq '1') { Write-Pass "less draws on the alternate screen" } else { Write-Fail "less: alternate_on $(Fmt $ns 's:lessw' '#{alternate_on}')" }
            & $PSMUX -L $ns send-keys -t s:lessw "G" 2>&1 | Out-Null
            if (Wait-Capture $ns "s:lessw" "LESSLINE_200\b" 10) { Write-Pass "less scrolls to the end (G)" } else { Write-Fail "less did not scroll" }
            & $PSMUX -L $ns send-keys -t s:lessw "q" 2>&1 | Out-Null
        } else { Write-Skip "less not installed" }
        $nvim = (Get-Command nvim -EA SilentlyContinue).Source
        if (-not $nvim -and (Test-Path "C:\Program Files\Neovim\bin\nvim.exe")) { $nvim = "C:\Program Files\Neovim\bin\nvim.exe" }
        if ($nvim) {
            & $PSMUX -L $ns new-window -t s -n vimw 2>&1 | Out-Null
            Start-Sleep -Seconds 2
            & $PSMUX -L $ns send-keys -t s:vimw "& '$nvim' --clean '$txt'" Enter
            if ((Wait-Capture $ns "s:vimw" "LESSLINE_1\b" 15) -and (Fmt $ns "s:vimw" '#{alternate_on}') -eq '1') { Write-Pass "nvim draws on the alternate screen" } else { Write-Fail "nvim: alternate_on $(Fmt $ns 's:vimw' '#{alternate_on}')" }
            & $PSMUX -L $ns send-keys -t s:vimw Escape ":q!" Enter
            $back = $false
            for ($i = 0; $i -lt 40 -and -not $back; $i++) { Start-Sleep -Milliseconds 250; if ((Fmt $ns "s:vimw" '#{alternate_on}') -eq '0') { $back = $true } }
            if ($back) { Write-Pass "nvim :q! leaves the alternate screen" } else { Write-Fail "still on the alternate screen after :q!" }
        } else { Write-Skip "nvim not installed" }
        Stop-Ns $ns
    } else { Write-Fail "auto session never came up" }

    # DA1 / DA2 answered byte exact (the host forwards the queries)
    $csc = "C:\Windows\Microsoft.NET\Framework64\v4.0.30319\csc.exe"
    $probe = Join-Path $work "query_probe_child.exe"
    & $csc /nologo /optimize /out:$probe (Join-Path $Tests "query_probe_child.cs") 2>&1 | Out-Null
    if (Test-Path $probe) {
        $log = Join-Path $work "da.txt"
        $ns = "chD$rand"
        if (Start-Sess $ns $confAuto @{} @("$probe $log 900")) {
            $deadline = (Get-Date).AddSeconds(60)
            while ((Get-Date) -lt $deadline -and -not (Test-Path $log)) { Start-Sleep -Milliseconds 300 }
            Start-Sleep -Milliseconds 500
            $out = if (Test-Path $log) { Get-Content $log -Raw } else { "" }
            foreach ($c in @(@{ n = 'DA1'; w = '1b 5b 3f 31 3b 32 3b 34 63' }, @{ n = 'DA2'; w = '1b 5b 3e 38 34 3b 30 3b 30 63' })) {
                $m = [regex]::Match($out, "(?m)^$($c.n) .*hex=\[([^\]]*)\]")
                if ($m.Success -and $m.Groups[1].Value -eq $c.w) { Write-Pass "$($c.n) answered byte exact under auto" } else { Write-Fail "$($c.n) answer [$($m.Groups[1].Value)] expected [$($c.w)]" }
            }
            Stop-Ns $ns
        } else { Write-Fail "DA probe session never came up" }
    } else { Write-Skip "could not compile query_probe_child.cs" }
}

# ── 3. refusals fall back to inbox and say why ───────────────────────────────

Write-Host "`n[3] refused pairs fall back to inbox with a reason" -ForegroundColor Yellow
function Test-Refused([string]$label, [string]$conf, [hashtable]$envs, [string]$want) {
    $ns = "chR$(Get-Random -Maximum 99999)"
    if (-not (Start-Sess $ns $conf $envs)) { Write-Fail "$label : session never came up"; return }
    $h = Fmt $ns "s" '#{conpty_host}'
    $r = Fmt $ns "s" '#{conpty_host_reason}'
    $hosts = Get-Hosts $ns "s"
    $onInbox = ($hosts.Count -ge 1 -and @($hosts | Where-Object Name -ne 'conhost.exe').Count -eq 0)
    if ($h -eq 'inbox' -and $onInbox -and $r -like $want) { Write-Pass "$label : inbox, reason [$r]" } else { Write-Fail "$label : host [$h] inbox panes $onInbox reason [$r] (want $want)" }
    & $PSMUX -L $ns send-keys -t s "echo FB_OK_$rand" Enter
    if (-not (Wait-Capture $ns "s" "(?m)^FB_OK_$rand")) { Write-Fail "$label : the fallback pane does not work" }
    Stop-Ns $ns
}

$emptyRoot = Join-Path $work "noapps"
New-Item -ItemType Directory -Force $emptyRoot | Out-Null
Test-Refused "auto with no pair installed" $confAuto @{ LOCALAPPDATA = $emptyRoot; ProgramFiles = $emptyRoot; 'ProgramFiles(x86)' = $emptyRoot } 'auto found no conpty.dll + OpenConsole.exe pair; using inbox'
if ($expect) {
    Test-Refused "auto with every pair too old (floor raised to 1.99)" $confAuto @{ PSMUX_TEST_CONPTY_HOST_MIN_VERSION = '1.99' } 'auto refused *older than 1.99*using inbox'

    $tam = Join-Path $work "tampered"
    New-Item -ItemType Directory -Force $tam | Out-Null
    Copy-Item (Join-Path $expect 'conpty.dll'), (Join-Path $expect 'OpenConsole.exe') $tam
    $bytes = [IO.File]::ReadAllBytes((Join-Path $tam 'conpty.dll'))
    $bytes[0x1100] = $bytes[0x1100] -bxor 0xFF
    [IO.File]::WriteAllBytes((Join-Path $tam 'conpty.dll'), $bytes)
    Test-Refused "a pair whose conpty.dll was modified" (New-Conf "set -s conpty-host `"$tam`"") @{} '*conpty.dll signature: hash mismatch*using inbox'

    # An unsigned conpty.dll with a 1.25 version resource.
    $uns = Join-Path $work "unsigned"
    New-Item -ItemType Directory -Force $uns | Out-Null
    $src = Join-Path $work "fake.cs"
    Set-Content $src '[assembly: System.Reflection.AssemblyFileVersion("1.25.0.0")] public class Fake {}'
    & "C:\Windows\Microsoft.NET\Framework64\v4.0.30319\csc.exe" /nologo /target:library "/out:$(Join-Path $uns 'conpty.dll')" $src 2>&1 | Out-Null
    Copy-Item (Join-Path $expect 'OpenConsole.exe') $uns
    Test-Refused "an unsigned conpty.dll" (New-Conf "set -s conpty-host `"$uns`"") @{} '*conpty.dll signature: not signed*using inbox'

    # A trusted chain whose leaf says "Microsoft Corporation" but whose root
    # is not Microsoft's. Needs a machine root store we may write (the VM).
    if ($env:PSMUX_TEST_SANDBOX -eq '1') {
        $fakeMs = Join-Path $work "fakems"
        New-Item -ItemType Directory -Force $fakeMs | Out-Null
        Copy-Item (Join-Path $uns 'conpty.dll') $fakeMs
        Copy-Item (Join-Path $expect 'OpenConsole.exe') $fakeMs
        $cert = $null
        try {
            $cert = New-SelfSignedCertificate -Type CodeSigningCert -Subject "CN=Microsoft Corporation" -CertStoreLocation Cert:\CurrentUser\My -NotAfter (Get-Date).AddDays(2)
            $rootStore = New-Object System.Security.Cryptography.X509Certificates.X509Store('Root', 'LocalMachine')
            $rootStore.Open('ReadWrite'); $rootStore.Add($cert); $rootStore.Close()
            $pubStore = New-Object System.Security.Cryptography.X509Certificates.X509Store('TrustedPublisher', 'LocalMachine')
            $pubStore.Open('ReadWrite'); $pubStore.Add($cert); $pubStore.Close()
            $sig = Set-AuthenticodeSignature -FilePath (Join-Path $fakeMs 'conpty.dll') -Certificate $cert -HashAlgorithm SHA256
            Write-Info "self signed 'Microsoft Corporation' signature: $($sig.Status)"
            if ($sig.Status -eq 'Valid') {
                Test-Refused "a trusted 'Microsoft Corporation' signature from a non Microsoft root" (New-Conf "set -s conpty-host `"$fakeMs`"") @{} '*conpty.dll signature: the certificate chain does not end in a Microsoft root*using inbox'
            } else { Write-Skip "could not make a trusted self signed signature ($($sig.Status))" }
        } finally {
            if ($cert) {
                foreach ($sn in 'Root', 'TrustedPublisher') {
                    $st = New-Object System.Security.Cryptography.X509Certificates.X509Store($sn, 'LocalMachine')
                    $st.Open('ReadWrite'); $st.Remove($cert); $st.Close()
                }
                Remove-Item "Cert:\CurrentUser\My\$($cert.Thumbprint)" -EA SilentlyContinue
            }
        }
    } else { Write-Skip "non Microsoft root case needs PSMUX_TEST_SANDBOX=1 (it adds a root certificate)" }

    # A relative folder and a folder that does not exist.
    Test-Refused "a relative folder" (New-Conf "set -s conpty-host relative\oc") @{} '*refused: not an absolute path; using inbox'
    Test-Refused "a folder that does not exist" (New-Conf "set -s conpty-host `"$(Join-Path $work 'nope')`"") @{} '*refused: conpty.dll missing; using inbox'

    # An explicit folder holding a good pair is used, and is locked while used.
    # Under LOCALAPPDATA: TEMP can be an 8.3 path, which would not compare
    # equal to the long ExecutablePath of the host process.
    $ownRoot = Join-Path $env:LOCALAPPDATA "psmux_conpty_host_own_$rand"
    $own = Join-Path $ownRoot "ownpair\oc"
    New-Item -ItemType Directory -Force $own | Out-Null
    Copy-Item (Join-Path $expect 'conpty.dll'), (Join-Path $expect 'OpenConsole.exe') $own
    $ns = "chF$rand"
    if (Start-Sess $ns (New-Conf "set -s conpty-host `"$own`"")) {
        Wait-Prompt $ns "s"
        $h = Fmt $ns "s" '#{conpty_host}|#{conpty_host_path}|#{conpty_host_reason}'
        $hosts = Get-Hosts $ns "s"
        $okHosts = @($hosts | Where-Object { $_.Name -eq 'OpenConsole.exe' -and (Norm $_.ExecutablePath) -eq (Join-Path $own 'OpenConsole.exe') }).Count -ge 1
        if ($h -like "openconsole|$own|conpty-host $own (OpenConsole 1.*)" -and $okHosts) { Write-Pass "an explicit folder is used: [$h]" } else { Write-Fail "explicit folder: [$h] hosts $(($hosts | ForEach-Object { Norm $_.ExecutablePath }) -join ',')" }
        $swap = $false
        try { [IO.File]::WriteAllText((Join-Path $own 'OpenConsole.exe'), 'evil'); $swap = $true } catch {}
        try { Rename-Item (Join-Path $own 'conpty.dll') 'x.dll' -EA Stop; $swap = $true } catch {}
        try { Rename-Item $own 'oc2' -EA Stop; $swap = $true } catch {}
        try { Rename-Item (Split-Path $own) 'ownpair2' -EA Stop; $swap = $true } catch {}
        if (-not $swap) { Write-Pass "while the server uses the pair, its files and folders cannot be written or renamed" } else { Write-Fail "the pair was changed under a running server" }
        & $PSMUX -L $ns split-window -t s 2>&1 | Out-Null
        Start-Sleep -Seconds 2
        $oc = @(Get-Hosts $ns "s" | Where-Object { (Norm $_.ExecutablePath) -eq (Join-Path $own 'OpenConsole.exe') }).Count
        if ($oc -ge 2) { Write-Pass "a later split still starts the held OpenConsole.exe ($oc hosts)" } else { Write-Fail "split hosts on the pair: $oc" }
        Stop-Ns $ns
        Start-Sleep -Seconds 1
        $freed = $false
        try { Rename-Item $own 'oc2' -EA Stop; $freed = $true; Rename-Item (Join-Path (Split-Path $own) 'oc2') 'oc' -EA SilentlyContinue } catch {}
        if ($freed) { Write-Pass "after kill-server the folder is free again" } else { Write-Fail "the folder is still locked after kill-server" }
    } else { Write-Fail "explicit folder session never came up" }

    # show-options and set -s behave like any other server option.
    $ns = "chS$rand"
    if (Start-Sess $ns $confAuto) {
        $all = (& $PSMUX -L $ns show -s 2>&1 | Out-String)
        if ($all -match '(?m)^conpty-host auto\s*$') { Write-Pass "show -s lists 'conpty-host auto'" } else { Write-Fail "show -s: $((($all -split "`n") | Select-String conpty) -join ' ')" }
        $one = (& $PSMUX -L $ns show -s conpty-host 2>&1 | Out-String).Trim()
        if ($one -eq 'conpty-host auto') { Write-Pass "show -s conpty-host = [$one]" } else { Write-Fail "show -s conpty-host = [$one]" }
        & $PSMUX -L $ns set -s conpty-host "C:\some dir" 2>&1 | Out-Null
        $sv = (& $PSMUX -L $ns show -sv conpty-host 2>&1 | Out-String).Trim()
        if ($sv -eq 'C:\some dir') { Write-Pass "set -s with a quoted path round trips: [$sv]" } else { Write-Fail "set -s path round trip: [$sv]" }
        & $PSMUX -L $ns set -su conpty-host 2>&1 | Out-Null
        $sv = (& $PSMUX -L $ns show -sv conpty-host 2>&1 | Out-String).Trim()
        if ($sv -eq 'inbox') { Write-Pass "set -su resets to the default inbox" } else { Write-Fail "after set -su: [$sv]" }
        # Asked for without -s, a server option answers like escape-time does.
        & $PSMUX -L $ns set -s conpty-host auto 2>&1 | Out-Null
        & $PSMUX -L $ns set -s escape-time 37 2>&1 | Out-Null
        foreach ($fl in '-g', '') {
            $fa = @($fl | Where-Object { $_ })
            $a = (& $PSMUX -L $ns show @fa conpty-host 2>&1 | Out-String).Trim()
            $b = (& $PSMUX -L $ns show @fa escape-time 2>&1 | Out-String).Trim()
            $sameShape = (($a -eq 'conpty-host auto') -eq ($b -eq 'escape-time 37'))
            if ($sameShape) { Write-Pass "show $fl answers conpty-host like escape-time: [$a] / [$b]" } else { Write-Fail "show $fl differs: [$a] vs [$b]" }
        }
        Stop-Ns $ns
    }

    # PSMUX_CONPTY_DIR wins over the option.
    $ns = "chE$rand"
    if (Start-Sess $ns (New-Conf "set -s conpty-host `"$tam`"") @{ PSMUX_CONPTY_DIR = $expect }) {
        $h = Fmt $ns "s" '#{conpty_host}|#{conpty_host_path}|#{conpty_host_reason}'
        if ($h -eq "openconsole|$expect|PSMUX_CONPTY_DIR=$expect chooses the host") { Write-Pass "PSMUX_CONPTY_DIR wins over conpty-host: [$h]" } else { Write-Fail "env + option: [$h]" }
        Stop-Ns $ns
    }
} else { Write-Skip "no pair: too old / tampered / unsigned / env cases need one" }

# ── 4. warm standby claim follows the config ─────────────────────────────────

Write-Host "`n[4] a claimed warm standby uses the host the config names now" -ForegroundColor Yellow
if ($expect) {
    $ns = "chW$rand"
    $conf = New-Conf "set -s conpty-host auto"
    if (Start-Sess $ns $conf @{} @() "first") {
        $deadline = (Get-Date).AddSeconds(20); $standby = $false
        while ((Get-Date) -lt $deadline -and -not $standby) {
            Start-Sleep -Milliseconds 500
            $standby = @(Get-ChildItem $env:PSMUX_DATA_DIR -Filter "${ns}____warm__.port" -EA SilentlyContinue).Count -gt 0
        }
        Write-Info "standby ready: $standby"
        Start-Sleep -Seconds 2
        $env:PSMUX_CONFIG_FILE = $conf
        & $PSMUX -L $ns new-session -d -s second 2>&1 | Out-Null
        Remove-Item Env:\PSMUX_CONFIG_FILE
        Start-Sleep -Seconds 2
        $h = Fmt $ns "second" '#{conpty_host}'
        $hosts = Get-Hosts $ns "second"
        if ($h -eq 'openconsole' -and $hosts.Count -ge 1 -and @($hosts | Where-Object Name -ne 'OpenConsole.exe').Count -eq 0) { Write-Pass "second session (claimed standby, same config) runs on OpenConsole" } else { Write-Fail "second session: [$h] hosts $(($hosts | ForEach-Object Name) -join ',')" }
        # Config now says inbox: the next claim must respawn onto conhost.
        Set-Content -Path $conf -Value "set -s conpty-host inbox" -Encoding ASCII
        $deadline = (Get-Date).AddSeconds(20); $standby = $false
        while ((Get-Date) -lt $deadline -and -not $standby) {
            Start-Sleep -Milliseconds 500
            $standby = @(Get-ChildItem $env:PSMUX_DATA_DIR -Filter "${ns}____warm__.port" -EA SilentlyContinue).Count -gt 0
        }
        Start-Sleep -Seconds 2
        $env:PSMUX_CONFIG_FILE = $conf
        & $PSMUX -L $ns new-session -d -s third 2>&1 | Out-Null
        Remove-Item Env:\PSMUX_CONFIG_FILE
        Start-Sleep -Seconds 3
        $h = Fmt $ns "third" '#{conpty_host}|#{conpty_host_reason}'
        $hosts = Get-Hosts $ns "third"
        if ($h -eq 'inbox|conpty-host is inbox' -and $hosts.Count -ge 1 -and @($hosts | Where-Object Name -ne 'conhost.exe').Count -eq 0) { Write-Pass "third session (config switched to inbox) runs on conhost" } else { Write-Fail "third session: [$h] hosts $(($hosts | ForEach-Object Name) -join ',')" }
        & $PSMUX -L $ns send-keys -t third "echo THIRD_OK_$rand" Enter
        if (Wait-Capture $ns "third" "(?m)^THIRD_OK_$rand") { Write-Pass "third session's pane works" } else { Write-Fail "third session's pane does not echo" }

        # A runtime change is stored but does not move a running server.
        & $PSMUX -L $ns set -s -t second conpty-host inbox 2>&1 | Out-Null
        $sv = (& $PSMUX -L $ns show -sv -t second conpty-host 2>&1 | Out-String).Trim()
        $h = Fmt $ns "second" '#{conpty_host}'
        if ($sv -eq 'inbox' -and $h -eq 'openconsole') { Write-Pass "runtime set -s conpty-host inbox is stored, the running server keeps OpenConsole (documented)" } else { Write-Fail "runtime set: show [$sv] host [$h]" }
        Stop-Ns $ns
    } else { Write-Fail "first session never came up" }
} else { Write-Skip "no pair" }

# ── cleanup ──────────────────────────────────────────────────────────────────
if ($ownRoot) { Remove-Item $ownRoot -Recurse -Force -EA SilentlyContinue }

foreach ($n in $script:Namespaces) { & $PSMUX -L $n kill-server 2>&1 | Out-Null }
if ($planted) { Remove-Item $planted -Recurse -Force -EA SilentlyContinue }
Remove-Item $work -Recurse -Force -EA SilentlyContinue
if ($ownData) { Start-Sleep -Milliseconds 500; Remove-Item $env:PSMUX_DATA_DIR -Recurse -Force -EA SilentlyContinue }

Write-Host "`n=== conpty-host: $($script:TestsPassed) passed, $($script:TestsFailed) failed, $($script:TestsSkipped) skipped ===" -ForegroundColor Cyan
exit $script:TestsFailed

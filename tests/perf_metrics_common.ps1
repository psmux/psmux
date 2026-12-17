# perf_metrics_common.ps1 - the pieces every perf gate needs, in one place.
#
# WHY THIS FILE EXISTS
# --------------------
# Four suites time psmux and every one of them wrote its own JSON with its own
# field names. A run recorded in one file could not be lined up against a run
# recorded in another, and none of the gate files recorded WHICH BUILD produced
# the number: two of the three gates default to the psmux on PATH, the third
# defaults to target\release, and the JSON said only "binary". Comparing a
# suspected regression against last week meant guessing.
#
# So every perf JSON now carries the same envelope:
#
#   schema        the envelope version, so a reader can tell old files apart
#   suite         the suite that wrote it
#   timestamp     round trip "o" format, local time with offset
#   binary        full path of the psmux under test
#   git_sha       short HEAD of the repository the binary was built in, found by
#                 walking up from the binary, or "installed" when the binary
#                 does not sit in a work tree (a cargo install copy does not)
#   machine       computer name
#   os / cpu / cpu_count / ram_gb
#   load          what else the machine was doing: percent of TOTAL cpu busy,
#                 sampled from \Processor(_Total)\% Processor Time, with every
#                 sample a suite took during the run summarised as n/min/p50/max
#
# WHY THE LOAD BLOCK EXISTS
# -------------------------
# The owner's machine routinely runs five or six agents building and testing at
# once, and a creation that is served by a warm spare in 17 ms on a quiet box
# takes 35 ms on a box at 60 percent, while the one creation in ten that has to
# wait out a cold pwsh start goes from 470 ms to 1780 ms. Measured here on
# 2026-09-22 with five other agents building:
#
#   quiet  (2026-09-21 18:41)  new-window  p50 25 ms  p90 110 ms  max  474 ms
#   loaded (2026-09-22 22:19)  new-window  p50 35 ms  p90 794 ms  max 1781 ms
#
# The p50 barely moves because it is the pool's own path. The tail is the
# machine. A JSON that does not say which of the two it was recorded cannot
# tell a regression from a busy afternoon, so the load goes in the envelope and
# a gate may consult it before it decides whether a tail is a failure.
#
# and the same shapes for numbers: Get-PerfStats returns n/min/p50/p90/p99/max/
# mean, and the resource helpers return working set, private bytes and CPU in
# one shape for the server and the client alike.
#
# MEMORY AND CPU
# --------------
# The server is found by its <ns>__<session>.pid anchor file, never by image
# name: a warm standby shares the image and the namespace but never the anchor,
# and the owner's machine routinely has a dozen psmux servers belonging to other
# sessions. The anchor holds "<pid>:<creationtime>" so a recycled PID is
# rejected. Clients are the processes running THIS binary with this namespace on
# their command line that are not the server.
#
# Nothing in this file kills anything. It only reads.
#
# Dot source it:  . "$PSScriptRoot\perf_metrics_common.ps1"

# 3 added the `load` block to the envelope. Everything schema 2 carried is still
# carried under the same names, so a schema 2 file and a schema 3 file line up
# field for field and perf_summary.ps1 reads both.
#
# 4 added, all additive: peak_ws_mb, user_cpu_ms and kernel_cpu_ms on every
# process sample, psmux_total_peak_ws_mb on every memory summary, and
# suite_elapsed_s in the envelope (how long the suite process had been running
# when it wrote the file, so the cost of a perf run is itself on record).
$script:PerfSchema = 4

# ── percentiles ───────────────────────────────────────────────────────────
# Nearest rank on the sorted sample, which is the rule the keystroke gate
# already used, so numbers recorded before and after this helper landed stay
# comparable.
function Get-PerfPercentile {
    param([object[]]$Values, [double]$P)
    $v = @($Values | Where-Object { $null -ne $_ } | ForEach-Object { [double]$_ } | Sort-Object)
    if ($v.Count -eq 0) { return $null }
    $i = [Math]::Floor(($P / 100.0) * ($v.Count - 1))
    if ($i -lt 0) { $i = 0 }
    if ($i -gt $v.Count - 1) { $i = $v.Count - 1 }
    return [double]$v[[int]$i]
}

function Get-PerfStats {
    param([object[]]$Values, [int]$Round = 2)
    $v = @($Values | Where-Object { $null -ne $_ } | ForEach-Object { [double]$_ })
    if ($v.Count -eq 0) {
        return [ordered]@{ n = 0; min = $null; p50 = $null; p90 = $null; p99 = $null; max = $null; mean = $null }
    }
    $r = { param($x) if ($null -eq $x) { $null } else { [math]::Round([double]$x, $Round) } }
    return [ordered]@{
        n    = $v.Count
        min  = & $r (Get-PerfPercentile $v 0)
        p50  = & $r (Get-PerfPercentile $v 50)
        p90  = & $r (Get-PerfPercentile $v 90)
        p99  = & $r (Get-PerfPercentile $v 99)
        max  = & $r (Get-PerfPercentile $v 100)
        mean = & $r (($v | Measure-Object -Average).Average)
    }
}

# ── which build is this ───────────────────────────────────────────────────
# A binary inside a work tree gets that tree's short HEAD. A binary that is not
# (C:\Users\<user>\.cargo\bin\psmux.exe, an installer copy) is honestly labelled
# "installed" rather than being tagged with whatever the current directory's
# HEAD happens to be, which would be a lie in exactly the case that matters:
# comparing a fresh build against the installed one.
function Get-PerfGitSha {
    param([string]$Binary)
    if (-not $Binary) { return "unknown" }
    $dir = try { Split-Path -Parent (Resolve-Path -LiteralPath $Binary -ErrorAction Stop).Path } catch { return "unknown" }
    $probe = $dir
    for ($i = 0; $i -lt 8 -and $probe; $i++) {
        if (Test-Path (Join-Path $probe ".git")) {
            try {
                $sha = (& git -C $probe rev-parse --short HEAD 2>$null | Select-Object -First 1)
                if ($sha) { return $sha.Trim() }
            } catch { }
            return "unknown"
        }
        $parent = Split-Path -Parent $probe
        if ($parent -eq $probe) { break }
        $probe = $parent
    }
    return "installed"
}

# `psmux -V` answers with the tmux compatibility line first and its own build
# line second ("psmux 3.3.8 (<sha> <date>)"), and it is the second one that
# identifies the build, so it is preferred when present.
function Get-PerfBinaryVersion {
    param([string]$Binary)
    try {
        $lines = @(& $Binary -V 2>$null)
        $own = $lines | Where-Object { $_ -match '^psmux ' } | Select-Object -First 1
        if ($own) { return ([string]$own).Trim() }
        if ($lines.Count -gt 0) { return ([string]$lines[0]).Trim() }
    } catch { }
    return ""
}

# ── what else the machine was doing ───────────────────────────────────────
# One sample of \Processor(_Total)\% Processor Time, which is the percentage of
# TOTAL cpu across every core, so 60 on a 32 core box means about 19 cores busy.
#
# Get-Counter is used first because it is the number Task Manager shows. It is
# not always available: counter names are localised, the performance counter
# service can be disabled, and a remote-free machine with a corrupt registry
# answers nothing. The CIM class is the fallback, and $null is the honest answer
# when neither works - a gate must never fail because it could not read a
# counter, it must only lose the ability to explain a slow tail.
function Get-PerfMachineLoad {
    param([int]$SampleMs = 1000)
    $pct = $null
    # Per process CPU over the same second the counter samples, so a loaded
    # sample can say WHO loaded it.  Sweep 2026-10-02 failed five perf gates on
    # a box where 48 orphaned pstop.exe each burned half a core, and the gates
    # only said "load 100%".
    $cpuBefore = @{}
    $swTop = [System.Diagnostics.Stopwatch]::StartNew()
    try { foreach ($p in Get-Process -ErrorAction SilentlyContinue) { try { $cpuBefore[$p.Id] = $p.TotalProcessorTime.TotalMilliseconds } catch { } } } catch { }
    try {
        $s = Get-Counter '\Processor(_Total)\% Processor Time' -SampleInterval 1 -MaxSamples 1 -ErrorAction Stop
        $pct = [math]::Round([double]($s.CounterSamples | Select-Object -First 1 -ExpandProperty CookedValue), 1)
    } catch {
        try {
            $c = Get-CimInstance Win32_PerfFormattedData_PerfOS_Processor -Filter "Name='_Total'" -ErrorAction Stop
            if ($c) { $pct = [math]::Round([double]$c.PercentProcessorTime, 1) }
        } catch { }
    }
    if ($null -ne $pct) {
        if ($pct -lt 0) { $pct = 0.0 }
        if ($pct -gt 100) { $pct = 100.0 }
    }
    $procs = 0
    $top = ""
    try {
        $after = @(Get-Process -ErrorAction SilentlyContinue)
        $procs = $after.Count
        if ($null -ne $pct -and $pct -ge 5) {
            $wallMs = [math]::Max(1.0, $swTop.Elapsed.TotalMilliseconds)
            $cores = [Environment]::ProcessorCount
            $rows = foreach ($p in $after) {
                if (-not $cpuBefore.ContainsKey($p.Id)) { continue }
                $d = 0.0
                try { $d = $p.TotalProcessorTime.TotalMilliseconds - $cpuBefore[$p.Id] } catch { continue }
                if ($d -le 0) { continue }
                [pscustomobject]@{ Id = $p.Id; Name = $p.ProcessName; Pct = $d * 100.0 / ($wallMs * $cores) }
            }
            $best = @($rows | Sort-Object Pct -Descending | Select-Object -First 5)
            if ($best.Count) {
                $parents = @{}
                try {
                    $ids = ($best | ForEach-Object { "ProcessId=$($_.Id)" }) -join ' OR '
                    foreach ($c in Get-CimInstance Win32_Process -Filter $ids -ErrorAction Stop) { $parents[[int]$c.ProcessId] = [int]$c.ParentProcessId }
                } catch { }
                $top = ($best | ForEach-Object {
                    $pp = if ($parents.ContainsKey($_.Id)) { " ppid " + $parents[$_.Id] } else { "" }
                    "{0}:{1}{2} {3:N1}% ({4:N2} cores)" -f $_.Name, $_.Id, $pp, $_.Pct, ($_.Pct * $cores / 100.0)
                }) -join ", "
            }
        }
    } catch { }
    return [ordered]@{
        at          = (Get-Date).ToString("o")
        cpu_pct     = $pct
        process_cnt = $procs
        # Empty when the box was under 5 percent; otherwise the five busiest
        # processes over the sampled second, in percent of TOTAL cpu.
        top_cpu     = $top
    }
}

# One line naming the busiest processes of the most loaded sample, for a
# gate's "machine load" line.  Empty when no sample reached 5 percent.
function Get-PerfLoadTopText {
    $worst = $script:PerfLoadSamples | Where-Object { $null -ne $_.cpu_pct } | Sort-Object { $_.cpu_pct } -Descending | Select-Object -First 1
    if (-not $worst -or -not $worst.top_cpu) { return "" }
    return ("  top cpu at the {0}% sample: {1}" -f $worst.cpu_pct, $worst.top_cpu)
}

# Samples accumulate for the life of the suite process. A gate calls
# Add-PerfLoadSample at the points it cares about (before a cell, after a cell)
# and the summary rides into the envelope automatically.
$script:PerfLoadSamples = New-Object System.Collections.Generic.List[object]

function Add-PerfLoadSample {
    param([string]$Label = "")
    $s = Get-PerfMachineLoad
    $s["label"] = $Label
    $script:PerfLoadSamples.Add($s) | Out-Null
    return $s
}

function Get-PerfLoadSummary {
    $vals = @($script:PerfLoadSamples | ForEach-Object { $_.cpu_pct } | Where-Object { $null -ne $_ })
    $st = Get-PerfStats $vals 1
    return [ordered]@{
        n       = $st.n
        min_pct = $st.min
        p50_pct = $st.p50
        max_pct = $st.max
        # .ToArray(), not @(...). Wrapping a List[object] of ordered dictionaries
        # in @() and then putting it in an [ordered] literal throws "Argument
        # types do not match" in pwsh 7.6, and the throw happens while building
        # the envelope, which would take every perf JSON with it.
        samples = $script:PerfLoadSamples.ToArray()
    }
}

# The one question a gate asks of the load: was this machine quiet enough that a
# slow tail can only have been the product? Defaults to 25 percent of total cpu,
# which on the owner's 32 core box is eight cores busy: comfortably above an
# idle desktop and comfortably below one sibling cargo build.
#
# $null (the counter could not be read) is treated as NOT quiet. A gate that
# cannot see the machine must not pretend the machine was idle.
function Test-PerfMachineQuiet {
    param([double]$MaxPct = 25.0)
    $vals = @($script:PerfLoadSamples | ForEach-Object { $_.cpu_pct } | Where-Object { $null -ne $_ })
    if ($vals.Count -eq 0) { return $false }
    if ($vals.Count -ne $script:PerfLoadSamples.Count) { return $false }
    return ((Get-PerfPercentile $vals 50) -le $MaxPct)
}

# ── the envelope every perf JSON carries ──────────────────────────────────
# The full build with its update revision ("26200.7462"): OSVersion stops at
# the build, and the inbox conhost under every psmux pane changes with the UBR.
function Get-PerfOsBuild {
    try {
        $cv = Get-ItemProperty 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion' -ErrorAction Stop
        return ("{0}.{1}" -f $cv.CurrentBuild, $cv.UBR)
    } catch { return [string][Environment]::OSVersion.Version.Build }
}

# The machine a JSON was written on, whichever shape the file has: the shared
# envelope keeps the computer name in `machine`, test_perf_vs_terminals keeps a
# block there with the name under `machine.name`. Readers (perf_summary,
# perf_compare) use it so a VM's numbers are never trended against the host's.
function Get-PerfJsonMachine {
    param($Json)
    if ($null -eq $Json) { return "" }
    $m = $Json.PSObject.Properties['machine']
    if ($null -eq $m -or $null -eq $m.Value) { return "" }
    if ($m.Value -is [string]) { return $m.Value }
    $n = $m.Value.PSObject.Properties['name']
    if ($n -and $n.Value) { return [string]$n.Value }
    return ""
}

function Get-PerfEnvelope {
    param([string]$Suite, [string]$Binary)
    $cpu = ""
    try { $cpu = (Get-CimInstance Win32_Processor -ErrorAction SilentlyContinue | Select-Object -First 1 -ExpandProperty Name) } catch { }
    $ram = 0
    try { $ram = [math]::Round((Get-CimInstance Win32_ComputerSystem -ErrorAction SilentlyContinue).TotalPhysicalMemory / 1GB, 1) } catch { }
    # A suite that never called Add-PerfLoadSample still gets one reading, taken
    # here, so no perf JSON can be written without saying what the machine was
    # doing. It costs one second, once, at the end of a run.
    if ($script:PerfLoadSamples.Count -eq 0) { Add-PerfLoadSample "at_write" | Out-Null }
    $elapsed = $null
    try { $elapsed = [math]::Round(((Get-Date) - (Get-Process -Id $PID).StartTime).TotalSeconds, 1) } catch { }
    return [ordered]@{
        schema    = $script:PerfSchema
        suite     = $Suite
        timestamp = (Get-Date).ToString("o")
        binary    = $Binary
        git_sha   = (Get-PerfGitSha $Binary)
        version   = (Get-PerfBinaryVersion $Binary)
        machine   = $env:COMPUTERNAME
        os        = [System.Environment]::OSVersion.VersionString
        os_build  = (Get-PerfOsBuild)
        cpu       = ($cpu -replace '\s+$', '')
        cpu_count = [Environment]::ProcessorCount
        ram_gb    = $ram
        load      = (Get-PerfLoadSummary)
        suite_elapsed_s = $elapsed
    }
}

# ── every psmux process a run started: CPU seconds and peak working set ──
#
# The resource blocks above sample one session's server and client at chosen
# moments. The owner also wants every perf JSON to say what the WHOLE run cost
# in psmux processes: servers (warm standbys included), attached clients and
# the one shot CLI processes that live long enough to be seen. A suite calls
# Add-PerfPsmuxUsage at the points where its processes are still alive (before
# every kill-server, after every cell); each call reads every process running
# this exact binary whose command line names one of the suite's namespaces,
# and remembers per process (pid plus start time, so a recycled pid is a new
# entry) the highest CPU time and the peak working set it has seen. CPU time
# only grows and PeakWorkingSet64 is the process's own high water mark, so a
# sample taken just before teardown carries the whole life of the process.
#
# Write-PerfMetrics adds the summary as `psmux_usage` to every JSON written
# after at least one call. Nothing here kills anything.
$script:PerfPsmuxUsage = @{}
$script:PerfPsmuxUsageCalls = 0

function Add-PerfPsmuxUsage {
    param([string]$Binary, [string]$NsPattern = "", [string]$Label = "")
    if (-not $Binary) { return }
    $script:PerfPsmuxUsageCalls++
    $want = $Binary
    try { $want = [IO.Path]::GetFullPath($Binary) } catch { }
    $name = [IO.Path]::GetFileNameWithoutExtension($Binary)
    $procs = @(Get-Process -Name $name -ErrorAction SilentlyContinue)
    foreach ($p in $procs) {
        $path = $null
        try { $path = $p.Path } catch { }
        if (-not $path -or $path -ine $want) { continue }
        $start = 0
        try { $start = $p.StartTime.Ticks } catch { }
        $key = "$($p.Id):$start"
        $e = $script:PerfPsmuxUsage[$key]
        if ($null -eq $e) {
            $cl = ""
            try { $cl = [string](Get-CimInstance Win32_Process -Filter "ProcessId=$($p.Id)" -ErrorAction Stop).CommandLine } catch { }
            # Not ours: remembered as skipped so its command line is read once.
            if ($NsPattern -and $cl -notmatch ("(?i)-L\s+(" + $NsPattern + ")(\s|$)")) { $script:PerfPsmuxUsage[$key] = $false; continue }
            $role = if ($cl -match '(?i)(^|\s)server(\s|$)') { if ($cl -match '__warm__') { "standby" } else { "server" } } else { "client" }
            $e = @{ pid = $p.Id; role = $role; cpu_ms = 0.0; peak_ws_mb = 0.0; first_label = $Label }
            $script:PerfPsmuxUsage[$key] = $e
        }
        if ($e -eq $false) { continue }
        try { $c = $p.TotalProcessorTime.TotalMilliseconds; if ($c -gt $e.cpu_ms) { $e.cpu_ms = $c } } catch { }
        try { $w = $p.PeakWorkingSet64 / 1MB; if ($w -gt $e.peak_ws_mb) { $e.peak_ws_mb = $w } } catch { }
    }
}

function Get-PerfPsmuxUsageSummary {
    $rows = @($script:PerfPsmuxUsage.Values | Where-Object { $_ -is [hashtable] })
    $byRole = [ordered]@{}
    foreach ($r in @("server", "standby", "client")) {
        $x = @($rows | Where-Object { $_.role -eq $r })
        $byRole[$r] = [ordered]@{
            processes      = $x.Count
            cpu_s          = [math]::Round((($x | Measure-Object -Property cpu_ms -Sum).Sum) / 1000.0, 3)
            peak_ws_mb_max = [math]::Round([double](($x | Measure-Object -Property peak_ws_mb -Maximum).Maximum), 2)
        }
    }
    return [ordered]@{
        samples        = $script:PerfPsmuxUsageCalls
        processes      = $rows.Count
        # Total CPU time of every psmux process seen, user plus kernel, seconds.
        cpu_s          = [math]::Round((($rows | Measure-Object -Property cpu_ms -Sum).Sum) / 1000.0, 3)
        # The largest working set any one psmux process reached.
        peak_ws_mb_max = [math]::Round([double](($rows | Measure-Object -Property peak_ws_mb -Maximum).Maximum), 2)
        # Sum of every process's own peak: an upper bound on psmux memory at once.
        peak_ws_mb_sum = [math]::Round([double](($rows | Measure-Object -Property peak_ws_mb -Sum).Sum), 2)
        by_role        = $byRole
    }
}

function Get-PerfMetricsDir {
    param([string]$MetricsDir = "")
    # PSMUX_METRICS_DIR sends an A/B or bisect run (old builds, forced options)
    # somewhere else, so it never lands in the trend tests\perf_summary.ps1 reads.
    if (-not $MetricsDir -and $env:PSMUX_METRICS_DIR) { $MetricsDir = $env:PSMUX_METRICS_DIR }
    if (-not $MetricsDir) { $MetricsDir = Join-Path $env:USERPROFILE ".psmux-test-data\metrics" }
    if (-not (Test-Path $MetricsDir)) { New-Item -ItemType Directory -Force -Path $MetricsDir | Out-Null }
    return $MetricsDir
}

# Envelope + payload, written OUTSIDE the repo. Returns the path, or $null if
# the write failed; a perf suite must never die because a disk was full.
function Write-PerfMetrics {
    param(
        [string]$Suite,
        [string]$Binary,
        [System.Collections.IDictionary]$Data,
        [string]$FileStem = "",
        [string]$MetricsDir = "",
        [string]$Stamp = "",
        [int]$Depth = 8
    )
    try {
        $dir = Get-PerfMetricsDir $MetricsDir
        if (-not $FileStem) { $FileStem = $Suite }
        if (-not $Stamp) { $Stamp = Get-Date -Format "yyyyMMdd-HHmmss" }
        $payload = Get-PerfEnvelope $Suite $Binary
        # get_Keys(), not .Keys: on a dictionary that HAS a "keys" entry,
        # .Keys returns that entry and the copy loop walks the wrong thing.
        foreach ($k in @($Data.get_Keys())) { $payload[$k] = $Data[$k] }
        if ($script:PerfPsmuxUsageCalls -gt 0 -and -not $payload.Contains("psmux_usage")) {
            $payload["psmux_usage"] = Get-PerfPsmuxUsageSummary
        }
        $path = Join-Path $dir "$FileStem-$Stamp.json"
        ($payload | ConvertTo-Json -Depth $Depth) | Set-Content -LiteralPath $path -Encoding UTF8
        return $path
    } catch {
        Write-Host "[WARN] could not write the metrics JSON: $_" -ForegroundColor Yellow
        return $null
    }
}

# ── may this run open Windows Terminal windows and tabs? ────────────────
# On 2026-12-02 at 03:54 the owner's Windows Terminal died with an access
# violation in TerminalApp.dll while test_perf_vs_terminals.ps1 was opening
# and closing tabs and splits (wt -w <name> nt / sp) in a named window of it.
# One WindowsTerminal.exe hosts every WT window on the desktop, so the crash
# took down every shell on the machine, the one running the tests included.
# The WT legs therefore run only where a crash costs nothing: a disposable
# machine (PSMUX_TEST_SANDBOX=1, which the farm VMs and the Docker image set),
# or when the person running the suite opts in with PSMUX_PERF_ALLOW_HOST_WT=1.
# Returns "" when allowed, otherwise the reason to print on the SKIP line.
function Get-PerfWtSkipReason {
    if ($env:PSMUX_TEST_SANDBOX -eq "1" -or $env:PSMUX_PERF_ALLOW_HOST_WT -eq "1") { return "" }
    return "Windows Terminal legs skipped: they open and close WT tabs and splits, and a WT crash takes down every WT window on this machine, including the one running the tests. Set PSMUX_TEST_SANDBOX=1 (disposable VM or container) or PSMUX_PERF_ALLOW_HOST_WT=1 to run them."
}

# ── a console client in a console window of its own ──────────────────────
# With Windows 11's default terminal set to "let Windows decide" or to Windows
# Terminal, Start-Process of a console program does not get a conhost window:
# the console is handed to Windows Terminal and opens as a TAB in whichever WT
# window is running, on the owner's machine the one hosting the agent that runs
# the suite. The measurement then depends on that setting (a WT pseudoconsole
# in one place, a classic conhost window in another) and every launch churns
# tabs in a WT the run does not own.
#
# conhost.exe started explicitly with a command line is never handed off. So a
# visible client goes through it, and the returned object is the CLIENT's
# process (what keylat attaches to and what the suite closes), with the console
# host's pid added as ConsoleHostId. Closing the client closes its window: an
# explicitly started conhost exits with the program it was started for.
#
# The client is found by its file name among the children of that conhost, not
# by its path: for a pwsh from the Microsoft Store, Get-Command gives the alias
# under %LOCALAPPDATA%\Microsoft\WindowsApps, and the process runs from
# C:\Program Files\WindowsApps.
#
# PSMUX_PERF_CONSOLE=default turns this off and launches the old way, for a run
# that wants to measure whatever the machine's default terminal is.
function Start-PerfConsoleProcess {
    param([string]$FilePath, [string[]]$ArgumentList = @(), [int]$TimeoutMs = 10000)
    $exe = $FilePath
    try { $c = Get-Command $FilePath -CommandType Application -ErrorAction Stop | Select-Object -First 1; $exe = $c.Source } catch { }
    $conhost = Join-Path $env:SystemRoot "System32\conhost.exe"
    if ($env:PSMUX_PERF_CONSOLE -eq "default" -or -not (Test-Path $conhost)) {
        if ($ArgumentList.Count -gt 0) { return (Start-Process -FilePath $exe -ArgumentList $ArgumentList -PassThru) }
        return (Start-Process -FilePath $exe -PassThru)
    }
    $quote = { param($a) if ($a -eq "" -or $a -match '[\s"]') { '"' + ($a -replace '"', '\"') + '"' } else { $a } }
    $line = (@($exe) + $ArgumentList | ForEach-Object { & $quote ([string]$_) }) -join " "
    $leaf = Split-Path -Leaf $exe
    $h = Start-Process -FilePath $conhost -ArgumentList $line -PassThru
    $sw = [Diagnostics.Stopwatch]::StartNew()
    while ($sw.ElapsedMilliseconds -lt $TimeoutMs) {
        $kid = Get-CimInstance Win32_Process -Filter "ParentProcessId=$($h.Id)" -ErrorAction SilentlyContinue |
            Where-Object { $_.Name -ieq $leaf } | Select-Object -First 1
        if ($kid) {
            $p = Get-Process -Id ([int]$kid.ProcessId) -ErrorAction SilentlyContinue
            if ($p) {
                $p | Add-Member -NotePropertyName ConsoleHostId -NotePropertyValue $h.Id -Force
                return $p
            }
        }
        if ($h.HasExited) { break }
        Start-Sleep -Milliseconds 5
    }
    # The client never appeared under the console host; do not leave the window.
    if (-not $h.HasExited) { try { Stop-Process -Id $h.Id -Force -ErrorAction SilentlyContinue } catch { } }
    throw "conhost.exe did not start $exe within $TimeoutMs ms"
}

# ── finding the processes of one session ──────────────────────────────────
function Get-PerfDataDir {
    if ($env:PSMUX_DATA_DIR) { return $env:PSMUX_DATA_DIR.TrimEnd('\', '/') }
    return "$env:USERPROFILE\.psmux"
}

# The server for one session, from its <ns>__<session>.pid anchor. Never by
# image name: a warm standby shares the image and the namespace but never this
# file.
function Get-PerfServerPid {
    param([string]$Ns, [string]$Session, [string]$DataDir = "")
    if (-not $DataDir) { $DataDir = Get-PerfDataDir }
    # No namespace is the default socket, whose anchor carries no prefix.
    $f = if ($Ns) { Join-Path $DataDir "${Ns}__$Session.pid" } else { Join-Path $DataDir "$Session.pid" }
    if (-not (Test-Path $f)) { return 0 }
    $txt = ""
    try { $txt = (Get-Content -LiteralPath $f -Raw).Trim() } catch { return 0 }
    $first = ($txt -split ':')[0]
    $out = 0
    if (-not [int]::TryParse($first, [ref]$out)) { return 0 }
    if (-not (Get-Process -Id $out -ErrorAction SilentlyContinue)) { return 0 }
    return $out
}

# Every process running THIS binary with this namespace on its command line.
# ExecutablePath is matched exactly, so a differently built psmux belonging to
# another agent or to the user's own session is never sampled.
function Get-PerfNamespacePids {
    param([string]$Binary, [string]$Ns)
    $name = [IO.Path]::GetFileName($Binary)
    $out = @()
    try {
        $out = @(Get-CimInstance Win32_Process -Filter "Name='$name'" -ErrorAction SilentlyContinue |
            Where-Object { $_.ExecutablePath -eq $Binary -and $_.CommandLine -and $_.CommandLine -match ("(?i)-L\s+" + [regex]::Escape($Ns) + "(\s|$)") } |
            Select-Object -ExpandProperty ProcessId)
    } catch { }
    return @($out | ForEach-Object { [int]$_ })
}

# The attached client of one session: this binary, this namespace, not the
# server. There is normally exactly one; the first is taken when a suite has
# attached more than once.
function Get-PerfClientPid {
    param([string]$Binary, [string]$Ns, [int]$ServerPid = 0)
    foreach ($p in (Get-PerfNamespacePids -Binary $Binary -Ns $Ns)) {
        if ($p -ne $ServerPid) { return $p }
    }
    return 0
}

# ── one sample of one process ─────────────────────────────────────────────
function Get-PerfProcSample {
    param([int]$ProcId, [string]$Role)
    if ($ProcId -le 0) { return $null }
    $p = Get-Process -Id $ProcId -ErrorAction SilentlyContinue
    if (-not $p) { return $null }
    $cpu = 0.0; $usr = $null; $krn = $null
    try { $cpu = $p.TotalProcessorTime.TotalMilliseconds } catch { }
    try { $usr = [math]::Round($p.UserProcessorTime.TotalMilliseconds, 1) } catch { }
    try { $krn = [math]::Round($p.PrivilegedProcessorTime.TotalMilliseconds, 1) } catch { }
    $peak = $null
    try { $peak = [math]::Round($p.PeakWorkingSet64 / 1MB, 2) } catch { }
    return [pscustomobject]@{
        role       = $Role
        pid        = $ProcId
        name       = $p.ProcessName
        ws_mb      = [math]::Round($p.WorkingSet64 / 1MB, 2)
        # The most this process has ever held resident since it started. A
        # spike while a pane floods output, or while the pool fills, is gone
        # from ws_mb by the time the sample is taken and stays here.
        peak_ws_mb = $peak
        private_mb = [math]::Round($p.PrivateMemorySize64 / 1MB, 2)
        cpu_ms     = [math]::Round($cpu, 1)
        # cpu_ms split into user and kernel time. Kernel time is pipe, socket
        # and console I/O; a jump there with flat user time points at the I/O
        # path rather than at parsing or rendering.
        user_cpu_ms   = $usr
        kernel_cpu_ms = $krn
        threads    = $p.Threads.Count
        # Kernel handles held. A leak of pipes, events or process handles per
        # pane shows here long before it shows in memory.
        handles    = $p.HandleCount
    }
}

# $Roles is role name -> pid. Returns role -> sample, missing roles dropped.
function Get-PerfResourceSnapshot {
    param([System.Collections.IDictionary]$Roles)
    $o = [ordered]@{}
    foreach ($r in @($Roles.Keys)) {
        $s = Get-PerfProcSample ([int]$Roles[$r]) $r
        if ($s) { $o[$r] = $s }
    }
    return $o
}

# CPU consumed between two snapshots of the same roles. $Div turns raw ms into
# the reported unit and $Mul scales it: (elapsed ms, 100) gives percent of one
# core, (key count, 100) gives ms of CPU per 100 keystrokes. A role whose PID
# changed between the two snapshots is dropped: that is not a delta.
function Get-PerfCpuDelta {
    param($A, $B, [double]$Div, [double]$Mul = 1.0)
    $o = [ordered]@{}
    if (-not $A -or -not $B -or $Div -le 0) { return $o }
    foreach ($r in @($A.Keys)) {
        if (-not $B.Contains($r)) { continue }
        if ($A[$r].pid -ne $B[$r].pid) { continue }
        $d = [double]($B[$r].cpu_ms - $A[$r].cpu_ms)
        if ($d -lt 0) { $d = 0 }
        $o[$r] = [math]::Round(($d / $Div) * $Mul, 2)
    }
    return $o
}

# Sit still for $Seconds with nothing driving the session and report each role's
# CPU as a percentage of ONE core. This is the busy polling detector: a 1 ms
# sleep loop that Windows rounds to a 15.6 ms timer tick is invisible in every
# latency number and obvious here. Resolution is one scheduler tick (15.6 ms)
# over the window, ie 0.52 percent of a core for a 3 s window.
function Measure-PerfIdleCpu {
    param([System.Collections.IDictionary]$Roles, [int]$Seconds = 3)
    $a = Get-PerfResourceSnapshot $Roles
    $sw = [Diagnostics.Stopwatch]::StartNew()
    Start-Sleep -Milliseconds ($Seconds * 1000)
    $sw.Stop()
    $b = Get-PerfResourceSnapshot $Roles
    return [ordered]@{
        window_ms      = [math]::Round($sw.Elapsed.TotalMilliseconds, 0)
        pct_of_one_core = (Get-PerfCpuDelta $a $b ([double]$sw.Elapsed.TotalMilliseconds) 100.0)
    }
}

# One scenario's resource cost in one shape. Start-PerfScenario snapshots the
# roles and starts a clock; Complete-PerfScenario snapshots again and returns
# memory, handles and CPU before and after (Get-PerfMemorySummary shape), the
# CPU each role spent in ms and in percent of one core, the change in handle
# count, the wall time, and, when $Units is given (keys typed, panes made), the
# CPU per 100 units. A role whose process changed in between is left out of the
# deltas, never reported as a delta it is not.
#
# A start and complete pair rather than a scriptblock, because a scriptblock
# invoked from a function runs in a child scope: `$count++` or `$rows += $x`
# inside it would silently update a copy, and the caller's counters with it.
function Start-PerfScenario {
    param([string]$Name, [System.Collections.IDictionary]$Roles)
    return [pscustomobject]@{
        Name   = $Name
        Roles  = $Roles
        Before = (Get-PerfResourceSnapshot $Roles)
        Clock  = [Diagnostics.Stopwatch]::StartNew()
    }
}

function Complete-PerfScenario {
    param($Scenario, [double]$Units = 0)
    $Scenario.Clock.Stop()
    $wall = $Scenario.Clock.Elapsed.TotalMilliseconds
    $a = $Scenario.Before
    $b = Get-PerfResourceSnapshot $Scenario.Roles
    $handleDelta = [ordered]@{}
    foreach ($r in @($a.Keys)) {
        if ($b.Contains($r) -and $a[$r].pid -eq $b[$r].pid -and $null -ne $a[$r].handles -and $null -ne $b[$r].handles) {
            $handleDelta[$r] = [int]$b[$r].handles - [int]$a[$r].handles
        }
    }
    $o = [ordered]@{
        scenario            = $Scenario.Name
        wall_ms             = [math]::Round($wall, 1)
        before              = (Get-PerfMemorySummary $a)
        after               = (Get-PerfMemorySummary $b)
        cpu_ms              = (Get-PerfCpuDelta $a $b 1.0 1.0)
        cpu_pct_of_one_core = (Get-PerfCpuDelta $a $b ([double][Math]::Max(1.0, $wall)) 100.0)
        handles_delta       = $handleDelta
    }
    if ($Units -gt 0) {
        $o["units"] = $Units
        $o["cpu_ms_per_100_units"] = (Get-PerfCpuDelta $a $b $Units 100.0)
    }
    return $o
}

# The whole process tree under one root (the server): pane shells, the spare
# shells of the warm pool, their console hosts, the standby server. The server's
# own working set is ~16 MB while each spare pwsh and its console host is ~45 to
# 50 MB, so the pool's memory is invisible in the server+client numbers and
# shows up only here. Matched by parent pid with a creation time check, so a
# recycled pid cannot pull a stranger's process into the sum.
function Get-PerfTreeMemory {
    param([int]$RootPid)
    $o = [ordered]@{ processes = 0; ws_mb = 0.0; private_mb = 0.0; handles = 0; by_name = [ordered]@{}; pids = @() }
    if ($RootPid -le 0) { return $o }
    try { $all = @(Get-CimInstance Win32_Process -Property ProcessId, ParentProcessId, Name, WorkingSetSize, PrivatePageCount, HandleCount, CreationDate -ErrorAction Stop) }
    catch { return $o }
    $byParent = @{}
    foreach ($p in $all) {
        $k = [int]$p.ParentProcessId
        if (-not $byParent.ContainsKey($k)) { $byParent[$k] = New-Object System.Collections.Generic.List[object] }
        $byParent[$k].Add($p)
    }
    $root = $all | Where-Object { $_.ProcessId -eq $RootPid } | Select-Object -First 1
    if (-not $root) { return $o }
    $queue = New-Object System.Collections.Generic.Queue[object]
    $queue.Enqueue($root)
    $seen = @{}
    while ($queue.Count -gt 0) {
        $p = $queue.Dequeue()
        if ($seen.ContainsKey([int]$p.ProcessId)) { continue }
        $seen[[int]$p.ProcessId] = $true
        $o.processes++
        $o.pids += [int]$p.ProcessId
        $o.ws_mb += [double]$p.WorkingSetSize / 1MB
        $o.private_mb += [double]$p.PrivatePageCount / 1MB
        if ($null -ne $p.HandleCount) { $o.handles += [int]$p.HandleCount }
        $n = [IO.Path]::GetFileNameWithoutExtension([string]$p.Name).ToLower()
        if (-not $o.by_name.Contains($n)) { $o.by_name[$n] = 0 }
        $o.by_name[$n]++
        if ($byParent.ContainsKey([int]$p.ProcessId)) {
            foreach ($c in $byParent[[int]$p.ProcessId]) {
                if ($c.CreationDate -and $p.CreationDate -and $c.CreationDate -lt $p.CreationDate) { continue }
                $queue.Enqueue($c)
            }
        }
    }
    $o.ws_mb = [math]::Round($o.ws_mb, 1)
    $o.private_mb = [math]::Round($o.private_mb, 1)
    return $o
}

# Working set / private bytes of a snapshot, flattened for the JSON, plus the
# server+client totals that are the number the owner actually reads.
function Get-PerfMemorySummary {
    param($Snapshot)
    $o = [ordered]@{}
    $wsTotal = 0.0; $peakTotal = 0.0; $privTotal = 0.0; $cpuTotal = 0.0; $hTotal = 0
    foreach ($r in @($Snapshot.Keys)) {
        $o[$r] = [ordered]@{
            pid           = $Snapshot[$r].pid
            ws_mb         = $Snapshot[$r].ws_mb
            peak_ws_mb    = $Snapshot[$r].peak_ws_mb
            private_mb    = $Snapshot[$r].private_mb
            cpu_ms        = $Snapshot[$r].cpu_ms
            user_cpu_ms   = $Snapshot[$r].user_cpu_ms
            kernel_cpu_ms = $Snapshot[$r].kernel_cpu_ms
            threads       = $Snapshot[$r].threads
            handles       = $Snapshot[$r].handles
        }
        if ($r -in @("server", "client")) {
            $wsTotal += [double]$Snapshot[$r].ws_mb
            if ($null -ne $Snapshot[$r].peak_ws_mb) { $peakTotal += [double]$Snapshot[$r].peak_ws_mb }
            $privTotal += [double]$Snapshot[$r].private_mb
            $cpuTotal += [double]$Snapshot[$r].cpu_ms
            if ($null -ne $Snapshot[$r].handles) { $hTotal += [int]$Snapshot[$r].handles }
        }
    }
    $o["psmux_total_ws_mb"] = [math]::Round($wsTotal, 2)
    $o["psmux_total_peak_ws_mb"] = [math]::Round($peakTotal, 2)
    $o["psmux_total_private_mb"] = [math]::Round($privTotal, 2)
    $o["psmux_total_cpu_ms"] = [math]::Round($cpuTotal, 1)
    $o["psmux_total_handles"] = $hTotal
    return $o
}

function Format-PerfResourceLine {
    param($Snapshot, [string]$Label)
    $parts = @()
    foreach ($r in @($Snapshot.Keys)) {
        $parts += ("{0} ws {1}MB priv {2}MB cpu {3}ms handles {4}" -f $r, $Snapshot[$r].ws_mb, $Snapshot[$r].private_mb, $Snapshot[$r].cpu_ms, $Snapshot[$r].handles)
    }
    if ($parts.Count -eq 0) { return "$Label : no process found" }
    return ("{0} : {1}" -f $Label, ($parts -join "  |  "))
}

# ── splitting a shell keystroke into the shell's part and psmux's part ──
#
# With pwsh in the pane, keystroke to screen is two terms in series: the time
# the pane's own shell and conhost take to put the echo on the pseudoconsole
# output pipe, and every psmux hop around it (client, socket, server loop, pty
# write, and after the read: parse, frame, socket, client draw). Only the second
# is psmux's. The first is a PSReadLine redraw that conhost serialises in two
# frames with a timer wait between them, and how long that wait lasts depends
# on the machine's timer state, not on psmux.
#
# That is why a floor measured in ANOTHER pseudoconsole host is not a like for
# like baseline on its own. Measured 2026-09-30 on one machine, same minutes:
# the standalone host (tests/conpty_echolat.cs) read 11.1ms while pwsh in a
# psmux pane took 15.0ms from pty write to the read carrying the character; on
# every earlier day both read about 15.7. Neither psmux build moved it: an A/B
# of 39ac085 against 99bfd9e, three interleaved pairs, agreed to 0.1ms, and a
# later run caught the pane itself at 11.8. Subtracting a floor that sits in a
# different timer state from the pane reported 4 to 5ms of "psmux overhead"
# that psmux never spent.
#
# So the shell cell runs with PSMUX_PTY_TRACE on and splits every keystroke
# with the server's own QPC stamps (src/pty_trace.rs): `w` is psmux finishing
# the pty write of the key, and the first `r` after it whose visible text holds
# the character is the pane's echo coming back. shell = r - w, and
# psmux = (appear - inject) - shell, per keystroke, on one clock (QPC is system
# wide, and keylat logs its QPC base).
#
# Returns $null when the trace or the keylat log is unusable, so the caller
# reports that instead of passing on missing data.
function Get-PerfShellSplit {
    param([string]$KeylatOut, [string]$TraceBase)
    if (-not (Test-Path $KeylatOut)) { return $null }
    $inv = [Globalization.CultureInfo]::InvariantCulture
    $klog = Get-Content $KeylatOut
    $base = $null; $freq = $null
    $trials = @()
    foreach ($l in $klog) {
        $m = [regex]::Match($l, '^QPCBASE (\d+) freq (\d+)')
        if ($m.Success) { $base = [int64]$m.Groups[1].Value; $freq = [double]$m.Groups[2].Value; continue }
        $m = [regex]::Match($l, '^TRIALT (\d+) char=(\S) t0_ms=([0-9.]+) appear_ms=([0-9.]+)')
        if ($m.Success) {
            $trials += [pscustomobject]@{
                ch = $m.Groups[2].Value
                t0 = [double]::Parse($m.Groups[3].Value, $inv)
                ap = [double]::Parse($m.Groups[4].Value, $inv)
            }
        }
    }
    if ($null -eq $base -or $trials.Count -eq 0) { return $null }

    # The server is the one process that writes the typed keys into a pane.
    # The client's file carries no `w`, but a warm standby's can: on
    # OpenConsole (conpty-host / PSMUX_CONPTY_DIR) the host asks DA1 at pane
    # start and psmux writes the reply (`<E>[?1;2;4c`) into the pane, so "the
    # first file with a `w`" was the standby's in some runs and the split
    # matched 0 keys ("not verified"). Take the file whose writes carry the
    # most of the typed characters.
    $dir = Split-Path -Parent $TraceBase
    $leaf = Split-Path -Leaf $TraceBase
    $typed = New-Object 'System.Collections.Generic.HashSet[string]'
    foreach ($tr in $trials) { [void]$typed.Add($tr.ch) }
    $events = $null
    $bestKeys = 0
    foreach ($f in @(Get-ChildItem -Path $dir -Filter "$leaf.*" -ErrorAction SilentlyContinue)) {
        $ev = New-Object System.Collections.Generic.List[object]
        $keys = 0
        foreach ($l in (Get-Content $f.FullName)) {
            $p = $l.Split(' ', 5)
            if ($p.Count -lt 5) { continue }
            $st = $p[1]
            if ($st -cne 'w' -and $st -cne 'r') { continue }
            if ($st -ceq 'w' -and $typed.Contains($p[4])) { $keys++ }
            $ev.Add([pscustomobject]@{ t = [int64]$p[0]; s = $st; x = $p[4] })
        }
        if ($keys -gt $bestKeys) { $events = $ev; $bestKeys = $keys }
    }
    if ($null -eq $events) { return $null }

    $shell = New-Object System.Collections.Generic.List[double]
    $own = New-Object System.Collections.Generic.List[double]
    $cursor = 0
    foreach ($tr in $trials) {
        $t0q = $base + [int64]($tr.t0 * $freq / 1000.0)
        $apq = $base + [int64]($tr.ap * $freq / 1000.0)
        $wi = -1
        for ($i = $cursor; $i -lt $events.Count; $i++) {
            $e = $events[$i]
            if ($e.t -gt $apq) { break }
            if ($e.s -ceq 'w' -and $e.t -ge $t0q -and $e.x -ceq $tr.ch) { $wi = $i; break }
        }
        if ($wi -lt 0) { continue }
        $cursor = $wi + 1
        for ($j = $wi + 1; $j -lt $events.Count; $j++) {
            $e = $events[$j]
            if ($e.t -gt $apq) { break }
            if ($e.s -cne 'r') { continue }
            # Visible text only: drop CSI and OSC sequences, then any other
            # escaped byte, so a colour code can never fake a match.
            $vis = [regex]::Replace($e.x, '<E>\[[0-9;?<=>]*[ -/]*[@-~]', '')
            $vis = [regex]::Replace($vis, '<E>\].*?(<07>|<E>\\)', '')
            $vis = [regex]::Replace($vis, '<(E|CR|LF|[0-9A-F]{2})>', '')
            if ($vis.Contains($tr.ch)) {
                $s = ($e.t - $events[$wi].t) * 1000.0 / $freq
                $shell.Add($s)
                $own.Add(($tr.ap - $tr.t0) - $s)
                break
            }
        }
    }
    if ($shell.Count -eq 0) { return $null }
    return [pscustomobject]@{ Trials = $trials.Count; ShellMs = $shell.ToArray(); PsmuxMs = $own.ToArray() }
}

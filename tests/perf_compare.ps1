# perf_compare.ps1: the newest perf run against the runs before it, on ONE
# machine, plus the psmux vs Windows Terminal vs WezTerm leaderboard of that run.
#
#   pwsh -File tests\perf_compare.ps1                      farm perf runs (metrics\vmfarm)
#   pwsh -File tests\perf_compare.ps1 -MetricsDir <dir>    any metrics folder
#   pwsh -File tests\perf_compare.ps1 -Machine HOSTNAME    pick the machine
#   pwsh -File tests\perf_compare.ps1 -FailOnRegression    exit 1 when a row is flagged
#
# Invoke-ShardedSweep.ps1 runs the perf group on one farm VM after the shards,
# copies that run's JSON to %USERPROFILE%\.psmux-test-data\metrics\vmfarm and
# runs this. The host's own runs stay in the metrics folder itself; the two are
# never mixed, because a VM's virtual timer and CPUs move every number.
#
# What it prints:
#   1. LEADERBOARD  the newest test_perf_vs_terminals run, one row per metric,
#      psmux beside Windows Terminal and WezTerm (median, n, p90), and the
#      margin (psmux minus the terminal; negative means psmux is ahead).
#   2. TREND        perf_summary.ps1 -Metric T for the same machine: every
#      headline number, newest against the median of the previous five runs,
#      flagged REGRESSED when worse by more than -RegressPct.
param(
    [string]$MetricsDir = (Join-Path $env:USERPROFILE ".psmux-test-data\metrics\vmfarm"),
    [string]$Machine = "",
    [int]$Last = 8,
    [double]$RegressPct = 20.0,
    [switch]$FailOnRegression
)
$ErrorActionPreference = "Continue"
. "$PSScriptRoot\perf_metrics_common.ps1"

if (-not (Test-Path $MetricsDir)) { Write-Host "no metrics folder at $MetricsDir" -ForegroundColor Yellow; exit 0 }
$files = @(Get-ChildItem -LiteralPath $MetricsDir -Filter *.json -File | Sort-Object LastWriteTime -Descending)
if ($files.Count -eq 0) { Write-Host "no metrics in $MetricsDir" -ForegroundColor Yellow; exit 0 }

# The machine of the newest file that names one, unless given.
if (-not $Machine) {
    foreach ($f in $files) {
        try { $m = Get-PerfJsonMachine (Get-Content -LiteralPath $f.FullName -Raw | ConvertFrom-Json) } catch { $m = "" }
        if ($m) { $Machine = $m; break }
    }
}
Write-Host ""
Write-Host "psmux perf comparison, machine '$Machine', from $MetricsDir" -ForegroundColor Cyan

# ── 1. leaderboard of the newest perf_vs_terminals run on this machine ──
$vt = $null
foreach ($f in ($files | Where-Object Name -like "perf_vs_terminals-*.json")) {
    try { $j = Get-Content -LiteralPath $f.FullName -Raw | ConvertFrom-Json } catch { continue }
    if ($Machine -and (Get-PerfJsonMachine $j) -notmatch "^$([regex]::Escape($Machine))$") { continue }
    $vt = [pscustomobject]@{ File = $f; Json = $j }; break
}
function Cell($st) {
    if ($null -eq $st) { return "-" }
    $med = if ($null -ne $st.median) { $st.median } else { $st.p50 }
    if ($null -eq $med) { return "-" }
    return ("{0:N1} (n{1}, p90 {2:N1})" -f [double]$med, $st.n, [double]$st.p90)
}
if ($vt) {
    $j = $vt.Json
    Write-Host ""
    Write-Host ("LEADERBOARD  {0}  sha {1}  {2}  complete={3}" -f $vt.File.Name, $j.git_sha, $j.timestamp, $j.complete) -ForegroundColor White
    $rows = @()
    $sum = @{}; foreach ($r in @($j.summary_table)) { $sum[$r.host] = $r }
    $L = $j.launch_to_prompt; $K = $j.keystroke_to_screen
    $pairs = @(
        @("launch to prompt, server running", "psmux_attached_warm", "wt_pwsh", "wezterm_pwsh"),
        @("launch to prompt, cold server", "psmux_attached", "wt_pwsh", "wezterm_pwsh"),
        @("launch inside WT, server running", "psmux_in_wt_warm", "wt_pwsh", "")
    )
    foreach ($p in $pairs) {
        $rows += [pscustomobject]@{ metric = $p[0]; unit = "ms"
            psmux = Cell $L.($p[1]); wt = Cell $L.($p[2]); wezterm = $(if ($p[3]) { Cell $L.($p[3]) } else { "-" }) }
    }
    $rows += [pscustomobject]@{ metric = "keystroke to screen (see note)"; unit = "ms"
        psmux = Cell $K.psmux_attached; wt = Cell $K.wt_pwsh; wezterm = Cell $K.wezterm_pwsh }
    $rows += [pscustomobject]@{ metric = "conpty floor, no psmux"; unit = "ms"; psmux = Cell $j.conpty_floor; wt = "-"; wezterm = "-" }
    $ts = $j.tab_split
    if ($ts -and $ts.psmux) {
        foreach ($k in $ts.psmux.PSObject.Properties.Name) {
            $rows += [pscustomobject]@{ metric = "$k, same cmd"; unit = "ms"
                psmux = Cell $ts.psmux.$k
                wt = $(if ($ts.windows_terminal) { Cell $ts.windows_terminal.$k } else { "-" })
                wezterm = $(if ($ts.wezterm) { Cell $ts.wezterm.$k } else { "-" }) }
        }
    }
    $num = { param($v) if ($null -eq $v) { "-" } else { "{0:N2}" -f [double]$v } }
    $ps = $sum["psmux_attached"]; $w = $sum["wt_pwsh"]; $z = $sum["wezterm_pwsh"]
    $rows += [pscustomobject]@{ metric = "working set, psmux tree vs host"; unit = "MB"
        psmux = (& $num $ps.psmux_ws_mb) + " (srv+cli " + (& $num $ps.psmux_ws_mb_server_client) + ")"
        wt = & $num $w.host_ws_mb; wezterm = & $num $z.host_ws_mb }
    $rows += [pscustomobject]@{ metric = "idle cpu"; unit = "%core"
        psmux = & $num $ps.idle_cpu_pct_psmux; wt = & $num $w.idle_cpu_pct_host; wezterm = & $num $z.idle_cpu_pct_host }
    $rows += [pscustomobject]@{ metric = "cpu per 100 keys"; unit = "ms"
        psmux = & $num $ps.cpu_per_100_keys_psmux; wt = & $num $w.cpu_per_100_keys_host; wezterm = & $num $z.cpu_per_100_keys_host }
    Write-Host ("  {0,-34} {1,-6} {2,-28} {3,-28} {4,-28}" -f "metric", "unit", "psmux", "Windows Terminal", "WezTerm") -ForegroundColor DarkCyan
    foreach ($r in $rows) { Write-Host ("  {0,-34} {1,-6} {2,-28} {3,-28} {4,-28}" -f $r.metric, $r.unit, $r.psmux, $r.wt, $r.wezterm) }
    Write-Host "  keystroke: terminal rows are read upstream of their pseudoconsole pipe, psmux rows downstream (so they carry the conpty floor row); the psmux own hops are in keystroke_split" -ForegroundColor DarkGray
    # A run killed after its last section has no leaderboard (it is written last).
    $lb = @($j.leaderboard | Where-Object { $_ -and $_.metric })
    if ($lb.Count -gt 0) {
        $behind = @($lb | Where-Object { -not $_.psmux_leads })
        Write-Host ("  psmux leads {0} of {1} head to head rows" -f ($lb.Count - $behind.Count), $lb.Count) -ForegroundColor $(if ($behind.Count) { "Yellow" } else { "Green" })
        foreach ($b in $behind) { Write-Host ("    behind: {0} vs {1}: {2} against {3} {4} (margin {5})" -f $b.metric, $b.other_cell, $b.psmux, $b.other, $b.unit, $b.margin) -ForegroundColor Yellow }
    }
} else {
    Write-Host "  no test_perf_vs_terminals run for this machine" -ForegroundColor Yellow
}

# ── 2. trend for the same machine ──
$argv = @("-NoProfile", "-File", (Join-Path $PSScriptRoot "perf_summary.ps1"), "-Metric", "T", "-MetricsDir", $MetricsDir, "-Last", $Last, "-RegressPct", $RegressPct)
if ($Machine) { $argv += @("-Machine", "^$([regex]::Escape($Machine))$") }
if ($FailOnRegression) { $argv += "-FailOnRegression" }
& pwsh @argv
exit $LASTEXITCODE

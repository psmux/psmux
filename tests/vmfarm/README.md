# Hyper-V test farm

Local Hyper-V VMs for two jobs:

1. a real Windows 10 22H2 (build 19045, inbox conhost 10.0.19041.x) to test psmux
   on without another machine, and
2. running `tests\run_all_tests.ps1` sharded over several VMs at once, so a full
   sweep takes roughly a fifth of the sequential time.

Everything here runs from an **elevated** PowerShell 7 on the Hyper-V host and
talks to the guests over PowerShell Direct (VMBus), so the VMs need no network
setup, WinRM or open ports. The guests use the built in `Default Switch` (NAT)
only for the optional OpenSSH Server feature and Windows Update.

| File | What it does |
| --- | --- |
| `New-GoldenVhd.ps1` | Applies an install ISO to a new VHDX with DISM, makes it bootable, adds `unattend.template.xml` and `firstlogon.ps1`. The golden is never booted and is marked read only. |
| `FarmCommon.ps1` | Helpers: credential, `New-FarmVM` (Gen2, differencing disk), `Wait-FarmGuest`, `Install-FarmGuest`, `Update-FarmGuest`, `Start-FarmDesktopJob` / `Wait-FarmDesktopJob`. |
| `New-FarmShards.ps1` | Creates, provisions and checkpoints the shard VMs (`psmux-s1..N` for Windows 11, `psmux-w10-s1..N` for Windows 10). |
| `Invoke-InVM.ps1` | Runs one script in a VM on its interactive desktop and brings the output back. |
| `Invoke-ShardedSweep.ps1` | The sharded sweep orchestrator. |
| `Show-SweepDashboard.ps1` | Full screen terminal UI, the one progress window. Invoke-ShardedSweep and Invoke-InVM open it unless it is already up (-NoTui, or PSMUX_FARM_NO_TUI for Invoke-InVM, skips it). It shows a NOW panel with the phase, every VM job and the VM states. Each VM job has a gauge, done/total, failures, the test running now and for how long, elapsed and ETA, from the 5 s heartbeat of Wait-FarmDesktopJob. A job with 10 quiet minutes shows STALL, and one line goes to status\farm-events.log. With no sweep running, the selected job gets its own panel and live log. A sweep shows overall and per shard gauges, elapsed, suites left, ETA, a live log of the selected shard and a failures panel. Mouse: click a shard or job row, wheel scrolls the log, buttons on the bottom row (quit asks for a second click). Keys: Up/Down, j, Tab, PgUp/PgDn/End, r, q. It redraws every 500 ms and reads only status files. A VM job script can write `[time] TOTAL n` and START/PASS/FAIL lines to `$env:PSMUX_FARM_PROGRESS` for an exact gauge. |
ow.txt, VM states from Hyper-V), overall and per shard gauges, elapsed, suites left, ETA, the VM each shard runs on and the suite running now, a live log of the selected shard and a failures panel (Up/Down, Tab, r, q). Reads only the files the sweep writes. |
| `ShardPlan.ps1` | The shard planner the runner and the orchestrator share. |
| `suite_durations.json` | Per suite durations from a full sequential sweep, the planner's input. |
| `host_only_suites.txt` | Timing gates and WSL suites the shards leave out; run them on the host. |
| `guest\Install-Tools.ps1` | Inside a guest: installs pwsh, Git for Windows, Python, Neovim, Node.js, Alacritty, WezTerm, OpenSSH Server. |
| `guest\Install-Updates.ps1` | Inside a guest: Windows Update through the WU agent (as SYSTEM). |

Defaults: farm root `C:\vmfarm` (override with `PSMUX_VMFARM_ROOT`), holding
`iso\`, `installers\`, `vhd\` and `vms\`. The guest admin credential and every run's results
live under `%USERPROFILE%\.psmux-test-data\vmfarm\`.

## Building from scratch

1. ISOs, from Microsoft only. The Evaluation Center pages link to these
   `go.microsoft.com` LinkIDs (64 bit, en-US):
   * Windows 10 Enterprise 22H2 evaluation: LinkID 2208844 (19045.2006)
   * Windows 11 Enterprise 25H2 evaluation: LinkID 2334167 (26200.6584)

   Check `Get-FileHash` against the hash Microsoft publishes and
   `Get-AuthenticodeSignature` on `setup.exe` and `efi\boot\bootx64.efi`.
2. Installers in `C:\vmfarm\installers\`, each verified (Authenticode, or the
   publisher's SHA256 for the unsigned ones): `PowerShell-<v>-win-x64.zip`,
   `Git-<v>-64-bit.exe`, `python-<v>-amd64.exe`, `nvim-win64.msi`,
   `node-v<v>-x64.msi`, `Alacritty-v<v>-installer.msi`,
   `WezTerm-<v>-setup.exe`. Use the versions the host has.
3. ```powershell
   . .\FarmCommon.ps1
   $cred = New-FarmCredential            # random password, Export-Clixml (DPAPI)
   .\New-GoldenVhd.ps1 -IsoPath C:\vmfarm\iso\w10.iso -VhdPath C:\vmfarm\vhd\golden-w10.vhdx -Credential $cred
   .\New-GoldenVhd.ps1 -IsoPath C:\vmfarm\iso\w11.iso -VhdPath C:\vmfarm\vhd\golden-w11.vhdx -Credential $cred
   .\New-FarmShards.ps1 -Os w11 -Count 5
   .\New-FarmShards.ps1 -Os w10 -Count 5      # optional Windows 10 shard set
   ```
   The Windows 10 RTM image must be patched before PowerShell 7.7 runs on it
   (.NET 11 needs the CET fixes: "Your Windows doesn't fully support CET");
   `New-FarmShards.ps1` and the single VM recipe below run `Update-FarmGuest`.

The single Windows 10 VM `psmux-w10`:

```powershell
. .\FarmCommon.ps1
New-FarmVM -Name psmux-w10 -ParentVhd C:\vmfarm\vhd\golden-w10.vhdx -Cpu 4 -MemoryBytes 6GB
Start-VM psmux-w10; Wait-FarmGuest psmux-w10
Update-FarmGuest psmux-w10; Install-FarmGuest psmux-w10
Checkpoint-VM -Name psmux-w10 -SnapshotName clean
```

Each VM boots its own differencing disk off the golden, so the first boot runs
specialize and OOBE from the answer file (own SID and computer name, no
sysprep): local admin `psmuxtest`, autologon for ever, no sleep, screen saver,
lock screen or Windows Update, Defender on but excluding `C:\psmux` and the
user's temp folder. The `clean` checkpoint is taken with the VM running and
logged on, so restoring it is a few seconds and lands on a ready desktop.

## Running something in a VM

```powershell
cd tests\vmfarm
.\Invoke-InVM.ps1 -VMName any -Job r26-1161 -Ref master -Script ..\test_foo.ps1
.\Invoke-InVM.ps1 -VMName psmux-s1 -Job r26-1161 -BuildFrom C:\work\psmux-r26-1161 -AllowDirty -Script ..\test_foo.ps1
.\Invoke-InVM.ps1 -VMName psmux-w10 -Script ..\test_foo.ps1 -BinDir <dir with psmux.exe, tmux.exe, pmux.exe>
```

**Builds are shared.** Do not run cargo for a VM test. `-Ref` (commit, branch
or tag) or `-BuildFrom` (a worktree's HEAD, plus its uncommitted diff with
`-AllowDirty`) goes through `Get-FarmBuild.ps1`, which builds each commit once
for every caller under the mutex `Global\psmux-farm-build`, in one checkout
(`.psmux-test-data\vmfarm\builds\src`) with one incremental target folder, and
caches the binaries in `builds\<sha12>\`. Five agents testing master cost one
release build (lto, codegen-units 1), not five; a caller arriving mid build
waits and takes the cached result. Only a branch with a real change gets its
own build.

Waiting callers are served first come, first served. Each one takes a
numbered ticket in `builds\queue\`, and only the first live ticket waits on
the mutex. A ticket whose process died is dropped by the next caller that sees
it. A waiter whose build inputs are finished by a caller ahead of it leaves
with the cached result at once. The status board shows each waiter's place
(`queued, position 2 of 3, behind: <building.txt>`).
`Test-FarmBuildQueue.ps1` checks all of this on the host with stub builds
(no cargo, no VMs, a private lock and a temp profile).

**VMs are leased.** Invoke-InVM holds `Global\psmux-farm-vm-<name>` for the
whole run, so two callers never collide on one VM; `-VMName any` takes the
first free `psmux-s*`. A caller that dies leaves the mutex abandoned and the
next one takes it, so a dead agent never blocks a VM. Unless `-KeepState`,
the VM is restored to `clean` before the run.

**Status is reported, not typed.** Get-FarmBuild and Invoke-InVM write each
step (queued for the build, compiling, waiting for a VM, restoring, running,
copying back) to `%USERPROFILE%\.psmux-test-data\status\jobs\<job>.json` with
their PID. The progress window shows those as `live`, a job whose process died
as `gone`, and hand written now.txt lines only as `note (no live job)`.

The script runs on the VM's interactive desktop as the logged on user, elevated
and at Normal priority, with `-BinDir`'s copy first on PATH. Its stdout and
stderr are printed and the guest work folder (everything the script wrote next
to itself) is copied to `%TEMP%\vmfarm-out\<vm>-<id>\`. `-CopyIn` adds files or
folders next to the script, `-NoDesktop` runs it straight over PowerShell
Direct instead (no desktop: fine for CLI only checks, not for anything that
opens a window or injects console input). Restore the clean state with
`Restore-VMSnapshot -VMName psmux-w10 -Name clean -Confirm:$false`.

Like the sweep, Invoke-InVM unplugs the VM's network adapter for the run and
stops Windows Update, Update Orchestrator, Delivery Optimization, BITS and Edge
update in the guest. With the NIC connected those services download gigabytes
into the VM's differencing disk (`C:\vmfarm\vhd\<vm>_*.avhdx`); in round 25
psmux-w10 grew 18 GB in 30 minutes and the host ran out of disk. Pass
`-KeepNetwork` only when a run really needs the network, and restore the VM to
clean afterwards either way.

For an interactive look, `vmconnect.exe localhost psmux-w10`.

## Sharded sweep

```powershell
.\Invoke-ShardedSweep.ps1 -PlanOnly            # show the plan and estimates
.\Invoke-ShardedSweep.ps1                      # 5 Windows 11 shards, installed binaries
.\Invoke-ShardedSweep.ps1 -Os w10              # the Windows 10 shard set
.\Invoke-ShardedSweep.ps1 -Only '^test_(all|tmux_compat)$' -ShardCount 2
```

Per shard VM it restores `clean`, copies in `~\.cargo\bin\{psmux,tmux,pmux}.exe`
as `C:\psmux\target\release\` (the runner's own binary discovery) and this tests
tree as `C:\psmux\tests`, and starts
`run_all_tests.ps1 -ShardIndex i -ShardCount n -Exclude <host only>` on the
desktop with `PSMUX_TEST_SANDBOX=1`, which is set only inside the VM. Each
shard's `progress.log` is mirrored to the host every 30 s and its result lines
echoed; `STALL` is printed when a shard's progress.log has not changed for 20
minutes; past its deadline (estimate x 1.6 + 30 min, or `-DeadlineMinutes`) a
shard gets the runner's stop flag and then, five minutes later, is turned off.
At the end every shard's run folder and metrics are copied to
`%USERPROFILE%\.psmux-test-data\vmfarm\<run id>\shard<i>\`, and
`merged_summary.txt` / `merged_results.jsonl` there hold the merged result.

### Perf phase

After the shards finish, the sweep runs the perf group (`run_all_tests.ps1
-PerfOnly`: launch to prompt, keystroke to screen, creation of every kind, idle
CPU and wakeups, memory, and psmux against Windows Terminal and WezTerm) on one
VM (`-PerfVM`, default the first shard VM), restored to `clean` and alone on the
host. When the guest has no `wt.exe`, the portable
`Microsoft.WindowsTerminal_<v>_x64.zip` in `C:\vmfarm\installers` is unpacked
to `C:\Program Files\WindowsTerminal` (`guest\Install-WindowsTerminal.ps1`).
Results: `<run id>\perf\` (run folder, metrics), every JSON copied to
`%USERPROFILE%\.psmux-test-data\metrics\vmfarm\`, and
`<run id>\perf\perf_compare.txt` from `tests\perf_compare.ps1`: the
leaderboard of the newest run and each headline number against the median of
the previous five farm runs, flagged when more than 20 percent worse. Perf
results go into `merged_summary.txt` but do not change the exit code.
`-SkipPerf` opts out; `-Only` and `-IncludeHostOnly` sweeps skip it.

Run the host only suites on the host:

```powershell
$re = .\Invoke-ShardedSweep.ps1 -ListHostOnly
$env:PSMUX_TEST_SANDBOX = '1'   # only on a disposable machine, see AGENTS.md
pwsh -File ..\run_all_tests.ps1 -Only $re
```

### How suites are assigned

`run_all_tests.ps1 -ShardIndex i -ShardCount n` filters the suite list
(`-Only`, `-PerfOnly`, `-Exclude`) and then keeps slice `i` of a greedy longest
first plan over `suite_durations.json` (`-ShardTimings` takes another file, a
JSON map or any run's `results.jsonl`). Unknown suites cost the median. The plan
depends only on the suite list and the timings, so each VM computes its own
slice and the slices partition the list exactly. Without the shard switches the
runner behaves as before.

After a sweep the shard VMs are saved (Save-VM), so they give their memory and CPU back to the host; pass -KeepRunning to leave them up. Invoke-InVM.ps1 starts a saved VM again when it needs it.

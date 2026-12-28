# Shared helpers for the Hyper-V test farm. Dot source it:
#     . "$PSScriptRoot\FarmCommon.ps1"
# Everything talks to the guests over PowerShell Direct (VMBus), so the VMs
# need no network configuration and no WinRM. Requires an elevated host shell.

# A shell (Git Bash) may put a folder holding an extensionless `git` sh script
# ahead of git.exe on PATH (hooks's shim\sh). PowerShell resolves `git` to
# that file and hands it to ShellExecute, which pops "How do you want to open
# this file?" on the desktop. Drop such folders for this process so `git`
# resolves to an executable.
$env:PATH = (($env:PATH -split ';') | Where-Object {
    $_ -and -not ((Test-Path -LiteralPath (Join-Path $_ 'git') -PathType Leaf) -and
                  -not (Test-Path -LiteralPath (Join-Path $_ 'git.exe') -PathType Leaf))
}) -join ';'

$script:FarmRoot     = if ($env:PSMUX_VMFARM_ROOT) { $env:PSMUX_VMFARM_ROOT } else { 'C:\vmfarm' }
$script:FarmDataDir  = Join-Path $env:USERPROFILE '.psmux-test-data\vmfarm'
$script:FarmCredFile = Join-Path $script:FarmDataDir 'guest-cred.xml'
$script:FarmSwitch   = 'Default Switch'

function Get-FarmCredential {
    if (-not (Test-Path $script:FarmCredFile)) { throw "no farm credential at $script:FarmCredFile (New-FarmCredential creates it)" }
    Import-Clixml $script:FarmCredFile
}

# A random password for the guest admin account, stored DPAPI protected for the
# current host user only.
function New-FarmCredential {
    param([string]$UserName = 'psmuxtest')
    New-Item -ItemType Directory -Force $script:FarmDataDir | Out-Null
    if (Test-Path $script:FarmCredFile) { return (Import-Clixml $script:FarmCredFile) }
    $chars = [char[]]'ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz23456789'
    $bytes = [byte[]]::new(20); [Security.Cryptography.RandomNumberGenerator]::Fill($bytes)
    $pw = 'Pm9!' + (-join ($bytes | ForEach-Object { $chars[$_ % $chars.Length] }))
    $cred = [pscredential]::new($UserName, (ConvertTo-SecureString $pw -AsPlainText -Force))
    $cred | Export-Clixml $script:FarmCredFile
    return $cred
}

# Create a Gen2 VM on a differencing disk off $ParentVhd.
function New-FarmVM {
    param(
        [Parameter(Mandatory)] [string]$Name,
        [Parameter(Mandatory)] [string]$ParentVhd,
        [int]$Cpu = 4,
        [int64]$MemoryBytes = 6GB,
        [switch]$Tpm
    )
    if (Get-VM -Name $Name -ErrorAction SilentlyContinue) { throw "VM $Name already exists" }
    $vhd = Join-Path $script:FarmRoot "vhd\$Name.vhdx"
    if (Test-Path $vhd) { throw "$vhd already exists" }
    New-VHD -Path $vhd -ParentPath $ParentVhd -Differencing | Out-Null
    $vm = New-VM -Name $Name -Generation 2 -MemoryStartupBytes $MemoryBytes -VHDPath $vhd -SwitchName $script:FarmSwitch -Path (Join-Path $script:FarmRoot 'vms')
    Set-VMMemory -VM $vm -DynamicMemoryEnabled $false -StartupBytes $MemoryBytes
    Set-VMProcessor -VM $vm -Count $Cpu
    Set-VMFirmware -VM $vm -EnableSecureBoot On -SecureBootTemplate MicrosoftWindows
    if ($Tpm) {
        Set-VMKeyProtector -VM $vm -NewLocalKeyProtector
        Enable-VMTPM -VM $vm
    }
    Set-VM -VM $vm -AutomaticCheckpointsEnabled $false -CheckpointType Standard -AutomaticStopAction ShutDown -AutomaticStartAction Nothing
    Enable-VMIntegrationService -VM $vm -Name 'Guest Service Interface'
    try { Set-VMVideo -VM $vm -HorizontalResolution 1920 -VerticalResolution 1080 -ResolutionType Single -ErrorAction Stop } catch { }
    return $vm
}

# Live job status for the progress window. The farm scripts (Get-FarmBuild,
# Invoke-InVM) write status\jobs\<job>.json themselves at every step, with
# their own PID, so the board shows what is really happening (queued for the
# build lock, compiling, waiting for a VM, running in a VM) and a job whose
# process died is shown as gone instead of "running" for ever. Hand written
# lines in status\now.txt are only notes.
function Get-FarmJobDir {
    $d = Join-Path $env:USERPROFILE '.psmux-test-data\status\jobs'
    New-Item -ItemType Directory -Force $d | Out-Null
    return $d
}
function Set-FarmJobStatus {
    # -Progress: the live progress a VM job's heartbeat reads in the guest
    # (Get-FarmGuestProgress): total, done, pass, fail, current test, tail.
    param([Parameter(Mandatory)] [string]$Job, [Parameter(Mandatory)] [string]$What, [string]$VM = '', $Progress = $null)
    $f = Join-Path (Get-FarmJobDir) (($Job -replace '[^\w.-]', '_') + '.json')
    $since = (Get-Date).ToString('s')
    $old = $null
    try { $old = Get-Content $f -Raw -ErrorAction Stop | ConvertFrom-Json } catch { }
    # Keep the start time while the same step continues (a queued build that
    # rewrites its line every 5 s still shows how long it has waited).
    if ($old -and $old.what -eq $What -and $old.vm -eq $VM) { $since = $old.since }
    elseif ($old -and $old.pid -eq $PID -and $old.what -and $What -match '^(\S+ \S+ \S+)' -and $old.what.StartsWith($Matches[1])) { $since = $old.since }
    $o = [ordered]@{ job = $Job; vm = $VM; what = $What; since = $since; updated = (Get-Date).ToString('s'); pid = $PID }
    if ($Progress) { $o.progress = $Progress }
    $json = $o | ConvertTo-Json -Compress -Depth 5
    # The status file only feeds the progress board. A reader (the board) or a
    # second writer holding it used to throw a sharing violation here and end
    # the whole Invoke-InVM run before a test ran (r27, 01:55). Write a temp
    # file and move it in place, retry a few times, then give up quietly: a
    # missed status line must never fail a run.
    $tmp = "$f.$PID.tmp"
    for ($try = 0; $try -lt 5; $try++) {
        try {
            [System.IO.File]::WriteAllText($tmp, $json, [System.Text.UTF8Encoding]::new($false))
            Move-Item -LiteralPath $tmp -Destination $f -Force -ErrorAction Stop
            return
        } catch {
            Start-Sleep -Milliseconds (50 * ($try + 1))
        }
    }
    Remove-Item -LiteralPath $tmp -Force -ErrorAction SilentlyContinue
}
function Clear-FarmJobStatus {
    param([Parameter(Mandatory)] [string]$Job, [string]$OnlyIfWhatMatches)
    $f = Join-Path (Get-FarmJobDir) (($Job -replace '[^\w.-]', '_') + '.json')
    if (-not (Test-Path $f)) { return }
    if ($OnlyIfWhatMatches) {
        try { $j = Get-Content $f -Raw | ConvertFrom-Json; if ($j.pid -ne $PID -or $j.what -notmatch $OnlyIfWhatMatches) { return } } catch { return }
    }
    Remove-Item -LiteralPath $f -Force -ErrorAction SilentlyContinue
}

# One caller per VM at a time: Invoke-InVM holds Global\psmux-farm-vm-<name>
# for the whole run. A process that dies leaves the mutex abandoned, which the
# next caller simply takes, so a dead agent never blocks a VM. -Name 'any'
# (or a wildcard) takes the first free VM matching -Pool.
function Enter-FarmVM {
    param([Parameter(Mandatory)] [string]$Name, [string]$Pool = 'psmux-s*', [string]$Job = '', [int]$TimeoutSec = 3600)
    $cands = if ($Name -eq 'any') { @(Get-VM -Name $Pool | Sort-Object Name | ForEach-Object Name) }
             elseif ($Name -match '[*?]') { @(Get-VM -Name $Name | Sort-Object Name | ForEach-Object Name) }
             else { @($Name) }
    if (-not $cands.Count) { throw "no VM matches $Name" }
    $mx = @{}; foreach ($c in $cands) { $mx[$c] = [Threading.Mutex]::new($false, "Global\psmux-farm-vm-$c") }
    $deadline = (Get-Date).AddSeconds($TimeoutSec)
    while ($true) {
        foreach ($c in $cands) {
            $got = $false
            try { $got = $mx[$c].WaitOne(0) } catch [Threading.AbandonedMutexException] { $got = $true }
            if ($got) {
                foreach ($o in $cands) { if ($o -ne $c) { $mx[$o].Dispose() } }
                $holder = Join-Path (Get-FarmJobDir) "vm-$c.holder"
                Set-Content $holder "$Job pid $PID since $(Get-Date -Format 'HH:mm:ss')"
                return [pscustomobject]@{ Name = $c; Mutex = $mx[$c]; Holder = $holder }
            }
        }
        $who = @($cands | ForEach-Object { "$_ ($(Get-Content (Join-Path (Get-FarmJobDir) "vm-$_.holder") -ErrorAction SilentlyContinue))" }) -join ', '
        if ($Job) { Set-FarmJobStatus -Job $Job -What "waiting for a VM: $who" }
        if ((Get-Date) -gt $deadline) { throw "no VM free after $TimeoutSec s: $who" }
        Start-Sleep -Seconds 5
    }
}
function Exit-FarmVM {
    param([Parameter(Mandatory)] $Lease)
    Remove-Item $Lease.Holder -ErrorAction SilentlyContinue
    try { $Lease.Mutex.ReleaseMutex() } catch { }
    $Lease.Mutex.Dispose()
}

# Wait until PowerShell Direct answers and the first logon script has finished.
# Opens the one progress window (Show-SweepDashboard.ps1 in its own console)
# unless the window named in <status>\tui.pid is still up, so every sweep shows
# in the same single window and a second sweep never opens another.
function Start-ProgressTui {
    $statusDir = Join-Path $env:USERPROFILE '.psmux-test-data\status'
    New-Item -ItemType Directory -Force $statusDir | Out-Null
    $pidFile = Join-Path $statusDir 'tui.pid'
    if (Test-Path $pidFile) {
        foreach ($id in ((Get-Content $pidFile -Raw) -split '\D+' | Where-Object { $_ })) {
            $p = Get-CimInstance Win32_Process -Filter "ProcessId=$id" -ErrorAction SilentlyContinue
            if ($p -and $p.CommandLine -match 'Show-SweepDashboard|psmux-progress-tui') { return [int]$id }
        }
    }
    $launcher = Join-Path $statusDir 'psmux-progress-tui.ps1'
    $tui = Join-Path $PSScriptRoot 'Show-SweepDashboard.ps1'
    # The launcher runs the board again if it ever ends without a quit asked
    # for (Show-SweepDashboard writes tui-quit.flag only then), so a crash
    # costs a second, not the window.
    $flag = Join-Path $statusDir 'tui-quit.flag'
    Remove-Item $flag -ErrorAction SilentlyContinue
    Set-Content $launcher -Encoding UTF8 -Value @(
        'try { $r = $Host.UI.RawUI; $r.BufferSize = [Management.Automation.Host.Size]::new(150, 52); $r.WindowSize = [Management.Automation.Host.Size]::new(150, 52) } catch { }',
        "`$flag = '$flag'",
        'Remove-Item $flag -ErrorAction SilentlyContinue',
        'while ($true) {',
        "    try { & '$tui' -Title 'psmux MASTER PROGRESS' } catch { Add-Content -Path '$(Join-Path $statusDir 'tui-error.log')' -Value (""[{0}] board error: {1}"" -f (Get-Date -Format 'yyyy-MM-dd HH:mm:ss'), `$_.Exception.Message) }",
        '    if (Test-Path $flag) { break }',
        "    Add-Content -Path '$(Join-Path $statusDir 'tui-error.log')' -Value (""[{0}] board ended without a quit, restarting"" -f (Get-Date -Format 'yyyy-MM-dd HH:mm:ss'))",
        '    Start-Sleep -Seconds 1',
        '}')
    # HYGIENE_KEEP marks the window as meant to outlive the turn that opened
    # it, so session cleanup never reaps it (it vanished on 2026-12-19).
    $env:HYGIENE_KEEP = '1'
    # Started through WMI (Win32_Process.Create), not Start-Process: a child
    # of the caller lives in the caller's job, and a caller started by a tool
    # that closes its job on exit (a background shell of an agent) took the
    # window down with it when the sweep ended (r28: the 05:32 window went at
    # 08:36 with r28final1, the 17:03 one at 20:08 with r28final2). A WMI
    # child belongs to no job, so the window outlives whoever opened it.
    $cmd = "`"$(Join-Path $env:WINDIR 'System32\conhost.exe')`" pwsh.exe -NoProfile -ExecutionPolicy Bypass -File `"$launcher`""
    $cid = $null
    try {
        $r = Invoke-CimMethod -ClassName Win32_Process -MethodName Create -Arguments @{ CommandLine = $cmd } -ErrorAction Stop
        if ($r.ReturnValue -eq 0) { $cid = [int]$r.ProcessId }
    } catch { }
    if (-not $cid) {
        $c = Start-Process (Join-Path $env:WINDIR 'System32\conhost.exe') -ArgumentList "pwsh.exe -NoProfile -ExecutionPolicy Bypass -File `"$launcher`"" -PassThru
        $cid = $c.Id
    }
    $kid = $null
    for ($i = 0; $i -lt 30 -and -not $kid; $i++) {
        Start-Sleep -Milliseconds 200
        $kid = (Get-CimInstance Win32_Process -Filter "ParentProcessId=$cid" -ErrorAction SilentlyContinue | Where-Object Name -eq 'pwsh.exe' | Select-Object -First 1).ProcessId
    }
    Set-Content $pidFile "$kid $cid"
    return $kid
}

function Wait-FarmGuest {
    param([Parameter(Mandatory)] [string]$Name, [int]$TimeoutSec = 1800, [string]$Marker = 'C:\vmfarm-firstlogon.done')
    $cred = Get-FarmCredential
    $deadline = (Get-Date).AddSeconds($TimeoutSec)
    while ((Get-Date) -lt $deadline) {
        try {
            $ok = Invoke-Command -VMName $Name -Credential $cred -ErrorAction Stop -ScriptBlock { param($m) Test-Path $m } -ArgumentList $Marker
            if ($ok) { return $true }
        } catch { }
        Start-Sleep -Seconds 10
    }
    throw "guest $Name not ready after $TimeoutSec s"
}

function New-FarmSession {
    param([Parameter(Mandatory)] [string]$Name, [int]$TimeoutSec = 180)
    # Right after a checkpoint restore PowerShell Direct can refuse a valid
    # credential ("The credential is invalid") for a while; retry.
    $deadline = (Get-Date).AddSeconds($TimeoutSec)
    while ($true) {
        try { return (New-PSSession -VMName $Name -Credential (Get-FarmCredential) -ErrorAction Stop) }
        catch { if ((Get-Date) -gt $deadline) { throw } ; Start-Sleep -Seconds 5 }
    }
}

# Copy the verified installers and the OpenConsole fixture in, then install.
function Install-FarmGuest {
    param([Parameter(Mandatory)] [string]$Name, [switch]$SkipSshServer)
    $s = New-FarmSession $Name
    try {
        Invoke-Command -Session $s -ArgumentList (Get-TimeZone).Id {
            param($tz)
            Set-ExecutionPolicy -ExecutionPolicy Bypass -Scope LocalMachine -Force
            # Same zone as the host, so guest and host log timestamps line up.
            try { Set-TimeZone -Id $tz } catch { }
            New-Item -ItemType Directory -Force C:\vmfarm-installers | Out-Null
        }
        foreach ($f in Get-ChildItem (Join-Path $script:FarmRoot 'installers') -File) {
            Copy-Item $f.FullName -Destination "C:\vmfarm-installers\$($f.Name)" -ToSession $s -Force
        }
        foreach ($g in 'Install-Tools.ps1', 'Install-WindowsTerminal.ps1') {
            Copy-Item (Join-Path $PSScriptRoot "guest\$g") -Destination "C:\vmfarm-installers\$g" -ToSession $s -Force
        }
        # As SYSTEM through a scheduled task, not inside the PowerShell Direct
        # session: the OpenSSH Server capability install ends the session's host
        # process ("The Hyper-V socket target process has ended"), measured on
        # two of five Windows 11 guests.
        Invoke-Command -Session $s -ArgumentList ([bool]$SkipSshServer) -ScriptBlock {
            param($skip)
            Remove-Item C:\vmfarm-install.log -ErrorAction SilentlyContinue
            $a = '-NoProfile -ExecutionPolicy Bypass -File C:\vmfarm-installers\Install-Tools.ps1' + $(if ($skip) { ' -SkipSshServer' } else { '' })
            $act = New-ScheduledTaskAction -Execute 'powershell.exe' -Argument $a
            $pri = New-ScheduledTaskPrincipal -UserId 'SYSTEM' -LogonType ServiceAccount -RunLevel Highest
            Register-ScheduledTask -TaskName 'vmfarm-tools' -Action $act -Principal $pri -Settings (New-ScheduledTaskSettingsSet -ExecutionTimeLimit ([TimeSpan]::Zero)) -Force | Out-Null
            Start-ScheduledTask -TaskName 'vmfarm-tools'
        }
        Remove-PSSession $s
        $deadline = (Get-Date).AddMinutes(45); $last = ''
        while ($true) {
            Start-Sleep -Seconds 15
            try { $last = Invoke-Command -VMName $Name -Credential (Get-FarmCredential) -ErrorAction Stop { Get-Content C:\vmfarm-install.log -Tail 1 -ErrorAction SilentlyContinue } } catch { }
            if ($last -match 'tools done') { break }
            if ($last -match 'tools FAILED') { throw "[$Name] $last" }
            if ((Get-Date) -gt $deadline) { throw "[$Name] tool install timed out; last log line: $last" }
        }
        $s = New-FarmSession $Name
        Invoke-Command -Session $s { Unregister-ScheduledTask -TaskName 'vmfarm-tools' -Confirm:$false -ErrorAction SilentlyContinue }
        Invoke-Command -Session $s -FilePath (Join-Path $PSScriptRoot 'guest\Tune-Guest.ps1')
        # The OpenConsole fixture some suites use, at the path they expect.
        $occ = Join-Path $env:TEMP 'occ-conpty\nugetstable'
        if (Test-Path $occ) {
            $gtemp = Invoke-Command -Session $s { $d = Join-Path $env:TEMP 'occ-conpty\nugetstable'; New-Item -ItemType Directory -Force $d | Out-Null; $d }
            foreach ($f in Get-ChildItem $occ -File) { Copy-Item $f.FullName -Destination (Join-Path $gtemp $f.Name) -ToSession $s -Force }
        }
        Invoke-Command -Session $s { Remove-Item C:\vmfarm-installers -Recurse -Force }
    } finally { Remove-PSSession $s }
}

# Patch a guest through Windows Update (guest\Install-Updates.ps1 as SYSTEM),
# rebooting between rounds until nothing is left. Windows PowerShell runs it,
# since pwsh 7.7 does not start on an unpatched Windows 10.
function Update-FarmGuest {
    param([Parameter(Mandatory)] [string]$Name, [int]$MaxRounds = 5, [int]$RoundTimeoutSec = 5400)
    $cred = Get-FarmCredential
    for ($round = 1; $round -le $MaxRounds; $round++) {
        $s = New-FarmSession $Name
        try {
            Copy-Item (Join-Path $PSScriptRoot 'guest\Install-Updates.ps1') -Destination 'C:\Windows\Temp\vmfarm-Install-Updates.ps1' -ToSession $s -Force
            Invoke-Command -Session $s {
                Remove-Item C:\vmfarm-wu.done -ErrorAction SilentlyContinue
                $act = New-ScheduledTaskAction -Execute 'powershell.exe' -Argument '-NoProfile -ExecutionPolicy Bypass -File C:\Windows\Temp\vmfarm-Install-Updates.ps1'
                $pri = New-ScheduledTaskPrincipal -UserId 'SYSTEM' -LogonType ServiceAccount -RunLevel Highest
                $set = New-ScheduledTaskSettingsSet -ExecutionTimeLimit ([TimeSpan]::Zero)
                Register-ScheduledTask -TaskName 'vmfarm-wu' -Action $act -Principal $pri -Settings $set -Force | Out-Null
                Start-ScheduledTask -TaskName 'vmfarm-wu'
            }
        } finally { Remove-PSSession $s }
        $deadline = (Get-Date).AddSeconds($RoundTimeoutSec); $state = $null
        while ((Get-Date) -lt $deadline) {
            Start-Sleep -Seconds 20
            try { $state = Invoke-Command -VMName $Name -Credential $cred -ErrorAction Stop { if (Test-Path C:\vmfarm-wu.done) { (Get-Content C:\vmfarm-wu.done -Raw).Trim() } } } catch { }
            if ($state) { break }
        }
        Write-Host "[$Name] update round $round -> $state"
        if (-not $state) { throw "update round $round timed out on $Name" }
        if ($state -like 'error*') { throw "update failed on ${Name}: $state" }
        if ($state -eq 'done') { return }
        if ($state -eq 'reboot') {
            # No -Wait: applying an LCU at boot takes far longer than its timeout.
            Restart-VM -Name $Name -Force
            Start-Sleep -Seconds 60
            Wait-FarmGuest -Name $Name -TimeoutSec 3600 | Out-Null
        }
    }
}

# Run a script in the guest's INTERACTIVE desktop session (the autologon user,
# elevated), wait for it, and return its exit code. PowerShell Direct itself is
# a non interactive service logon, so a scheduled task bound to the logged on
# user is what puts the process on the visible desktop. The wrapper raises the
# priority back to Normal: Task Scheduler starts tasks at BelowNormal, and
# children inherit that, which fails timing suites.
#   -GuestScript : path INSIDE the guest
#   -WorkDir     : guest directory for out.log, err.log, exit.txt
function Start-FarmDesktopJob {
    param(
        [Parameter(Mandatory)] [System.Management.Automation.Runspaces.PSSession]$Session,
        [Parameter(Mandatory)] [string]$GuestScript,
        [Parameter(Mandatory)] [string]$WorkDir,
        [string]$Arguments = '',
        [string]$TaskName = ('vmfarm-' + [guid]::NewGuid().ToString('N').Substring(0, 8)),
        [hashtable]$Environment = @{},
        # Leave stdout on the console (the sweep runner): its own logs are the output.
        [switch]$NoRedirect
    )
    Invoke-Command -Session $Session -ArgumentList $GuestScript, $WorkDir, $Arguments, $TaskName, $Environment, ([bool]$NoRedirect) -ScriptBlock {
        param($script, $work, $argline, $task, $envs, $noredir)
        $redir = if ($noredir) { '' } else { "> '$work\out.log' 2> '$work\err.log'" }
        New-Item -ItemType Directory -Force $work | Out-Null
        Remove-Item (Join-Path $work 'exit.txt') -Force -ErrorAction SilentlyContinue
        $envLines = ($envs.GetEnumerator() | ForEach-Object { "`$env:{0} = '{1}'" -f $_.Key, ($_.Value -replace "'", "''") }) -join "`r`n"
        $wrap = @"
`$ErrorActionPreference = 'Continue'
try { (Get-Process -Id `$PID).PriorityClass = 'Normal' } catch { }
$envLines
`$env:Path = [Environment]::GetEnvironmentVariable('Path','Machine') + ';' + [Environment]::GetEnvironmentVariable('Path','User')
if (`$env:PSMUX_VMFARM_PREPEND) { `$env:Path = `$env:PSMUX_VMFARM_PREPEND + ';' + `$env:Path }
Set-Location '$work'
Set-Content -Path '$work\started.txt' -Value (Get-Date -Format o)
`$code = 1
try {
    & pwsh -NoProfile -ExecutionPolicy Bypass -File '$script' $argline $redir
    `$code = `$LASTEXITCODE
} catch { Add-Content '$work\err.log' "`$_"; `$code = 99 }
Set-Content -Path '$work\exit.txt' -Value `$code
"@
        $wrapPath = Join-Path $work 'wrap.ps1'
        Set-Content -Path $wrapPath -Value $wrap -Encoding UTF8
        $user = "$env:COMPUTERNAME\$env:USERNAME"
        $pwsh = 'C:\Program Files\PowerShell\7\pwsh.exe'
        $act = New-ScheduledTaskAction -Execute $pwsh -Argument "-NoProfile -ExecutionPolicy Bypass -File `"$wrapPath`"" -WorkingDirectory $work
        $pri = New-ScheduledTaskPrincipal -UserId $user -LogonType Interactive -RunLevel Highest
        $set = New-ScheduledTaskSettingsSet -ExecutionTimeLimit ([TimeSpan]::Zero) -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -MultipleInstances Parallel
        Register-ScheduledTask -TaskName $task -Action $act -Principal $pri -Settings $set -Force | Out-Null
        Start-ScheduledTask -TaskName $task
        $task
    }
}

# The guest side of a VM job's heartbeat: what the run in WorkDir is doing.
# Reads, in order: WorkDir\progress.log (a script may write the
# run_all_tests line format there: "[time] TOTAL n", "[time] START name",
# "[time] PASS name" / FAIL / SKIP / TIMEOUT / ERROR; Invoke-InVM passes its
# path as PSMUX_FARM_PROGRESS), else the newest run_all_tests progress.log
# under the guest's %TEMP%\psmux-test-logs written since the job started,
# else the suite logs in WorkDir (one <name>.log per suite, the newest is the
# one running; WorkDir\total.txt may hold the planned count).
$script:FarmGuestProgress = {
    param($w, $tn, $startUtc)
    $f = Join-Path $w 'exit.txt'
    $o = @{ Code = $null; State = $null; Last = $null; Newest = $null; Quiet = $null; Files = 0; Bytes = [long]0; P = $null }
    if (Test-Path $f) { $o.Code = (Get-Content $f -Raw).Trim() }
    if ($tn) { $t = Get-ScheduledTask -TaskName $tn -ErrorAction SilentlyContinue
        if ($t) { $o.State = [string]$t.State; $o.Last = ($t | Get-ScheduledTaskInfo).LastTaskResult } }
    $all = @(Get-ChildItem $w -Recurse -File -ErrorAction SilentlyContinue)
    $pf = Join-Path $w 'progress.log'
    if (-not (Test-Path $pf)) {
        $pf = Get-ChildItem (Join-Path $env:TEMP 'psmux-test-logs') -Recurse -Filter progress.log -ErrorAction SilentlyContinue |
            Where-Object { $_.LastWriteTimeUtc -gt $startUtc } | Sort-Object LastWriteTime | Select-Object -Last 1 | ForEach-Object FullName
        if ($pf) { $all += Get-Item $pf }
    }
    $n = $all | Sort-Object LastWriteTime | Select-Object -Last 1
    if ($n) { $o.Newest = $n.Name; $o.Quiet = [int]((Get-Date) - $n.LastWriteTime).TotalSeconds; $o.Files = $all.Count }
    # A log another process holds open keeps the time of its last close, so a
    # busy run looked quiet (r30-ab2: STALL while it printed every minute).
    # The length read through a handle is the real one.
    foreach ($l in $all | Where-Object Extension -eq '.log') {
        try { $h = [IO.File]::Open($l.FullName, 'Open', 'Read', 'ReadWrite, Delete'); try { $o.Bytes += $h.Length } finally { $h.Close() } } catch { }
    }
    $P = [ordered]@{ source = ''; total = 0; done = 0; pass = 0; fail = 0; skip = 0; current = ''; currentSince = ''; started = ''; tail = @(); failed = @() }
    $tail = [System.Collections.Generic.List[string]]::new()
    if ($pf -and (Test-Path $pf)) {
        $P.source = $pf
        $lines = @()
        try { $fs = [IO.File]::Open($pf, 'Open', 'Read', 'ReadWrite'); try { $lines = [IO.StreamReader]::new($fs).ReadToEnd() -split "`r?`n" } finally { $fs.Close() } } catch { }
        foreach ($l in $lines) {
            if (-not $l) { continue }
            $ts = if ($l -match '^\[(\d{4}-\d\d-\d\d \d\d:\d\d:\d\d)') { $Matches[1] } else { '' }
            if ($ts -and -not $P.started) { $P.started = $ts }
            if ($l -match '\] TOTAL (\d+)') { $P.total = [int]$Matches[1] }
            elseif ($l -match '\] Shard \d+/\d+: (\d+) suites') { $P.total = [int]$Matches[1] }
            elseif ($l -match '\] --- \[\d+/(\d+)\] Queuing') { if (-not $P.total) { $P.total = [int]$Matches[1] } }
            elseif ($l -match '\] START (\S+)') { $P.current = $Matches[1]; $P.currentSince = $ts; $tail.Add("$($ts.Substring([math]::Max(0,$ts.Length-8))) START $($Matches[1])") }
            elseif ($l -match '\] (PASS|FAIL|TIMEOUT|ERROR|SKIP)\s+(\S+)(.*)$' -and $l -notmatch 'killing process tree') {
                $st = $Matches[1]; $nm = $Matches[2]; $P.done++
                switch ($st) { 'PASS' { $P.pass++ } 'SKIP' { $P.skip++ } default { $P.fail++; $P.failed += "$nm ($st)" } }
                if ($P.current -eq $nm) { $P.current = ''; $P.currentSince = '' }
                $tail.Add("$($ts.Substring([math]::Max(0,$ts.Length-8))) $st $nm$($Matches[3])")
            }
            elseif ($l -match '\] HEARTBEAT (\S+) (\S+)') {
                $hb = "$($ts.Substring([math]::Max(0,$ts.Length-8))) HEARTBEAT $($Matches[1]) $($Matches[2])"
                if ($tail.Count -and $tail[$tail.Count - 1] -match ' HEARTBEAT ') { $tail[$tail.Count - 1] = $hb } else { $tail.Add($hb) }
            }
        }
    } else {
        $P.source = 'suite logs'
        $tf = Join-Path $w 'total.txt'
        if (Test-Path $tf) { $P.total = [int]((Get-Content $tf -Raw).Trim()) }
        $logs = @(Get-ChildItem $w -File -Filter '*.log' -ErrorAction SilentlyContinue |
            Where-Object { $_.Name -notin 'out.log', 'err.log', 'unit.log' } | Sort-Object LastWriteTime, Name)
        $running = if ($o.Code -eq $null -or "$($o.Code)" -eq '') { $logs | Select-Object -Last 1 } else { $null }
        if ($logs.Count) { $P.started = $logs[0].CreationTime.ToString('yyyy-MM-dd HH:mm:ss') }
        foreach ($lg in $logs) {
            $nm = $lg.BaseName
            if ($running -and $lg.FullName -eq $running.FullName) { $P.current = $nm; $P.currentSince = $lg.CreationTime.ToString('yyyy-MM-dd HH:mm:ss'); $tail.Add("$($lg.CreationTime.ToString('HH:mm:ss')) START $nm"); continue }
            $txt = try { Get-Content $lg.FullName -Raw -ErrorAction Stop } catch { '' }
            $pc = $null; $fc = $null
            $m = [regex]::Matches("$txt", '(?i)(\d+)\s+passed,\s*(\d+)\s+failed')
            if ($m.Count) { $pc = [int]$m[$m.Count-1].Groups[1].Value; $fc = [int]$m[$m.Count-1].Groups[2].Value }
            else {
                $a = [regex]::Matches("$txt", '(?i)Passed:\s*(\d+)'); $b = [regex]::Matches("$txt", '(?i)Failed:\s*(\d+)')
                if ($a.Count) { $pc = [int]$a[$a.Count-1].Groups[1].Value }
                if ($b.Count) { $fc = [int]$b[$b.Count-1].Groups[1].Value }
            }
            $P.done++
            $st = if ($fc) { 'FAIL' } else { 'PASS' }
            if ($fc) { $P.fail++; $P.failed += "$nm ($fc failed)" } else { $P.pass++ }
            $cnt = if ($null -ne $pc -or $null -ne $fc) { " ($([int]$pc)P/$([int]$fc)F)" } else { '' }
            $tail.Add("$($lg.LastWriteTime.ToString('HH:mm:ss')) $st $nm$cnt")
        }
    }
    $P.tail = @($tail | Select-Object -Last 60)
    $P.failed = @($P.failed | Select-Object -Last 40)
    $o.P = $P
    $o
}

function Wait-FarmDesktopJob {
    param(
        [Parameter(Mandatory)] [System.Management.Automation.Runspaces.PSSession]$Session,
        [Parameter(Mandatory)] [string]$WorkDir,
        [string]$TaskName,
        [int]$TimeoutSec = 3600,
        # Heartbeat: with -Job the job's status carries the run's live
        # progress (FarmGuestProgress: done/total, pass/fail, the test running
        # now and since when, the last result lines), refreshed every 5 s, for
        # the progress window. A run whose files stay quiet for -StallSec is a
        # STALL: its status line says so and one line goes to
        # status\farm-events.log (a Monitor tails it). Results only reach the
        # host when a run ends, so without this a busy run and a hung one
        # looked the same (r28-cursorsw-fix2, 16:10).
        [string]$Job = '',
        [string]$VM = '',
        [string]$What = 'running',
        [int]$StallSec = 600
    )
    $deadline = (Get-Date).AddSeconds($TimeoutSec)
    $t0 = Get-Date
    $startUtc = $t0.ToUniversalTime().AddMinutes(-1)
    $nextBeat = Get-Date
    $stalled = $false
    $bytes = [long]-1; $grew = $t0
    $events = Join-Path $env:USERPROFILE '.psmux-test-data\status\farm-events.log'
    while ((Get-Date) -lt $deadline) {
        $r = Invoke-Command -Session $Session -ArgumentList $WorkDir, $TaskName, $startUtc -ScriptBlock $script:FarmGuestProgress
        if ($null -ne $r.Code -and "$($r.Code)" -ne '') { return [int]$r.Code }
        if ($r.Bytes -ne $bytes) { $bytes = $r.Bytes; $grew = Get-Date }
        if ($null -ne $r.Quiet) { $r.Quiet = [math]::Min([int]$r.Quiet, [int]((Get-Date) - $grew).TotalSeconds) }
        if ($Job -and (Get-Date) -ge $nextBeat) {
            $nextBeat = (Get-Date).AddSeconds(5)
            $P = $r.P
            if ($P) { $P.quiet = $r.Quiet; $P.newest = $r.Newest; $P.jobStarted = $t0.ToString('s') }
            if ($null -ne $r.Quiet -and $r.Quiet -ge $StallSec) {
                Set-FarmJobStatus -Job $Job -VM $VM -What ("STALL: no output for {0} min (last {1})" -f [int]($r.Quiet / 60), $r.Newest) -Progress $P
                if (-not $stalled) {
                    $stalled = $true
                    $line = "[{0}] STALL {1} on {2}: no output for {3} s, last file {4}" -f (Get-Date -Format 'yyyy-MM-dd HH:mm:ss'), $Job, $VM, $r.Quiet, $r.Newest
                    Write-Warning $line
                    try { Add-Content -Path $events -Value $line -ErrorAction Stop } catch { }
                }
            } else {
                if ($stalled) {
                    $stalled = $false
                    try { Add-Content -Path $events -Value ("[{0}] RESUMED {1} on {2}" -f (Get-Date -Format 'yyyy-MM-dd HH:mm:ss'), $Job, $VM) } catch { }
                }
                Set-FarmJobStatus -Job $Job -VM $VM -What $What -Progress $P
            }
        }
        # The wrapper itself died (it writes exit.txt last): say so instead of
        # waiting out the whole timeout.
        if ($r.State -eq 'Ready' -and ((Get-Date) - $t0).TotalSeconds -gt 15) {
            Start-Sleep -Seconds 2
            $again = Invoke-Command -Session $Session -ArgumentList $WorkDir { param($w) $f = Join-Path $w 'exit.txt'; if (Test-Path $f) { (Get-Content $f -Raw).Trim() } }
            if ($again) { return [int]$again }
            Write-Warning ("the desktop task ended without writing exit.txt (task result 0x{0:X8})" -f $r.Last)
            return 98
        }
        Start-Sleep -Seconds 3
    }
    return $null
}

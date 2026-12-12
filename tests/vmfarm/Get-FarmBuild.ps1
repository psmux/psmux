<#
.SYNOPSIS
Return a folder holding psmux.exe, tmux.exe and pmux.exe built from one commit,
building it only if no one has built that commit yet.

.DESCRIPTION
Every caller asking for the same commit gets the same binaries. Builds are
cached in %USERPROFILE%\.psmux-test-data\vmfarm\builds\<sha12>\ and run one at
a time under the machine wide mutex Global\psmux-farm-build, in one fixed
checkout (builds\src) with one shared target folder (builds\target), so:

  * five agents testing master compile master once, not five times
    (the release profile has lto = true and codegen-units = 1, so each
    redundant build costs minutes of every core);
  * a caller that arrives while the build is running waits for it and then
    takes the cached result instead of compiling again;
  * the target folder is incremental across commits and never grows per agent.

A worktree with uncommitted changes to tracked files is built only with
-AllowDirty: its `git diff HEAD` is applied to the build checkout and the
cache key becomes <sha12>-<diffhash8>. Untracked files are never included:
commit them.

The live job status (status\jobs\<job>.json, shown by Show-SweepDashboard)
says whether the build is queued behind another, compiling, or cached.

Writes the bin folder path to the pipeline; all other output goes to the host.

.EXAMPLE
$bin = .\Get-FarmBuild.ps1                       # HEAD of this repo
$bin = .\Get-FarmBuild.ps1 -Ref master
$bin = .\Get-FarmBuild.ps1 -Path ..\..\..\psmux-r26-1161 -AllowDirty -Job r26-1161
#>
[CmdletBinding()]
param(
    # A commit, branch or tag. Default: HEAD of -Path.
    [string]$Ref = 'HEAD',
    # The repository or worktree to resolve -Ref in (and take the diff from).
    [string]$Path = (Resolve-Path (Join-Path $PSScriptRoot '..\..')).Path,
    [switch]$AllowDirty,
    # Label for the live status board.
    [string]$Job = '',
    [int]$TimeoutMinutes = 90,
    # Keep this many cached builds; older ones are deleted after a new build.
    [int]$Keep = 12
)
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'FarmCommon.ps1')

$root = Join-Path $env:USERPROFILE '.psmux-test-data\vmfarm\builds'
New-Item -ItemType Directory -Force $root | Out-Null
if (-not $Job) { $Job = "build-$PID" }

$sha = (git -C $Path rev-parse --verify "$Ref^{commit}").Trim()
if ($LASTEXITCODE -ne 0 -or -not $sha) { throw "cannot resolve $Ref in $Path" }
$key = $sha.Substring(0, 12)
$patch = $null
if ($Ref -eq 'HEAD') {
    $dirty = git -C $Path status --porcelain --untracked-files=no
    if ($dirty) {
        if (-not $AllowDirty) { throw "$Path has uncommitted changes to tracked files; commit them or pass -AllowDirty" }
        $patch = Join-Path $root "patch-$PID.diff"
        git -C $Path diff HEAD --binary "--output=$patch"
        $key += '-' + (Get-FileHash $patch -Algorithm SHA256).Hash.Substring(0, 8).ToLower()
    }
}
$out = Join-Path $root $key

function Test-Built([string]$d) { (Test-Path (Join-Path $d 'build.json')) -and (Test-Path (Join-Path $d 'psmux.exe')) }

# The product depends only on the build inputs, not on tests, docs, CI or
# packaging. Hash the git tree of everything else, so a commit that changes
# only tests (a new suite, farm tooling) reuses the build of its parent
# instead of a full LTO rebuild. The reused binary reports the older commit
# in `psmux -V`; build.json records both.
$nonInputs = '^(tests|tests-rs|docs|\.github|scripts|installer|choco-pkg|scoop|packages|docker|examples|website)/|\.md$'
$tree = git -C $Path ls-tree -r $sha | Where-Object { ($_ -split "`t", 2)[1] -notmatch $nonInputs }
$inputs = [Convert]::ToHexString([Security.Cryptography.SHA256]::HashData([Text.Encoding]::UTF8.GetBytes(($tree -join "`n")))).Substring(0, 16).ToLower()
if ($patch) {
    # Only the parts of the diff that touch build inputs matter.
    $touched = @(git -C $Path diff HEAD --name-only | Where-Object { $_ -notmatch $nonInputs })
    if ($touched.Count) { $inputs += '-' + $key.Split('-')[1] }
}
function Find-SameInputs {
    foreach ($d in Get-ChildItem $root -Directory -ErrorAction SilentlyContinue) {
        $bj = Join-Path $d.FullName 'build.json'
        if (-not (Test-Built $d.FullName)) { continue }
        try { if ((Get-Content $bj -Raw | ConvertFrom-Json).inputs -eq $inputs) { return $d.FullName } } catch { }
    }
    return $null
}

$hit = if (Test-Built $out) { $out } else { Find-SameInputs }
if ($hit) {
    Write-Host "build $key cached: $hit$(if ($hit -ne $out) { ' (same build inputs, only tests/docs differ)' })"
    if ($patch) { Remove-Item $patch -Force }
    (Get-Item $hit).LastWriteTime = Get-Date
    return $hit
}

$mutex = [Threading.Mutex]::new($false, 'Global\psmux-farm-build')
$held = $false
try {
    $deadline = (Get-Date).AddMinutes($TimeoutMinutes)
    while (-not $held) {
        try { $held = $mutex.WaitOne(5000) } catch [Threading.AbandonedMutexException] { $held = $true }
        if ($held) { break }
        # The mutex is not first come first served: while we wait, other
        # callers' builds can take it ahead of us, and one of them may be the
        # build we need. Take it from the cache as soon as it exists instead
        # of waiting for the lock (r26: 1160 waited 20 min for a build that
        # was already done).
        $hit = if (Test-Built $out) { $out } else { Find-SameInputs }
        if ($hit) { Write-Host "build $key finished by another caller: $hit"; return $hit }
        $owner = Get-Content (Join-Path $root 'building.txt') -ErrorAction SilentlyContinue
        Set-FarmJobStatus -Job $Job -What "build $key queued behind: $owner"
        if ((Get-Date) -gt $deadline) { throw "build lock not free after $TimeoutMinutes min (held by: $owner)" }
    }
    # Someone may have built this exact key while we waited.
    $hit = if (Test-Built $out) { $out } else { Find-SameInputs }
    if ($hit) { Write-Host "build $key finished by another caller: $hit"; return $hit }

    Set-Content (Join-Path $root 'building.txt') "$key for $Job (pid $PID) since $(Get-Date -Format 'HH:mm:ss')"
    Set-FarmJobStatus -Job $Job -What "build $key compiling (cargo build --release)"

    $src = Join-Path $root 'src'
    $repo = (git -C $Path rev-parse --path-format=absolute --git-common-dir).Trim()
    if (-not (Test-Path (Join-Path $src '.git'))) {
        # A plain clone sharing objects with the main repo: no worktree entry,
        # so it never shows in `git worktree list` and cannot lock a branch.
        git clone --quiet --shared --no-checkout $repo $src
        if ($LASTEXITCODE) { throw 'clone of the build checkout failed' }
    }
    git -C $src fetch --quiet $repo $sha
    if ($LASTEXITCODE) { throw "fetch of $sha into the build checkout failed" }
    git -C $src checkout --quiet --force --detach $sha
    git -C $src clean -fdq
    if ($patch) {
        git -C $src apply --binary $patch
        if ($LASTEXITCODE) { throw "the worktree diff does not apply to $sha" }
    }

    $target = Join-Path $root 'target'
    $log = Join-Path $root "build-$key.log"
    $t0 = Get-Date
    $env:CARGO_TARGET_DIR = $target
    Push-Location $src
    try {
        # Below normal, so the host and the VMs' own work stay responsive.
        $p = Start-Process cargo -ArgumentList 'build', '--release', '--bins' -NoNewWindow -PassThru `
            -RedirectStandardError $log -RedirectStandardOutput "$log.out"
        try { $p.PriorityClass = 'BelowNormal' } catch { }
        $p.WaitForExit()
        $rc = $p.ExitCode
    } finally { Pop-Location; Remove-Item Env:CARGO_TARGET_DIR }
    if ($rc -ne 0) { Get-Content $log -Tail 30 | Write-Host; throw "cargo build failed for $key (log $log)" }

    $tmp = "$out.tmp-$PID"
    New-Item -ItemType Directory -Force $tmp | Out-Null
    foreach ($b in 'psmux.exe', 'tmux.exe', 'pmux.exe') { Copy-Item (Join-Path $target "release\$b") $tmp }
    # The symbols, so a stack walk in a guest (tests\thread_wakes.cs) names
    # psmux functions instead of offsets. The next build overwrites target.
    $pdb = Join-Path $target 'release\psmux.pdb'
    if (Test-Path $pdb) { Copy-Item $pdb $tmp }
    [ordered]@{ sha = $sha; key = $key; inputs = $inputs; ref = $Ref; dirty = [bool]$patch; from = $Path; by = $Job
        built = (Get-Date).ToString('s'); seconds = [int]((Get-Date) - $t0).TotalSeconds } |
        ConvertTo-Json | Set-Content (Join-Path $tmp 'build.json')
    if (Test-Path $out) { Remove-Item $out -Recurse -Force }
    Rename-Item $tmp $out
    Write-Host ("build {0} done in {1:n0} s: {2}" -f $key, ((Get-Date) - $t0).TotalSeconds, $out)

    # Keep the cache small (each build is three ~10 MB exes).
    Get-ChildItem $root -Directory | Where-Object { $_.Name -notin 'src', 'target' -and (Test-Path (Join-Path $_.FullName 'build.json')) } |
        Sort-Object LastWriteTime -Descending | Select-Object -Skip $Keep | Remove-Item -Recurse -Force
    Get-ChildItem $root -Filter 'build-*.log*' | Sort-Object LastWriteTime -Descending | Select-Object -Skip ($Keep * 2) | Remove-Item -Force
    return $out
} finally {
    if ($held) { Remove-Item (Join-Path $root 'building.txt') -ErrorAction SilentlyContinue; $mutex.ReleaseMutex() }
    $mutex.Dispose()
    if ($patch) { Remove-Item $patch -Force -ErrorAction SilentlyContinue }
    Clear-FarmJobStatus -Job $Job -OnlyIfWhatMatches '^build '
}

# Lint: no test script may define a helper function whose name is a built in
# PowerShell alias.
#
# PowerShell resolves an alias before a function of the same name, so a helper
# such as `function Kill($s) { ... }` is never called: `Kill $s` runs the kill
# alias (Stop-Process) instead, which errors without an Id, and the suite's
# cleanup silently does nothing. test_issue200_proof.ps1 leaked its sessions
# this way until 56600030. `lp` (Out-Printer) is an alias only in Windows
# PowerShell 5.1, so 5.1 aliases are checked too.
#
# Pure file scan: starts no psmux server and touches no session.
# Run: pwsh -NoProfile -ExecutionPolicy Bypass -File tests\test_no_alias_shadowed_helpers.ps1

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot

$aliases = @{}
foreach ($a in Get-Alias) { $aliases[$a.Name.ToLower()] = [string]$a.Definition }
# Aliases that exist in Windows PowerShell 5.1 but not in pwsh 7.
$ps51Only = 'asnp', 'cfs', 'curl', 'epsn', 'gsnp', 'gwmi', 'ipsn', 'ise', 'iwmi', 'lp', 'npssc',
    'rsnp', 'rujb', 'rwmi', 'sc', 'sujb', 'swmi', 'trcm', 'wget'
foreach ($a in $ps51Only) { if (-not $aliases.ContainsKey($a)) { $aliases[$a] = '(Windows PowerShell 5.1 alias)' } }

$files = Get-ChildItem -Path (Join-Path $root 'tests'), (Join-Path $root 'scripts') -Recurse -File -Include *.ps1, *.psm1 -EA SilentlyContinue
$pattern = '^\s*(?:function|filter)\s+(?:global:|script:|local:|private:)?([^\s\{\(]+)'
$bad = @()
foreach ($f in $files) {
    $n = 0
    foreach ($line in [IO.File]::ReadLines($f.FullName)) {
        $n++
        $m = [regex]::Match($line, $pattern)
        if (-not $m.Success) { continue }
        $name = $m.Groups[1].Value
        if ($aliases.ContainsKey($name.ToLower())) {
            $bad += "{0}:{1}: function {2} is shadowed by alias {2} -> {3}" -f $f.FullName.Substring($root.Length + 1), $n, $name, $aliases[$name.ToLower()]
        }
    }
}

Write-Host "Scanned $($files.Count) scripts"
if ($bad.Count -eq 0) {
    Write-Host '  [PASS] no helper function is shadowed by a built in alias' -ForegroundColor Green
    Write-Host "`nResults: 1 passed, 0 failed"
    exit 0
}
foreach ($b in $bad) { Write-Host "  [FAIL] $b" -ForegroundColor Red }
Write-Host "`nResults: 0 passed, $($bad.Count) failed"
exit 1

# Runs INSIDE a farm VM (elevated). Unpacks the portable Windows Terminal
# release zip (Microsoft.WindowsTerminal_<v>_x64.zip from github.com/microsoft/
# terminal releases, Authenticode checked on the host) to
# C:\Program Files\WindowsTerminal, where test_perf_vs_terminals.ps1 looks for
# wt.exe when the Store alias is missing. The eval images have no Store and no
# App Installer, so the msixbundle is not an option; the portable build runs
# unpackaged and keeps its settings under %LOCALAPPDATA%.
# Used by Install-Tools.ps1 and by Invoke-ShardedSweep.ps1's perf phase.
param([Parameter(Mandatory)] [string]$Zip)
$ErrorActionPreference = 'Stop'
$dest = 'C:\Program Files\WindowsTerminal'
$tmp = Join-Path $env:TEMP ("wtx_" + [guid]::NewGuid().ToString('N').Substring(0, 8))
Expand-Archive -Path $Zip -DestinationPath $tmp -Force
$inner = Get-ChildItem $tmp -Directory | Select-Object -First 1
$src = if ($inner -and (Test-Path (Join-Path $inner.FullName 'wt.exe'))) { $inner.FullName } else { $tmp }
if (Test-Path $dest) { Remove-Item $dest -Recurse -Force }
New-Item -ItemType Directory -Force $dest | Out-Null
Copy-Item (Join-Path $src '*') $dest -Recurse -Force
Remove-Item $tmp -Recurse -Force -ErrorAction SilentlyContinue
$sig = Get-AuthenticodeSignature (Join-Path $dest 'WindowsTerminal.exe')
if ($sig.Status -ne 'Valid') { throw "WindowsTerminal.exe signature is $($sig.Status)" }
"wt $((Get-Item (Join-Path $dest 'WindowsTerminal.exe')).VersionInfo.ProductVersion) in $dest"

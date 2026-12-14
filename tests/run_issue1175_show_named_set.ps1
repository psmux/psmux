# Runs the suites the #1175 named show -w change touches, one after another,
# and exits non zero if any failed. For a farm VM (Invoke-InVM -CopyIn).
$ErrorActionPreference = 'Continue'
$failed = 0
foreach ($suite in 'test_issue1175_show_window_named.ps1', 'test_issue1175_window_options.ps1',
    'test_issue648_window_scoped_options.ps1', 'test_issue586_show_option_alias.ps1', 'test_features3.ps1',
    'test_issue655_show_options_window_listing.ps1', 'test_issue559_family.ps1', 'test_showw_sendkeys_p.ps1') {
    Write-Host "##### $suite"
    $out = & pwsh -NoProfile -File (Join-Path $PSScriptRoot $suite) 2>&1 | Out-String
    $code = $LASTEXITCODE
    ($out -split "`r?`n") | Where-Object { $_ -match 'FAIL|Results|passed|failed|psmux:' } | ForEach-Object { "  $_" }
    Write-Host "##### $suite exit=$code"
    if ($code -ne 0) { $failed++ }
}
Write-Host "SUITES FAILED: $failed"
exit $failed

# #() commands reach cmd.exe the way a typed cmd line does (/S /C "<cmd>"
# verbatim). They used to be passed as one escaped argument, so quotes came
# back as \" and a nested cmd /c ended with a stray quote.
$ErrorActionPreference = "Continue"
$PSMUX = (Get-Command psmux -EA Stop).Source
$NS = "fmtq$PID"
$script:TestsPassed = 0
$script:TestsFailed = 0
function Write-Pass($msg) { Write-Host "  [PASS] $msg" -ForegroundColor Green; $script:TestsPassed++ }
function Write-Fail($msg) { Write-Host "  [FAIL] $msg" -ForegroundColor Red; $script:TestsFailed++ }

& $PSMUX -L $NS new-session -d -s q 2>&1 | Out-Null
for ($i = 0; $i -lt 40; $i++) { & $PSMUX -L $NS has-session -t q 2>$null; if ($LASTEXITCODE -eq 0) { break }; Start-Sleep -Milliseconds 250 }

Write-Host "`n=== #() quoting through cmd.exe ===" -ForegroundColor Cyan
$cases = @(
    @{ F = '#(echo "a b")';                                Want = '"a b"' },
    @{ F = '#(cmd /c echo a b)';                           Want = 'a b' },
    @{ F = '#("C:\Windows\System32\cmd.exe" /c echo q)';   Want = 'q' },
    @{ F = '#(echo x|findstr x)';                          Want = 'x' },
    @{ F = '#(echo %OS%)';                                 Want = 'Windows_NT' }
)
foreach ($c in $cases) {
    $o = (& $PSMUX -L $NS display-message -t q -p $c.F 2>&1 | Out-String).Trim()
    if ($o -ceq $c.Want) { Write-Pass "$($c.F) -> $o" } else { Write-Fail "$($c.F) -> [$o], want [$($c.Want)]" }
}

# The status line path (async worker) uses the same spawn.
& $PSMUX -L $NS set-option -t q -g status-right '#(cmd /c echo SR_OK)' 2>&1 | Out-Null
$ok = $false
for ($i = 0; $i -lt 40; $i++) {
    $v = (& $PSMUX -L $NS display-message -t q -p '#{T:status-right}' 2>&1 | Out-String).Trim()
    if ($v -eq 'SR_OK') { $ok = $true; break }
    Start-Sleep -Milliseconds 250
}
if ($ok) { Write-Pass "status-right #(cmd /c ...) expands to SR_OK" } else { Write-Fail "status-right expanded to [$v]" }

& $PSMUX -L $NS kill-server 2>&1 | Out-Null
Write-Host "`n  Passed: $($script:TestsPassed)  Failed: $($script:TestsFailed)"
exit $script:TestsFailed

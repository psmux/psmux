# Issue #1151: display-message -p turned control bytes into escapes (\v,
# \033, \035, \037, \177) while list-panes -F printed the same bytes raw, so a
# 0x1f separated record read back through display -p was one field.
#
# Measured on master 05764f18 (stdout bytes):
#   display-message -p "A<0x1f>B" => 41 5c 30 33 37 42 0a
#   list-panes      -F "A<0x1f>B" => 41 1f 42 0a
#
# tmux 3.6 and later print both raw: 5fd45b38 "Do not strvis output to
# terminal from commands." made cmdq_print_data pass parse = 1 to
# server_client_print, for display-message -p and list-* alike. A control
# client gets display -p through control_write(c, "%s", msg), raw as well.
# Window names are still cleaned when they are set (tmux.c clean_name).
#
# Isolation: own -L namespace and PSMUX_DATA_DIR; honours PSMUX_TEST_BIN.
$ErrorActionPreference = 'Continue'
$env:PSMUX_RUN_NOPAUSE = '1'
$PSMUX = if ($env:PSMUX_TEST_BIN) { $env:PSMUX_TEST_BIN } else { (Get-Command psmux -EA Stop).Source }
$script:Passed = 0; $script:Failed = 0
function Write-Pass($m) { Write-Host "  [PASS] $m" -ForegroundColor Green; $script:Passed++ }
function Write-Fail($m) { Write-Host "  [FAIL] $m" -ForegroundColor Red; $script:Failed++ }
foreach ($v in 'PSMUX_SESSION','PSMUX_SESSION_NAME','PSMUX_PANE','TMUX','TMUX_PANE','PSMUX','SHELL') { Remove-Item "env:$v" -EA SilentlyContinue }

$origData = $env:PSMUX_DATA_DIR
$tag = [Guid]::NewGuid().ToString('N').Substring(0, 8)
$work = Join-Path $env:TEMP "psmux-i1151-$tag"
New-Item -ItemType Directory -Force $work | Out-Null
$env:PSMUX_DATA_DIR = Join-Path $work 'data'
New-Item -ItemType Directory -Force $env:PSMUX_DATA_DIR | Out-Null
$NS = "i1151$tag"

# stdout of one psmux call as raw bytes (hex, '-' joined, trailing newline cut).
function RawHex([string[]]$a) {
    $psi = [System.Diagnostics.ProcessStartInfo]::new($PSMUX)
    foreach ($x in @('-L', $NS) + $a) { $psi.ArgumentList.Add($x) }
    $psi.RedirectStandardOutput = $true; $psi.UseShellExecute = $false
    $p = [System.Diagnostics.Process]::Start($psi)
    $ms = [System.IO.MemoryStream]::new(); $p.StandardOutput.BaseStream.CopyTo($ms); $p.WaitForExit()
    $b = [System.Collections.Generic.List[byte]]::new($ms.ToArray())
    while ($b.Count -gt 0 -and ($b[$b.Count - 1] -eq 10 -or $b[$b.Count - 1] -eq 13)) { $b.RemoveAt($b.Count - 1) }
    return [BitConverter]::ToString($b.ToArray())
}
function Expect([string]$label, [string]$got, [string]$want) {
    if ($got -ceq $want) { Write-Pass "${label}: $got" } else { Write-Fail "${label}: $got, want $want" }
}

try {
    & $PSMUX -L $NS new-session -d -s s -x 120 -y 30
    for ($i = 0; $i -lt 60; $i++) { & $PSMUX -L $NS has-session -t s 2>$null; if ($LASTEXITCODE -eq 0) { break }; Start-Sleep -Milliseconds 250 }
    Start-Sleep -Seconds 2

    Write-Host "`n=== #1151 display-message -p prints control bytes raw, like list-panes -F ===" -ForegroundColor Cyan
    foreach ($b in 0x09, 0x0b, 0x1b, 0x1d, 0x1e, 0x1f, 0x7f) {
        $f = "A$([char]$b)B"
        $want = '41-{0:X2}-42' -f $b
        $d = RawHex @('display-message', '-p', '-t', 's', $f)
        $l = RawHex @('list-panes', '-t', 's', '-F', $f)
        Expect ('display -p  0x{0:x2}' -f $b) $d $want
        Expect ('list-panes  0x{0:x2}' -f $b) $l $want
    }

    # A CR in an argument is carried to the server as the two characters \r
    # (the command line transport), for every command alike, so the check is
    # that display -p and list-panes -F agree, not a specific byte.
    $d = RawHex @('display-message', '-p', '-t', 's', "A$([char]13)B")
    $l = RawHex @('list-panes', '-t', 's', '-F', "A$([char]13)B")
    Expect 'display -p 0x0d prints what list-panes -F prints' $d $l

    Write-Host "`n=== the reporter's 0x1f separated record splits into its fields ===" -ForegroundColor Cyan
    $US = [char]0x1f
    $psi = [System.Diagnostics.ProcessStartInfo]::new($PSMUX)
    foreach ($x in '-L', $NS, 'display-message', '-p', '-t', 's', "#{session_name}$US#{window_index}$US#{pane_index}") { $psi.ArgumentList.Add($x) }
    $psi.RedirectStandardOutput = $true; $psi.UseShellExecute = $false
    $psi.StandardOutputEncoding = [Text.UTF8Encoding]::new($false)
    $p = [System.Diagnostics.Process]::Start($psi); $rec = $p.StandardOutput.ReadToEnd().TrimEnd("`r", "`n"); $p.WaitForExit()
    $fields = $rec.Split($US)
    if ($fields.Count -eq 3 -and $fields[0] -eq 's') { Write-Pass "record splits into 3 fields: $($fields -join ' | ')" }
    else { Write-Fail "record split into $($fields.Count) field(s): [$rec]" }

    Write-Host "`n=== variables carrying control bytes ===" -ForegroundColor Cyan
    & $PSMUX -L $NS set-option -g '@i1151' "x$([char]0x1b)y" 2>&1 | Out-Null
    Expect 'display -p #{@i1151}' (RawHex @('display-message', '-p', '-t', 's', '#{@i1151}')) '78-1B-79'
    Expect 'list-panes #{@i1151}' (RawHex @('list-panes', '-t', 's', '-F', '#{@i1151}')) '78-1B-79'

    Write-Host "`n=== window names are still cleaned when set (tmux clean_name) ===" -ForegroundColor Cyan
    & $PSMUX -L $NS rename-window -t 's:0' "w$([char]0x1b)z" 2>&1 | Out-Null
    Start-Sleep -Milliseconds 700
    Expect 'display -p #{window_name}' (RawHex @('display-message', '-p', '-t', 's:0', '#{window_name}')) '77-5C-30-33-33-7A'
    Expect 'list-windows #{window_name}' (RawHex @('list-windows', '-t', 's', '-F', '#{window_name}')) '77-5C-30-33-33-7A'

    Write-Host "`n=== control mode (-CC) display-message -p ===" -ForegroundColor Cyan
    $psi = [System.Diagnostics.ProcessStartInfo]::new($PSMUX, "-L $NS -CC attach -t s")
    $psi.UseShellExecute = $false; $psi.CreateNoWindow = $true
    $psi.RedirectStandardInput = $true; $psi.RedirectStandardOutput = $true; $psi.RedirectStandardError = $true
    $cc = [System.Diagnostics.Process]::Start($psi)
    $ccOut = [System.IO.MemoryStream]::new()
    $copy = $cc.StandardOutput.BaseStream.CopyToAsync($ccOut)
    Start-Sleep -Seconds 2
    $cc.StandardInput.Write("display-message -p 'CC$([char]0x1f)1151'`n"); $cc.StandardInput.Flush()
    $hex = ''
    for ($i = 0; $i -lt 40; $i++) {
        Start-Sleep -Milliseconds 150
        $hex = [BitConverter]::ToString($ccOut.ToArray())
        if ($hex -match '43-43-(1F|5C-30-33-37)-31-31-35-31') { break }
    }
    if ($hex -match '43-43-1F-31-31-35-31') { Write-Pass 'control mode display -p prints 0x1f raw (tmux control_write)' }
    elseif ($hex -match '43-43-5C-30-33-37-31-31-35-31') { Write-Fail 'control mode display -p printed CC\0371151 (escaped)' }
    else { Write-Fail 'control mode display -p answer not seen' }
    try { $cc.StandardInput.Close() } catch {}
    if (-not $cc.WaitForExit(3000)) { try { $cc.Kill() } catch {} }
} finally {
    & $PSMUX -L $NS kill-server 2>&1 | Out-Null
    $env:PSMUX_DATA_DIR = $origData
    Start-Sleep -Milliseconds 500
    Remove-Item -Recurse -Force $work -EA SilentlyContinue
}
Write-Host "`nResults: $script:Passed passed, $script:Failed failed"
if ($script:Failed -gt 0) { exit 1 }
exit 0

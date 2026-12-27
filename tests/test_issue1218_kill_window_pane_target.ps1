# Issue #1218: kill-window -t %N ends the window that holds pane %N.
#
# The pane half of the target was dropped, so `kill-window -t %5` ended the
# CURRENT window, whatever window %5 was in.
#
# Expected values are what tmux 3.4 does with the same commands (measured in
# WSL): the pane's window goes, an unknown pane is "can't find pane: %99" with
# exit 1 and nothing killed, `-a` keeps the pane's window and ends the others.
#
# The command line, a raw connection, source-file, a hook, a key binding and
# the command prompt are covered: they reach the server in different ways.
# Everything runs in a namespace of its own. Run it again with
# PSMUX_SERVER_MODE=shared for the shared server. PSMUX_BIN or PSMUX_TEST_BIN
# names another binary.

$ErrorActionPreference = 'Continue'
$PSMUX = if ($env:PSMUX_BIN) { $env:PSMUX_BIN } elseif ($env:PSMUX_TEST_BIN) { $env:PSMUX_TEST_BIN } else { (Get-Command psmux -EA Stop).Source }
$script:TestsPassed = 0; $script:TestsFailed = 0
function Write-Pass($m) { Write-Host "  [PASS] $m" -ForegroundColor Green; $script:TestsPassed++ }
function Write-Fail($m) { Write-Host "  [FAIL] $m" -ForegroundColor Red; $script:TestsFailed++ }

foreach ($n in 'PSMUX_SESSION_NAME', 'PSMUX_SESSION', 'PSMUX_PANE', 'TMUX', 'TMUX_PANE') { Remove-Item "Env:$n" -EA SilentlyContinue }
$dataDir = if ($env:PSMUX_DATA_DIR) { $env:PSMUX_DATA_DIR } else { "$env:USERPROFILE\.psmux" }
$NS = "i1218-" + [guid]::NewGuid().ToString('N').Substring(0, 6)
$conf = Join-Path ([IO.Path]::GetTempPath()) "$NS.conf"
$srcFile = "$conf.src"
$inj = Join-Path ([IO.Path]::GetTempPath()) "$NS-inj.exe"
$savedConfig = $env:PSMUX_CONFIG_FILE
Set-Content $conf "set -g automatic-rename off`nset -g allow-rename off" -Encoding ascii
$env:PSMUX_CONFIG_FILE = $conf
Write-Host "binary: $PSMUX, server mode: $(if ($env:PSMUX_SERVER_MODE) { $env:PSMUX_SERVER_MODE } else { 'default' })" -ForegroundColor Cyan

function PX {
    $o = (& $PSMUX -L $NS @args 2>&1 | ForEach-Object { "$_" }) -join "`n"
    @{ out = $o.Trim(); rc = $LASTEXITCODE }
}
function Names([string]$s) { ((PX list-windows -t $s -F '#{window_name}#{?window_active,*,}').out -split "`n") -join ' ' }
function PaneOf([string]$s, [string]$w) {
    foreach ($l in (PX list-panes -s -t $s -F '#{window_name} #{pane_id}').out -split "`n") { if ($l -match "^$w (%\d+)$") { return $Matches[1] } }
}
# A session with windows z1 (current), z2 (two panes), z3 and z4.
$script:n = 0
function New-Fixture {
    $s = "s$($script:n)"; $script:n++
    PX new-session -d -s $s -n z1 -x 100 -y 30 | Out-Null
    foreach ($w in 'z2', 'z3', 'z4') { PX new-window -d -t "${s}:" -n $w | Out-Null }
    PX split-window -d -t "${s}:z2" | Out-Null
    for ($i = 0; $i -lt 60 -and (Names $s) -ne 'z1* z2 z3 z4'; $i++) { Start-Sleep -Milliseconds 100 }
    if ((Names $s) -ne 'z1* z2 z3 z4') { Write-Fail "setup of ${s}: [$(Names $s)]" }
    $s
}
function Wait-Names([string]$label, [string]$s, [string]$want) {
    for ($i = 0; $i -lt 30 -and (Names $s) -cne $want; $i++) { Start-Sleep -Milliseconds 100 }
    $got = Names $s
    if ($got -ceq $want) { Write-Pass "$label -> [$got]" } else { Write-Fail "$label -> [$got], tmux: [$want]" }
}
function Expect-Error([string]$label, $r, [string]$want) {
    if ($r.rc -eq 1 -and $r.out.Contains($want)) { Write-Pass "$label -> rc=1 [$($r.out)]" }
    else { Write-Fail "$label -> rc=$($r.rc) [$($r.out)], tmux: rc=1 [$want]" }
}

try {
    Write-Host "`n--- 1. command line ---" -ForegroundColor Yellow
    $s = New-Fixture
    $r = PX kill-window -t (PaneOf $s 'z3')
    Wait-Names 'kill-window -t %pane of z3' $s 'z1* z2 z4'
    if ($r.rc -eq 0 -and $r.out -eq '') { Write-Pass 'exit 0, no output' } else { Write-Fail "rc=$($r.rc) [$($r.out)]" }
    Expect-Error 'unknown pane' (PX kill-window -t '%9999') "can't find pane: %9999"
    Wait-Names 'an unknown pane kills nothing' $s 'z1* z2 z4'
    Expect-Error '-a with an unknown pane' (PX kill-window -a -t '%9999') "can't find pane: %9999"
    Wait-Names '-a with an unknown pane kills nothing' $s 'z1* z2 z4'
    PX killw -t (PaneOf $s 'z2') | Out-Null
    Wait-Names 'killw -t %pane of a split window ends the whole window' $s 'z1* z4'
    PX kill-window -a -t (PaneOf $s 'z4') | Out-Null
    Wait-Names '-a keeps the window of the pane' $s 'z4*'

    Write-Host "`n--- 2. the other targets ---" -ForegroundColor Yellow
    $s = New-Fixture
    PX kill-window -t "${s}:+" | Out-Null
    Wait-Names 'kill-window -t s:+ ends the next window' $s 'z1* z3 z4'
    PX kill-window -t "${s}:z4" | Out-Null
    Wait-Names 'by name' $s 'z1* z3'
    Expect-Error 'unknown name' (PX kill-window -t "${s}:nosuch") "can't find window: nosuch"
    Expect-Error 'unknown pane index' (PX kill-window -t "${s}:z3.9") "can't find pane: 9"
    Wait-Names 'neither kills anything' $s 'z1* z3'
    PX kill-window -t $s | Out-Null
    Wait-Names 'no window part: the current window' $s 'z3*'

    Write-Host "`n--- 3. raw connection ---" -ForegroundColor Yellow
    $s = New-Fixture
    $p = PaneOf $s 'z3'
    $base = Join-Path $dataDir "${NS}__$s"
    $tcp = [Net.Sockets.TcpClient]::new('127.0.0.1', [int](Get-Content "$base.port" -Raw).Trim())
    $tcp.ReceiveTimeout = 5000
    $st = $tcp.GetStream()
    $bytes = [Text.Encoding]::ASCII.GetBytes("AUTH $((Get-Content "$base.key" -Raw).Trim())`nTARGET ${s}`nkill-window -t $p`n")
    $st.Write($bytes, 0, $bytes.Length)
    try { $null = [IO.StreamReader]::new($st).ReadToEnd() } catch {}
    $tcp.Close()
    Wait-Names 'kill-window -t %pane sent to the socket' $s 'z1* z2 z4'

    Write-Host "`n--- 4. commands the server runs itself ---" -ForegroundColor Yellow
    $s = New-Fixture
    Set-Content $srcFile "kill-window -t $(PaneOf $s 'z3')" -Encoding ascii
    PX source-file -t "${s}:" $srcFile | Out-Null
    Wait-Names 'source-file' $s 'z1* z2 z4'
    PX set-hook -t $s after-rename-window "kill-window -t $(PaneOf $s 'z4')" | Out-Null
    PX rename-window -t "${s}:z1" zz | Out-Null
    Wait-Names 'a hook' $s 'zz* z2'

    Write-Host "`n--- 5. key binding and command prompt of an attached client ---" -ForegroundColor Yellow
    $s = New-Fixture
    PX bind-key -T prefix K kill-window -t (PaneOf $s 'z3') | Out-Null
    & "$env:WINDIR\Microsoft.NET\Framework64\v4.0.30319\csc.exe" /nologo /optimize /out:$inj (Join-Path $PSScriptRoot 'injector.cs') | Out-Null
    $c = Start-Process $PSMUX -ArgumentList '-L', $NS, 'attach', '-t', $s -PassThru -WindowStyle Minimized
    for ($i = 0; $i -lt 100 -and (PX list-clients -t $s -F x).out -ne 'x'; $i++) { Start-Sleep -Milliseconds 100 }
    Start-Sleep -Milliseconds 800
    & $inj $c.Id '^b{SLEEP:300}K' | Out-Null
    Wait-Names 'prefix K bound to kill-window -t %pane' $s 'z1* z2 z4'
    & $inj $c.Id "^b{SLEEP:300}:{SLEEP:600}kill-window -t $(PaneOf $s 'z4'){ENTER}" | Out-Null
    Wait-Names 'typed at the command prompt' $s 'z1* z2'
    PX detach-client -s $s | Out-Null
    if (-not $c.WaitForExit(5000)) { Stop-Process -Id $c.Id -Force }
}
finally {
    & $PSMUX -L $NS kill-server 2>&1 | Out-Null
    $env:PSMUX_CONFIG_FILE = $savedConfig
    foreach ($f in $conf, $srcFile, $inj) { Remove-Item -LiteralPath $f -Force -EA SilentlyContinue }
}
Write-Host "`nPassed: $script:TestsPassed  Failed: $script:TestsFailed"
exit $script:TestsFailed

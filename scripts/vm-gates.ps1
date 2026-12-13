# Gate sequence for a build VM (run from a worktree root via vm-build.sh):
#   bash scripts/vm-build.sh <stream> '& .\scripts\vm-gates.ps1'
# Builds the browser (release), runs the cross-process selftest, the JS test and, if present,
# the interaction test, and prints one summary line per gate. The binary stays in the
# stream's target dir on the VM (D:\sarko\target\<stream>\release\browser.exe).
$ErrorActionPreference = 'Continue'
$build = cargo build -p blitz-arena --release --bin browser 2>&1
$errors = $build | Select-String -Pattern '^error' | Select-Object -First 5
if ($errors) { Write-Output 'GATE build: FAIL'; $errors | ForEach-Object { Write-Output "  $_" }; exit 1 }
Write-Output 'GATE build: ok'
$b = Join-Path $env:CARGO_TARGET_DIR 'release\browser.exe'
$scratch = Join-Path (Split-Path $env:CARGO_TARGET_DIR) 'gate'
function Fresh($name) { $d = Join-Path $scratch $name; Remove-Item -Recurse -Force $d -ErrorAction SilentlyContinue; New-Item -ItemType Directory -Force $d | Out-Null; $env:SARKO_DATA = $d }

Fresh 'st'
$st = & $b --selftest 2>&1
$t0 = ($st | Select-String 'tab 0 pixels identical to parent: true').Count
$t2 = ($st | Select-String 'tab 2 pixels identical to parent: true').Count
Write-Output ("GATE selftest: tab0=" + $t0 + " tab2=" + $t2 + ($(if ($t0 -eq 1 -and $t2 -eq 1) { ' ok' } else { ' FAIL' })))

Fresh 'jt'
$js = (& $b --selftest --jstest 2>&1 | Select-String 'PASS').Count
Write-Output ("GATE jstest: " + $js + "/12" + $(if ($js -ge 12) { ' ok' } else { ' FAIL' }))

Fresh 'it'
$it = & $b --selftest --interaction 2>&1 | Select-String -Pattern '\d+/\d+' | Select-Object -Last 1
if ($it) { Write-Output "GATE interaction: $it" }

Fresh 'md'
$md = & $b --selftest --media 2>&1 | Select-String -Pattern '\d+/\d+' | Select-Object -Last 1
if ($md) { Write-Output "GATE media: $md" }

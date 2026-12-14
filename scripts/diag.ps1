# sarko diagnostics: run in the unzipped release folder (next to browser.exe).
#   powershell -ExecutionPolicy Bypass -File diag.ps1
# Writes sarko-diag.txt beside this script; send that file back. Nothing is uploaded.
$ErrorActionPreference = 'Continue'
$here = Split-Path -Parent $MyInvocation.MyCommand.Path
$out = Join-Path $here 'sarko-diag.txt'
$exe = Join-Path $here 'browser.exe'
"sarko diagnostics $(Get-Date -Format s)" | Set-Content $out
function Section($name) { "`n===== $name =====" | Add-Content $out }
function Add($obj) { ($obj | Out-String -Width 220).TrimEnd() | Add-Content $out }

Section 'System'
$os = Get-CimInstance Win32_OperatingSystem
Add ([pscustomobject]@{ OS = $os.Caption; Version = $os.Version; Build = $os.BuildNumber; Arch = $env:PROCESSOR_ARCHITECTURE; Arch6432 = $env:PROCESSOR_ARCHITEW6432; RAM_GB = [math]::Round($os.TotalVisibleMemorySize / 1MB, 1); FreeRAM_GB = [math]::Round($os.FreePhysicalMemory / 1MB, 1) })
Add (Get-CimInstance Win32_Processor | Select-Object Name, Architecture, NumberOfLogicalProcessors)
Add (Get-CimInstance Win32_VideoController | Select-Object Name, DriverVersion, DriverDate, CurrentHorizontalResolution, CurrentVerticalResolution)
Add (Get-CimInstance Win32_PageFileUsage | Select-Object Name, AllocatedBaseSize, CurrentUsage)
try { Add ([pscustomobject]@{ DpiScale = (Get-ItemProperty 'HKCU:\Control Panel\Desktop\WindowMetrics' -ErrorAction Stop).AppliedDPI }) } catch {}

Section 'Runtime DLLs (missing ones stop browser.exe from starting)'
foreach ($d in 'msvcp140.dll', 'vcruntime140.dll', 'vcruntime140_1.dll', 'mfplat.dll', 'mfreadwrite.dll', 'd3d11.dll', 'd3d12.dll', 'dxgi.dll', 'dwrite.dll', 'vulkan-1.dll', 'opengl32.dll', 'dxcompiler.dll', 'd3dcompiler_47.dll') {
  $p = Join-Path $env:WINDIR "System32\$d"
  $v = if (Test-Path $p) { (Get-Item $p).VersionInfo.FileVersion } else { 'MISSING' }
  "{0,-20} {1}" -f $d, $v | Add-Content $out
}
$vc = Get-ItemProperty 'HKLM:\SOFTWARE\Microsoft\VisualStudio\14.0\VC\Runtimes\x64' -ErrorAction SilentlyContinue
"VC++ x64 runtime registry: $(if ($vc) { $vc.Version } else { 'not found' })" | Add-Content $out

Section 'Release folder'
Add (Get-ChildItem $here | Select-Object Name, Length, LastWriteTime)

# Each run uses a fresh profile so no saved session is involved; output is captured.
function Run($label, $envs) {
  Section "Run: $label"
  $data = Join-Path $env:TEMP ("sarko-diag-" + [guid]::NewGuid().ToString('N').Substring(0, 8))
  $psi = New-Object System.Diagnostics.ProcessStartInfo $exe
  $psi.WorkingDirectory = $here
  $psi.UseShellExecute = $false
  $psi.RedirectStandardOutput = $true
  $psi.RedirectStandardError = $true
  $psi.EnvironmentVariables['SARKO_DATA'] = $data
  $psi.EnvironmentVariables['RUST_BACKTRACE'] = '1'
  foreach ($k in $envs.Keys) { $psi.EnvironmentVariables[$k] = $envs[$k] }
  $p = [System.Diagnostics.Process]::Start($psi)
  $so = $p.StandardOutput.ReadToEndAsync(); $se = $p.StandardError.ReadToEndAsync()
  $exited = $p.WaitForExit(15000)
  if (-not $exited) { "still running after 15 s (did not crash); closing it" | Add-Content $out; try { $p.CloseMainWindow() | Out-Null; if (-not $p.WaitForExit(5000)) { $p.Kill() } } catch {} }
  else { "exited after start, exit code $($p.ExitCode) (0x{0:X8})" -f $p.ExitCode | Add-Content $out }
  Start-Sleep -Milliseconds 500
  "--- stdout ---" | Add-Content $out; ($so.Result -split "`n" | Select-Object -Last 60) -join "`n" | Add-Content $out
  "--- stderr ---" | Add-Content $out; ($se.Result -split "`n" | Select-Object -Last 120) -join "`n" | Add-Content $out
  $crash = Join-Path $data 'crash.log'
  if (Test-Path $crash) { "--- crash.log ---" | Add-Content $out; Get-Content $crash -Tail 120 | Add-Content $out }
}

if (Test-Path $exe) {
  Run 'default (GPU)' @{}
  Run 'CPU renderer (SARKO_RENDER=cpu)' @{ SARKO_RENDER = 'cpu' }
  Run 'GPU via DX12 only' @{ WGPU_BACKEND = 'dx12' }
  Run 'QuickJS instead of SpiderMonkey' @{ SARKO_JS = 'quickjs' }
} else { "browser.exe not found next to this script" | Add-Content $out }

Section 'Windows crash records for browser.exe (last 2 hours)'
try {
  Get-WinEvent -FilterHashtable @{ LogName = 'Application'; StartTime = (Get-Date).AddHours(-2) } -ErrorAction Stop |
    Where-Object { ($_.Id -in 1000, 1001, 1026) -and $_.Message -match 'browser\.exe' } |
    Select-Object -First 6 | ForEach-Object { "[$($_.TimeCreated)] id $($_.Id)`n$($_.Message)`n" } | Add-Content $out
} catch { "no crash records (or no access): $_" | Add-Content $out }

Write-Host "Done. Send this file: $out"

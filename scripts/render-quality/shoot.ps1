# Screenshots of a page in sarko's window and in headless Edge at the same display scale and page
# zoom (tasks/render-quality.md). No input is sent; sarko's window opens, is captured with
# PrintWindow (scripts/win-shot.ps1) and closed by its process id.
#   powershell -File scripts/render-quality/shoot.ps1 -Exe <browser.exe> -Url <url> -Scale 1.25 -Zoom 1.5 -Out <dir> -Tag before [-Env 'SARKO_LAYERS=0;;K=V'] [-NoEdge]
# Writes <Out>/<Tag>-s<scale>-z<zoom>.png and <Out>/edge-s<scale>-z<zoom>.png.
param([string]$Exe, [string]$Url, [double]$Scale = 1.25, [double]$Zoom = 1.0, [string]$Out, [string]$Tag = "sarko",
      [string]$Env = "", [int]$Wait = 12, [switch]$NoEdge)
$ErrorActionPreference = "Stop"
New-Item -ItemType Directory -Force $Out | Out-Null
$tmp = Join-Path $Out "tmp"; New-Item -ItemType Directory -Force $tmp | Out-Null
$env:TMP = $tmp; $env:TEMP = $tmp  # never C:
$name = "s$Scale-z$Zoom"
$data = Join-Path $Out "data-$Tag-$name"
Remove-Item -Recurse -Force $data -ErrorAction SilentlyContinue
New-Item -ItemType Directory -Force $data | Out-Null
"zoom $Zoom`nstartup home`n" | Set-Content -NoNewline -Encoding ascii (Join-Path $data "ui.txt")
$env:SARKO_DATA = $data
$env:SARKO_SCALE = "$Scale"
Remove-Item Env:SARKO_JS -ErrorAction SilentlyContinue
$saved = @{}
foreach ($kv in ($Env -split ';;' | Where-Object { $_ })) { $k, $v = $kv -split '=', 2; $saved[$k] = [Environment]::GetEnvironmentVariable($k); Set-Item "Env:$k" $v }
$root = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)
$p = Start-Process -FilePath $Exe -ArgumentList @("--fresh", $Url) -WorkingDirectory $root -PassThru
foreach ($k in $saved.Keys) { [Environment]::SetEnvironmentVariable($k, $saved[$k]) }
Start-Sleep $Wait
$shot = Join-Path $Out "$Tag-$name.png"
& powershell -NoProfile -File (Join-Path $root "scripts/win-shot.ps1") -ProcId $p.Id -Out $shot
if (-not $p.HasExited) { Stop-Process -Id $p.Id }
if (-not $NoEdge) {
  $edge = "C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe"
  $prof = Join-Path $Out "edge-profile"
  $dsf = $Scale * $Zoom
  $w = [int](1200 / $Zoom); $h = [int](760 / $Zoom)
  $eshot = Join-Path $Out "edge-$name.png"
  $a = @('--headless', '--disable-gpu', '--hide-scrollbars', "--user-data-dir=$prof", "--force-device-scale-factor=$dsf", "--window-size=$w,$h", "--screenshot=$eshot", $Url)
  Remove-Item $eshot -ErrorAction SilentlyContinue
  $e = Start-Process -FilePath $edge -ArgumentList $a -PassThru -WindowStyle Hidden -RedirectStandardError (Join-Path $tmp "edge.err")
  # Headless Edge sometimes writes the shot and never exits: wait for the file, then end
  # every process of this private profile (ours only).
  for ($i = 0; $i -lt 60 -and -not (Test-Path $eshot); $i++) { Start-Sleep -Milliseconds 500 }
  Start-Sleep 1
  Get-CimInstance Win32_Process -Filter "name='msedge.exe'" | Where-Object { $_.CommandLine -like "*$prof*" } | ForEach-Object { Stop-Process -Id $_.ProcessId -ErrorAction SilentlyContinue }
}

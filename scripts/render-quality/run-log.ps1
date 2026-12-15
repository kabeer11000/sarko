# Run browser.exe for N seconds with stderr to a log (our process only, closed by id).
#   powershell -File scripts/render-quality/run-log.ps1 -Exe <exe> -Data <dir> -Log <file> [-Secs 25] [-Env 'K=V;;K=V'] [-Args '...']
param([string]$Exe, [string]$Data, [string]$Log, [int]$Secs = 25, [string]$Env = "", [string]$Args = "")
$env:SARKO_DATA = $Data
$env:TMP = $Data; $env:TEMP = $Data
Remove-Item Env:SARKO_JS -ErrorAction SilentlyContinue
foreach ($kv in ($Env -split ';;' | Where-Object { $_ })) { $k, $v = $kv -split '=', 2; Set-Item "Env:$k" $v }
$root = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)
$a = @{ FilePath = $Exe; WorkingDirectory = $root; PassThru = $true; RedirectStandardError = $Log; RedirectStandardOutput = "$Log.out" }
if ($Args) { $a.ArgumentList = $Args }
$p = Start-Process @a
Start-Sleep $Secs
if (-not $p.HasExited) { Stop-Process -Id $p.Id }

# Runs on the build VM (called by scripts/vm-build.sh over SSH).
# Prepares C:\sarko\wt\<Name> at commit <Base>, applies the uploaded change archive, then runs
# the given command there with a per-stream target dir.
param(
    [Parameter(Mandatory)] [string] $Name,
    [Parameter(Mandatory)] [string] $Base,
    [Parameter(Mandatory)] [string] $Archive,
    [Parameter(Mandatory)] [string] $Cmd
)
$ErrorActionPreference = 'Continue'
$env:Path = "$env:USERPROFILE\.cargo\bin;C:\sarko\tools\mingw64\bin;C:\sarko\tools\python;$env:Path"
$env:PYTHON3 = 'C:\sarko\tools\python\python.exe'  # stylo's build script generates code with Python
$repo = 'C:\sarko\repo'
$wt = "C:\sarko\wt\$Name"
git -C $repo fetch -q origin 2>&1 | Out-Null
if (-not (Test-Path "$wt\.git")) {
    git -C $repo worktree add -q --detach $wt $Base 2>&1 | Out-Null
}
git -C $wt checkout -q --detach -f $Base 2>&1 | Out-Null
git -C $wt clean -q -fd 2>&1 | Out-Null
if ((Get-Item $Archive).Length -gt 0) {
    tar -xf $Archive -C $wt
}
Remove-Item $Archive -ErrorAction SilentlyContinue
# Files deleted in the local worktree.
$del = "$wt\.vm-deleted"
if (Test-Path $del) {
    Get-Content $del | ForEach-Object { Remove-Item -Force -ErrorAction SilentlyContinue (Join-Path $wt $_) }
    Remove-Item $del
}
$env:CARGO_TARGET_DIR = "C:\sarko\target\$Name"
$env:CARGO_BUILD_JOBS = '4'
# One compile cache shared by every stream: identical dependencies compile once per VM.
# Incremental crates are not cached (sccache skips them); dependencies are.
if (Test-Path 'C:\sarko\tools\mingw64\bin\sccache.exe') {
    $env:RUSTC_WRAPPER = 'C:\sarko\tools\mingw64\bin\sccache.exe'
    $env:SCCACHE_DIR = 'C:\sarko\sccache'
    $env:SCCACHE_CACHE_SIZE = '30G'
}
Set-Location $wt
Write-Output "== vm: $Name at $Base, running: $Cmd"
Invoke-Expression $Cmd
Write-Output "== vm exit: $LASTEXITCODE"

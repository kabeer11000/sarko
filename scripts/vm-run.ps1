# Runs on a build VM (called by scripts/vm-build.sh over SSH).
# Prepares a worktree for <Name> at commit <Base>, applies the uploaded change archive, then
# runs the given command there with a per-stream target dir.
#
# Disk layout: C: holds the persistent toolchain and repo clone (network disk, slow);
# D: is Azure's local temporary SSD (fast, wiped on deallocate/resize) and holds worktrees,
# build output and the compile cache, all of which are rebuildable.
param(
    [Parameter(Mandatory)] [string] $Name,
    [Parameter(Mandatory)] [string] $Base,
    [Parameter(Mandatory)] [string] $Archive,
    [Parameter(Mandatory)] [string] $Cmd
)
$ErrorActionPreference = 'Continue'
$env:Path = "$env:USERPROFILE\.cargo\bin;C:\sarko\tools\mingw64\bin;C:\sarko\tools\python;$env:Path"
$env:PYTHON3 = 'C:\sarko\tools\python\python.exe'  # stylo's build script generates code with Python
$fast = if (Test-Path 'D:\') { 'D:\sarko' } else { 'C:\sarko' }
New-Item -ItemType Directory -Force -Path "$fast\wt", "$fast\target" | Out-Null
$repo = 'C:\sarko\repo'
$wt = "$fast\wt\$Name"
git -C $repo fetch -q origin 2>&1 | Out-Null
git -C $repo worktree prune 2>&1 | Out-Null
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
$env:CARGO_TARGET_DIR = "$fast\target\$Name"
$env:CARGO_BUILD_JOBS = '4'
# One compile cache shared by every stream on this VM: identical dependencies compile once.
# ponytail: disabled -- concurrent builds hit "error reading compile response from server" (sccache
# server startup race on Windows). Re-enable with a pre-started server and SCCACHE_IDLE_TIMEOUT=0.
if ($false -and (Test-Path 'C:\sarko\tools\mingw64\bin\sccache.exe')) {
    $env:RUSTC_WRAPPER = 'C:\sarko\tools\mingw64\bin\sccache.exe'
    $env:SCCACHE_DIR = "$fast\sccache"
    $env:SCCACHE_CACHE_SIZE = '30G'
}
Set-Location $wt
Write-Output "== vm $env:COMPUTERNAME: $Name at $Base (target $env:CARGO_TARGET_DIR), running: $Cmd"
Invoke-Expression $Cmd
Write-Output "== vm exit: $LASTEXITCODE"

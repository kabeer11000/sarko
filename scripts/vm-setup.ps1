# One-time setup of a Windows build VM for sarko (run over SSH as the build user).
# Installs rustup with the pinned GNU toolchain, a WinLibs gcc (C compiler for QuickJS/ring),
# and clones the repository. Safe to re-run.
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
$root = 'C:\sarko'
New-Item -ItemType Directory -Force -Path $root, "$root\tools" | Out-Null

if (-not (Test-Path "$env:USERPROFILE\.cargo\bin\rustup.exe")) {
    Write-Output 'installing rustup'
    Invoke-WebRequest https://win.rustup.rs/x86_64 -OutFile "$root\tools\rustup-init.exe"
    & "$root\tools\rustup-init.exe" -y --default-host x86_64-pc-windows-gnu --default-toolchain 1.99.1-x86_64-pc-windows-gnu --profile minimal | Out-Null
}
$env:Path = "$env:USERPROFILE\.cargo\bin;$env:Path"

if (-not (Test-Path "$root\tools\mingw64\bin\gcc.exe")) {
    Write-Output 'installing WinLibs gcc'
    $rel = Invoke-RestMethod https://api.github.com/repos/brechtsanders/winlibs_mingw/releases/latest
    $asset = $rel.assets | Where-Object { $_.name -match '^winlibs-x86_64-posix-seh-gcc-.*-mingw-w64ucrt-.*\.zip$' -and $_.name -notmatch 'llvm' } | Select-Object -First 1
    Invoke-WebRequest $asset.browser_download_url -OutFile "$root\tools\winlibs.zip"
    Expand-Archive "$root\tools\winlibs.zip" -DestinationPath "$root\tools" -Force
    Remove-Item "$root\tools\winlibs.zip"
}

# Persist PATH for future SSH sessions.
$userPath = [Environment]::GetEnvironmentVariable('Path', 'User')
foreach ($p in @("$env:USERPROFILE\.cargo\bin", "$root\tools\mingw64\bin")) {
    if ($userPath -notlike "*$p*") { $userPath = "$p;$userPath" }
}
[Environment]::SetEnvironmentVariable('Path', $userPath, 'User')
$env:Path = "$root\tools\mingw64\bin;$env:Path"

# SpiderMonkey (cargo feature `spidermonkey`, tasks/js-engine.md): the prebuilt mozjs is an
# MSVC library, so those builds use the MSVC Rust toolchain plus VS Build Tools (C++ + SDK).
& "$env:USERPROFILE\.cargo\bin\rustup.exe" toolchain install 1.99.1-x86_64-pc-windows-msvc --profile minimal | Out-Null
if (-not (Test-Path 'C:\Program Files (x86)\Microsoft Visual Studio\2022\BuildTools\VC\Tools\MSVC')) {
    Write-Output 'installing VS 2022 Build Tools (C++ workload, Windows SDK)'
    Invoke-WebRequest https://aka.ms/vs/17/release/vs_BuildTools.exe -OutFile "$root\tools\vs_BuildTools.exe"
    $p = Start-Process "$root\tools\vs_BuildTools.exe" -Wait -PassThru -ArgumentList '--quiet', '--wait', '--norestart', '--nocache',
        '--add', 'Microsoft.VisualStudio.Workload.VCTools', '--add', 'Microsoft.VisualStudio.Component.VC.Tools.x86.x64',
        '--add', 'Microsoft.VisualStudio.Component.Windows11SDK.22621'
    Write-Output "vs_BuildTools exit $($p.ExitCode)"
}

if (-not (Test-Path "$root\repo\.git")) {
    git clone https://github.com/kabeer11000/sarko.git "$root\repo"
}
git -C "$root\repo" fetch --all --prune
Write-Output ("rustc: " + (rustc --version))
Write-Output ("gcc: " + ((gcc --version) | Select-Object -First 1))
Write-Output ("repo: " + (git -C "$root\repo" log --oneline -1))

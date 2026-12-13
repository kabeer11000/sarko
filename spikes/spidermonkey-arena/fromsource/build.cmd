@echo off
rem S3.2c: SpiderMonkey from source (../mozjs-sys with sarko patches), packed as a mozjs
rem archive for the main spike (MOZJS_ARCHIVE). Run from cmd, not Git Bash (two msys runtimes).
setlocal
cd /d %~dp0
set MOZTOOLS_PATH=%~dp0..\target\dl\moztools-4.0
rem SpiderMonkey's makefiles split CPPFLAGS on spaces, and the default cargo registry sits
rem under "C:\Users\System Administrator", so this build gets its own space-free CARGO_HOME.
set CARGO_HOME=%~dp0..\target\cargo-home
set MOZJS_FROM_SOURCE=1
set MOZJS_CREATE_ARCHIVE=1
set LIBCLANG_PATH=C:\Program Files\LLVM\bin
set PATH=C:\Program Files\LLVM\bin;%PATH%
set CC=clang-cl.exe
set CXX=clang-cl.exe
set AR=llvm-lib.exe
cargo build --release -vv > build.log 2>&1
echo exit %ERRORLEVEL% >> build.log

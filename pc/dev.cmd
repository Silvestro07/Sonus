@echo off
rem Runs cargo with the complete Visual C++ 2022 Build Tools when they are installed: dev test, dev build --release
set "VCVARS=%ProgramFiles(x86)%\Microsoft Visual Studio\2022\BuildTools\VC\Auxiliary\Build\vcvars64.bat"
if exist "%VCVARS%" call "%VCVARS%" >nul
cd /d "%~dp0"
cargo %*

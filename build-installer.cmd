@echo off
rem Builds dist\RustCordSetup-<version>.exe: RustCord's installer for Windows,
rem and next to it RustCordSetup-<version>.exe.sha256, its checksum (for
rem anyone downloading it to check they got exactly this file).
rem It builds RustCord, the uninstaller and the setup program, then
rem rustcord-pack appends the first two to the setup program as a ZIP archive
rem (a self-extracting ZIP's layout, which ZIP tools and scanners can open).
setlocal
cd /d "%~dp0"

rem Paths on the building PC (its user folder, where the code is) stay out of
rem the programs: file names in panic messages start at "~" or "rustcord".
set "REMAP=--config "build.rustflags=['--remap-path-prefix=%USERPROFILE%=~','--remap-path-prefix=%CD%=rustcord']""
rem (The same for C code built along the way, such as Opus: MSVC's file-name trim.)
set "CFLAGS=/d1trimfile:%USERPROFILE%\"

rem The registry's address (server\README.md) is built in from the environment
rem variable RUSTCORD_REGISTRY_URL or, without it, from the first line of
rem registry-url.local (a file that stays on this PC). Neither: no registry.
if not defined RUSTCORD_REGISTRY_URL if exist registry-url.local set /p RUSTCORD_REGISTRY_URL=<registry-url.local
if defined RUSTCORD_REGISTRY_URL (echo Registry: built in) else (echo Registry: none)

rem NASM gives OpenH264 (the video codec for Go Live and cameras) its fast
rem assembly. Its installer doesn't add it to PATH: take it from its default
rem folder then. (OpenH264 isn't rebuilt by itself when NASM turns up: after
rem installing NASM, `cargo clean --release -p openh264-sys2` once.)
if not defined NASM if exist "%ProgramFiles%\NASM\nasm.exe" set "NASM=%ProgramFiles%\NASM\nasm.exe"
set "HAVE_NASM="
if defined NASM (set "HAVE_NASM=1") else (where nasm >nul 2>nul && set "HAVE_NASM=1")
if defined HAVE_NASM (echo NASM: found) else (echo NASM: none, OpenH264 is built from plain C)

cargo build --release %REMAP% -p rustcord || exit /b 1
cargo build --release %REMAP% -p rustcord-setup || exit /b 1

rem The installer's name carries the version (the workspace's, in Cargo.toml).
set "VER="
for /f "tokens=2 delims== " %%v in ('findstr /b /c:"version = " Cargo.toml') do if not defined VER set "VER=%%~v"
if not defined VER (echo Couldn't read the version from Cargo.toml & exit /b 1)

if not exist dist mkdir dist
target\release\rustcord-pack.exe target\release\rustcord-setup.exe "dist\RustCordSetup-%VER%.exe" || exit /b 1
powershell -NoProfile -Command "$h = (Get-FileHash -Algorithm SHA256 'dist\RustCordSetup-%VER%.exe').Hash.ToLower(); Set-Content -Encoding ascii 'dist\RustCordSetup-%VER%.exe.sha256' ($h + '  RustCordSetup-%VER%.exe')" || exit /b 1
echo.
echo Built dist\RustCordSetup-%VER%.exe
type "dist\RustCordSetup-%VER%.exe.sha256"

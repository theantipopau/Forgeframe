@echo off
setlocal
cd /d "%~dp0"
set "QEMU=tools\qemu\qemu-system-x86_64.exe"
set "OVMF_CODE=tools\ovmf\code.fd"
set "OVMF_VARS=tools\ovmf\vars.fd"
set "IMAGE=build\release\forgeframe-0.1.0.img"
if not "%~1"=="" set "IMAGE=%~1"

if not exist "%QEMU%" (
  echo error: QEMU not found at %QEMU%
  echo Run scripts\fetch-deps.sh in Git Bash first.
  exit /b 2
)
if not exist "%OVMF_CODE%" (
  echo error: OVMF not found at %OVMF_CODE%
  echo Run scripts\fetch-deps.sh in Git Bash first.
  exit /b 2
)
if not exist "%OVMF_VARS%" (
  echo error: OVMF vars template not found at %OVMF_VARS%
  echo Run scripts\fetch-deps.sh in Git Bash first.
  exit /b 2
)
if not exist "%IMAGE%" (
  echo error: release image not found at %IMAGE%
  echo Run scripts\make_release.sh in Git Bash first.
  exit /b 2
)

if not exist "build\release" mkdir "build\release"
copy /Y "%OVMF_VARS%" "build\release\ovmf-vars.fd" >nul
echo Booting %IMAGE% in QEMU ...
echo Close the QEMU window to stop. Serial log: build\release\forgeframe-serial.log

"%QEMU%" ^
  -machine pc,accel=tcg ^
  -m 512M ^
  -smp 1 ^
  -cpu qemu64,+smep,+smap ^
  -drive if=pflash,format=raw,readonly=on,file="%OVMF_CODE%" ^
  -drive if=pflash,format=raw,file="build\release\ovmf-vars.fd" ^
  -device ahci,id=ahci0 ^
  -drive file="%IMAGE%",format=raw,if=none,id=ffboot ^
  -device ide-hd,drive=ffboot,bus=ahci0.0,serial=FFRELEASE1 ^
  -vga none -device VGA,xres=1280,yres=800 ^
  -netdev user,id=u0 -device e1000,netdev=u0,mac=52:54:00:12:34:56 ^
  -serial file:"build\release\forgeframe-serial.log" ^
  -monitor none ^
  -no-reboot
exit /b %ERRORLEVEL%

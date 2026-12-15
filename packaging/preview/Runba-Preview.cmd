@echo off
rem @author kongweiguang
rem Runba local offline preview launcher: prefer PowerShell 7, fallback to Windows PowerShell 5.1.
setlocal
where pwsh.exe >nul 2>nul
if errorlevel 1 goto use_windows_powershell
pwsh.exe -NoLogo -NoProfile -File "%~dp0Runba-Preview.ps1" %*
goto done
:use_windows_powershell
powershell.exe -NoLogo -NoProfile -File "%~dp0Runba-Preview.ps1" %*
:done
set "RUNBA_PREVIEW_EXIT=%ERRORLEVEL%"
if "%RUNBA_PREVIEW_EXIT%"=="0" exit /b 0
if defined RUNBA_PREVIEW_NO_PAUSE exit /b %RUNBA_PREVIEW_EXIT%
echo.
echo Runba Preview failed, exit code %RUNBA_PREVIEW_EXIT%. See README.md.
pause
exit /b %RUNBA_PREVIEW_EXIT%

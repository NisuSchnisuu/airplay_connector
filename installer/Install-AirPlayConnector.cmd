@echo off
setlocal
title EduTools AirPlay Connector - Installation / Update
powershell.exe -NoProfile -ExecutionPolicy Bypass -File "%~dp0Install-AirPlayConnector.ps1" %*
set EXITCODE=%ERRORLEVEL%
echo.
if %EXITCODE% NEQ 0 (
    echo Installation mit Fehler %EXITCODE% beendet.
)
pause
exit /b %EXITCODE%

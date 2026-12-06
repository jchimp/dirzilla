@echo off
rem Runs install.ps1 next to this file. Double-click it, or run it from a terminal
rem with the same arguments: install.cmd -Uninstall, install.cmd -WhatIf.
rem
rem -ExecutionPolicy Bypass: Windows refuses a downloaded .ps1 by default.
rem PSModulePath is cleared because one inherited from PowerShell 7 can stop
rem Windows PowerShell 5.1 from loading its own modules; 5.1 rebuilds it.
setlocal
set "PSModulePath="
powershell.exe -NoProfile -ExecutionPolicy Bypass -File "%~dp0install.ps1" %*
set "code=%ERRORLEVEL%"
rem Keep the window open when started by a double-click, so the result can be read.
rem find.exe by full path: Git for Windows can put a Unix find first on PATH.
echo %cmdcmdline% | "%SystemRoot%\System32\find.exe" /i "%~nx0" >nul && pause
exit /b %code%

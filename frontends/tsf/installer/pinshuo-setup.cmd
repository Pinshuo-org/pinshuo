@echo off
rem Runs the Pinshuo setup (containers for the Gateway and the Wanxiang backend) as the current user, in a window that stays open.
rem Started by the installer finish page and the Start menu entry. The setup must not run elevated: see deploy/windows/pinshuo-install.ps1.
title Pinshuo setup
powershell.exe -NoProfile -ExecutionPolicy Bypass -File "%~dp0pinshuo-install.ps1" install
echo.
pause

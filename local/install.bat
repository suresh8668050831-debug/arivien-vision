@echo off
title Arivien install
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0install.ps1" %*
pause

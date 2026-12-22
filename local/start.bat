@echo off
setlocal
set "PY=%USERPROFILE%\arivien-webcam\venv2\Scripts\python.exe"
if not exist "%PY%" (
  echo Arivien is not installed yet. Double-click install.bat first.
  pause
  exit /b 1
)
pushd "%~dp0.."
start "Arivien engine (keep open)" wsl.exe -d Ubuntu -- bash local/run-demo.sh vision
start "Arivien live screen (keep open)" "%PY%" -B local\vision\app.py
echo Starting Arivien. The page opens when the cameras and alerts are ready,
echo usually in under a minute.
echo To stop it, close the two Arivien windows.
for /l %%i in (1,1,240) do (
  curl.exe -s -m 2 http://localhost:8090/api/state | findstr /c:"\"engine\":true" >nul && goto up
  ping -n 2 127.0.0.1 >nul
)
echo It did not start. Look for an error in the two Arivien windows.
pause
exit /b 1
:up
start "" http://localhost:8090

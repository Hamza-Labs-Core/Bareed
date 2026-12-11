@echo off
setlocal
pushd "%~dp0" || exit /b 1
if exist ".venv\Scripts\python.exe" goto checkdeps
py -3.12 -m venv .venv || goto failed
:checkdeps
".venv\Scripts\python.exe" -c "from bareed.app import create_app; from bareed.organizer import register; import tzdata" >nul 2>&1 && goto launch
".venv\Scripts\python.exe" -m pip install -r requirements.txt || goto failed
:launch
".venv\Scripts\python.exe" run.py
if errorlevel 1 goto failed
popd
exit /b 0
:failed
echo Bareed could not start. See the error above.
pause
popd
exit /b 1

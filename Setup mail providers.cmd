@echo off
setlocal
pushd "%~dp0" || exit /b 1
set "venv=.venv"
if exist ".bareed-version" set "venv=..\providers"
if not exist "%venv%\Scripts\python.exe" py -3.12 -m venv "%venv%" || exit /b 1
"%venv%\Scripts\python.exe" -m pip install -r requirements.txt
exit /b %errorlevel%

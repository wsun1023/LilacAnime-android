@echo off
setlocal
set "JAVA_HOME=C:\jdk-17.0.2"
set "ANDROID_HOME=%LOCALAPPDATA%\Android\Sdk"
set "ANDROID_SDK_ROOT=%LOCALAPPDATA%\Android\Sdk"
cd /d "%~dp0"

echo [1/1] Building Release APK...
call "%~dp0.cache\gradle-8.11.1\bin\gradle.bat" assembleRelease --no-daemon
if errorlevel 1 (
  echo.
  echo [ERROR] APK build failed.
  pause
  exit /b 1
)
copy /Y "%~dp0app\build\outputs\apk\release\app-release.apk" "%~dp0LilacAnime-v0.0.7.apk" >nul

echo.
echo [OK] Built: %~dp0LilacAnime-v0.0.7.apk
pause

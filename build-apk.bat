@echo off
setlocal enabledelayedexpansion
cd /d "%~dp0"

if exist "C:\jdk-17.0.2\bin\java.exe" (
  set "JAVA_HOME=C:\jdk-17.0.2"
) else if exist "D:\JAVA\bin\java.exe" (
  set "JAVA_HOME=D:\JAVA"
)
if not defined JAVA_HOME (
  echo [ERROR] JDK 17 not found. Set JAVA_HOME first.
  pause
  exit /b 1
)

if not defined ANDROID_HOME set "ANDROID_HOME=%LOCALAPPDATA%\Android\Sdk"
set "ANDROID_SDK_ROOT=%ANDROID_HOME%"
set "GRADLE_OPTS=%GRADLE_OPTS% -Djavax.net.ssl.trustStoreType=Windows-ROOT"

set "GRADLE_BAT="
if exist "%~dp0.cache\gradle-8.11.1\bin\gradle.bat" (
  set "GRADLE_BAT=%~dp0.cache\gradle-8.11.1\bin\gradle.bat"
) else (
  for /f "delims=" %%G in ('dir /b /s "%USERPROFILE%\.gradle\wrapper\dists\gradle.bat" 2^>nul ^| findstr /i "\\gradle-8\."') do (
    if not defined GRADLE_BAT set "GRADLE_BAT=%%G"
  )
)
if not defined GRADLE_BAT set "GRADLE_BAT=gradle"

set "APP_VER=0.0.10"
for /f "tokens=2 delims==" %%V in ('findstr /r /c:"versionName = " "%~dp0app\build.gradle.kts" 2^>nul') do (
  set "RAW_VER=%%V"
  set "RAW_VER=!RAW_VER: =!"
  set "RAW_VER=!RAW_VER:"=!"
  if not "!RAW_VER!"=="" set "APP_VER=!RAW_VER!"
)

echo [1/1] Building Release APK (v%APP_VER%)...
call "%GRADLE_BAT%" assembleRelease --no-daemon
if errorlevel 1 (
  echo.
  echo [ERROR] APK build failed.
  pause
  exit /b 1
)
copy /Y "%~dp0app\build\outputs\apk\release\app-release.apk" "%~dp0LilacAnime-v%APP_VER%.apk" >nul

echo.
echo [OK] Built: %~dp0LilacAnime-v%APP_VER%.apk
pause

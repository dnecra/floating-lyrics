@echo off
setlocal

rem Usage:
rem   build.cmd dev [serverless]
rem   build.cmd build [serverless]

set "COMMAND=%~1"
set "MODE=%~2"

if /I "%COMMAND%"=="dev" (
  if /I "%MODE%"=="serverless" (
    cargo tauri dev --features serverless --config tauri.serverless.conf.json
  ) else (
    cargo tauri dev
  )
  exit /b %ERRORLEVEL%
)

if /I "%COMMAND%"=="build" (
  if /I "%MODE%"=="serverless" (
    cargo tauri build --features serverless --config tauri.serverless.conf.json
  ) else (
    cargo tauri build
  )
  exit /b %ERRORLEVEL%
)

echo Usage:
echo   build.cmd dev [serverless]
echo   build.cmd build [serverless]
exit /b 1

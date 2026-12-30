@echo off
setlocal
cd /d "%~dp0.."
if not exist target\release\x-mcp.exe cargo build --release || exit /b 1
target\release\x-mcp.exe %*

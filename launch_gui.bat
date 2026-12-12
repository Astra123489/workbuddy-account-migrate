@echo off
title WorkBuddy Account Migrate GUI
cd /d "%~dp0"

echo Starting WorkBuddy Account & Session Migrate GUI...

python gui.py %*
if %ERRORLEVEL% NEQ 0 (
    echo.
    echo [Error] Failed to start GUI. Please ensure Python and PySide6 are installed:
    echo pip install PySide6
    pause
)

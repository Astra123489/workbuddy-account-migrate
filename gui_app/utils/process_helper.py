"""Process helper to monitor and handle WorkBuddy / CodeBuddy running processes.
Prevent database locking and WAL write-backs during migration.
"""

import os
import platform
import subprocess
import csv
from pathlib import Path
from typing import List, Dict, Tuple

PROC_KEYWORDS = ("workbuddy", "codebuddy")


def find_running_workbuddy_processes() -> Tuple[List[Dict[str, str]], bool]:
    """Find running WorkBuddy processes.
    Returns (list of dicts [{'name': ..., 'pid': ...}], is_trustworthy)
    """
    found = []
    system = platform.system()
    try:
        if system == "Windows":
            res = subprocess.run(
                ["tasklist", "/FO", "CSV", "/NH"],
                capture_output=True,
                text=True,
                encoding="utf-8",
                errors="replace",
                timeout=10,
            )
            for line in res.stdout.splitlines():
                if not line.strip():
                    continue
                row = next(csv.reader([line]), [])
                if row and len(row) >= 2:
                    pname = row[0]
                    pid = row[1]
                    if any(k in pname.lower() for k in PROC_KEYWORDS):
                        found.append({"name": pname, "pid": pid})
        else:
            res = subprocess.run(
                ["ps", "-eo", "pid,comm,args"],
                capture_output=True,
                text=True,
                encoding="utf-8",
                errors="replace",
                timeout=10,
            )
            for line in res.stdout.splitlines():
                parts = line.strip().split(None, 2)
                if len(parts) >= 2:
                    pid = parts[0]
                    cmd = parts[1]
                    full_cmd = parts[2] if len(parts) > 2 else cmd
                    if any(k in full_cmd.lower() for k in PROC_KEYWORDS):
                        found.append({"name": Path(cmd).name, "pid": pid})
        return found, True
    except Exception as e:
        return [], False


def is_workbuddy_running() -> bool:
    """Check if any WorkBuddy process is currently running."""
    procs, _ = find_running_workbuddy_processes()
    return len(procs) > 0


def kill_workbuddy_processes() -> Tuple[int, str]:
    """Terminate running WorkBuddy processes safely.
    Returns (number_killed, message)
    """
    procs, ok = find_running_workbuddy_processes()
    if not procs:
        return 0, "No running WorkBuddy processes detected."

    system = platform.system()
    killed = 0
    errors = []

    for p in procs:
        pid = p["pid"]
        try:
            if system == "Windows":
                subprocess.run(
                    ["taskkill", "/F", "/PID", str(pid)],
                    capture_output=True,
                    timeout=5,
                    check=False,
                )
            else:
                subprocess.run(["kill", "-15", str(pid)], capture_output=True, timeout=5, check=False)
            killed += 1
        except Exception as e:
            errors.append(f"PID {pid}: {e}")

    if errors:
        return killed, f"Terminated {killed} process(es), with some errors: {'; '.join(errors)}"
    return killed, f"Successfully terminated {killed} WorkBuddy process(es)."


CACHE_EXE_FILE = Path(__file__).resolve().parent.parent.parent / ".workbuddy_exe_path"


def _get_cached_exe() -> str:
    try:
        if CACHE_EXE_FILE.exists():
            text = CACHE_EXE_FILE.read_text(encoding="utf-8").strip()
            if text and Path(text).exists():
                return text
    except Exception:
        pass
    return ""


def _save_cached_exe(path: str):
    try:
        if path and Path(path).exists():
            CACHE_EXE_FILE.write_text(str(Path(path).resolve()), encoding="utf-8")
    except Exception:
        pass


def find_workbuddy_executable() -> str:
    """Find WorkBuddy executable path via running process, cached path, or standard paths."""
    system = platform.system()

    # 1. From running processes if available
    try:
        if system == "Windows":
            cmd = [
                "powershell", "-NoProfile", "-Command",
                "(Get-Process -ErrorAction SilentlyContinue | Where-Object { ($_.ProcessName -like '*workbuddy*' -or $_.ProcessName -like '*codebuddy*') -and $_.Path } | Select-Object -ExpandProperty Path -First 1)"
            ]
            res = subprocess.run(cmd, capture_output=True, text=True, timeout=5)
            p = res.stdout.strip()
            if p and Path(p).exists():
                _save_cached_exe(p)
                return p
        elif system == "Darwin":
            cmd = ["pgrep", "-fl", "WorkBuddy"]
            res = subprocess.run(cmd, capture_output=True, text=True, timeout=5)
            for line in res.stdout.splitlines():
                parts = line.split(None, 1)
                if len(parts) > 1 and "/Applications" in parts[1]:
                    p = parts[1].strip()
                    if Path(p).exists():
                        _save_cached_exe(p)
                        return p
    except Exception:
        pass

    # 2. Check cached path
    cached = _get_cached_exe()
    if cached and Path(cached).exists():
        return cached

    # 3. Known standard locations
    candidates = []
    if system == "Windows":
        candidates.extend([
            r"G:\Code\WorkBuddyAI\WorkBuddyAI.exe",
            os.path.expandvars(r"%LOCALAPPDATA%\Programs\WorkBuddyAI\WorkBuddyAI.exe"),
            os.path.expandvars(r"%LOCALAPPDATA%\Programs\WorkBuddy\WorkBuddy.exe"),
            os.path.expandvars(r"%PROGRAMFILES%\WorkBuddyAI\WorkBuddyAI.exe"),
            os.path.expandvars(r"%PROGRAMFILES%\WorkBuddy\WorkBuddy.exe"),
            os.path.expandvars(r"%ProgramFiles(x86)%\WorkBuddyAI\WorkBuddyAI.exe"),
            os.path.expandvars(r"%ProgramFiles(x86)%\WorkBuddy\WorkBuddy.exe"),
        ])
    elif system == "Darwin":
        candidates.extend([
            "/Applications/WorkBuddyAI.app/Contents/MacOS/WorkBuddyAI",
            "/Applications/WorkBuddy.app/Contents/MacOS/WorkBuddy",
            "/Applications/WorkBuddyAI.app",
            "/Applications/WorkBuddy.app",
        ])
    else:
        candidates.extend([
            "/usr/bin/workbuddy",
            "/usr/local/bin/workbuddy",
            "/opt/workbuddy/workbuddy",
        ])

    for c in candidates:
        if c and Path(c).exists():
            _save_cached_exe(c)
            return c

    return ""


def launch_workbuddy(exe_path: str = "") -> Tuple[bool, str]:
    """Launch WorkBuddy process detached from GUI."""
    target = exe_path or find_workbuddy_executable()
    if not target or not Path(target).exists():
        return False, "Could not find WorkBuddy executable automatically."

    system = platform.system()
    try:
        if system == "Windows":
            if not _launch_windows_detached(target):
                return False, "Failed to launch WorkBuddy detached from this terminal."
        elif system == "Darwin":
            if target.endswith(".app"):
                subprocess.Popen(
                    ["open", "-a", target],
                    stdin=subprocess.DEVNULL,
                    stdout=subprocess.DEVNULL,
                    stderr=subprocess.DEVNULL,
                    close_fds=True,
                )
            else:
                subprocess.Popen(
                    [target],
                    start_new_session=True,
                    stdin=subprocess.DEVNULL,
                    stdout=subprocess.DEVNULL,
                    stderr=subprocess.DEVNULL,
                    close_fds=True,
                )
        else:
            subprocess.Popen(
                [target],
                start_new_session=True,
                stdin=subprocess.DEVNULL,
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
                close_fds=True,
            )

        _save_cached_exe(target)
        return True, f"Launched WorkBuddy ({Path(target).name})"
    except Exception as e:
        return False, f"Failed to launch WorkBuddy: {e}"


def _launch_windows_detached(target: str) -> bool:
    """Start WorkBuddy so that closing the launching terminal cannot close it.

    ``DETACHED_PROCESS`` keeps the child off the terminal's console, but modern
    terminals also place spawned programs in a "kill on close" job object.
    ``CREATE_BREAKAWAY_FROM_JOB`` is therefore essential. If the job forbids
    breakaway, fall back to the Windows shell (ShellExecute), which starts the
    app in a separate process tree altogether.
    """
    stdio = dict(
        stdin=subprocess.DEVNULL,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
        close_fds=True,
        shell=False,
    )
    flags = subprocess.DETACHED_PROCESS | subprocess.CREATE_NEW_PROCESS_GROUP

    # Preferred: fully detached, including breaking out of the terminal's job.
    try:
        subprocess.Popen([target], creationflags=flags | subprocess.CREATE_BREAKAWAY_FROM_JOB, **stdio)
        return True
    except OSError:
        pass

    # The terminal's job may forbid breakaway. Ask the Windows shell (which
    # lives outside that job) to start the app, like a double-click would.
    try:
        subprocess.Popen(["explorer.exe", target], **stdio)
        return True
    except OSError:
        pass

    # ShellExecute fallback.
    try:
        os.startfile(target)  # type: ignore[attr-defined]  # Windows-only API
        return True
    except Exception:
        pass

    # Last resort: plain detached launch (still survives console closure).
    try:
        subprocess.Popen([target], creationflags=flags, **stdio)
        return True
    except OSError:
        return False


def restart_workbuddy(exe_path: str = "") -> Tuple[bool, str]:
    """Terminate running WorkBuddy processes and start a fresh instance."""
    import time

    target = exe_path or find_workbuddy_executable()
    killed, kill_msg = kill_workbuddy_processes()

    # Wait briefly for Windows file handles and SQLite WAL to flush/release
    time.sleep(1.2)

    if not target:
        target = find_workbuddy_executable()

    if not target or not Path(target).exists():
        return False, (
            f"{kill_msg}\nHowever, the WorkBuddy executable could not be found to start automatically. "
            "Please launch WorkBuddy manually."
        )

    ok, launch_msg = launch_workbuddy(target)
    if ok:
        return True, f"Successfully restarted WorkBuddy ({killed} process(es) terminated, fresh instance launched)."
    else:
        return False, f"{kill_msg}\nFailed to re-launch: {launch_msg}"


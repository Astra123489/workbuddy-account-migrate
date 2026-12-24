"""Process helper to monitor and handle WorkBuddy / CodeBuddy running processes.
Prevent database locking and WAL write-backs during migration.
"""

import ctypes
import os
import platform
import subprocess
import sys
import csv
import time
from pathlib import Path
from typing import Dict, List, Optional, Tuple

_NO_WINDOW = getattr(subprocess, "CREATE_NO_WINDOW", 0)

PROC_KEYWORDS = ("workbuddy", "codebuddy")

# Executables from this project also contain "workbuddy" in their names.  They
# are not the WorkBuddy client, so process detection and executable discovery
# must never match them (otherwise restarting the client closes Quest itself).
COMPANION_EXE_MARKERS = (
    "workbuddyquest",
    "workbuddyaccount",
    "workbuddyrouter",
    "workbuddyrotate",
)


def _process_basename(name: str) -> str:
    return (name or "").strip().replace("\\", "/").rsplit("/", 1)[-1]


def _normalize_exe_name(name: str) -> str:
    return "".join(ch for ch in _process_basename(name).lower() if ch.isalnum())


def is_companion_process_name(name: str) -> bool:
    """Return True for a companion tool from this project (e.g. Quest)."""
    normalized = _normalize_exe_name(name)
    if not normalized:
        return False
    return any(marker in normalized for marker in COMPANION_EXE_MARKERS)


def _own_exe_names() -> set:
    names = set()
    try:
        names.add(_process_basename(sys.executable).lower())
    except Exception:
        pass
    return {name for name in names if name}


def is_own_executable_name(name: str) -> bool:
    return _process_basename(name).lower() in _own_exe_names()


def is_client_process_name(name: str) -> bool:
    """Return True only for a real WorkBuddy / CodeBuddy client process name."""
    base = _process_basename(name).lower()
    if not base or is_companion_process_name(base) or is_own_executable_name(base):
        return False
    return any(keyword in base for keyword in PROC_KEYWORDS)


def is_client_executable_path(path: str) -> bool:
    """Return True when *path* is a launchable WorkBuddy client executable."""
    if not path:
        return False
    candidate = Path(path)
    try:
        if not candidate.exists():
            return False
        if candidate.is_dir() and candidate.suffix.lower() != ".app":
            return False
    except OSError:
        return False
    if not is_client_process_name(candidate.name):
        return False
    try:
        if os.path.samefile(str(candidate), sys.executable):
            return False
    except (OSError, ValueError):
        pass
    try:
        if candidate.resolve() == Path(sys.executable).resolve():
            return False
    except (OSError, ValueError):
        pass
    return True


def _command_token(command_line: str) -> str:
    text = (command_line or "").strip()
    if not text:
        return ""
    if text.startswith('"'):
        end = text.find('"', 1)
        if end > 1:
            return text[1:end]
    return text.split(None, 1)[0]


def is_client_command_line(comm: str, command_line: str) -> bool:
    """Match a POSIX ``ps`` row using its process name / executable token only.

    Looking at the whole command line would false-positive on shells, editors,
    or Python processes whose arguments mention this project's directory.
    """
    if is_client_process_name(comm):
        return True
    token = _command_token(command_line)
    if not token:
        return False
    base = _process_basename(token)
    if is_companion_process_name(base):
        return False
    low = token.replace("\\", "/").lower()
    return any(keyword in low for keyword in PROC_KEYWORDS)


_TH32CS_SNAPPROCESS = 0x00000002
_PROCESS_TERMINATE = 0x0001
_SYNCHRONIZE = 0x00100000
_INVALID_HANDLE_VALUE = ctypes.c_void_p(-1).value


def _win_process_snapshot() -> List[Tuple[str, int]]:
    """List ``(image_name, pid)`` with the Win32 Toolhelp snapshot.

    Faster and lighter than spawning ``tasklist`` every time the GUI or the
    account router needs the process list.
    """
    from ctypes import wintypes

    class PROCESSENTRY32W(ctypes.Structure):
        _fields_ = [
            ("dwSize", wintypes.DWORD),
            ("cntUsage", wintypes.DWORD),
            ("th32ProcessID", wintypes.DWORD),
            ("th32DefaultHeapID", ctypes.c_size_t),
            ("th32ModuleID", wintypes.DWORD),
            ("cntThreads", wintypes.DWORD),
            ("th32ParentProcessID", wintypes.DWORD),
            ("pcPriClassBase", ctypes.c_long),
            ("dwFlags", wintypes.DWORD),
            ("szExeFile", wintypes.WCHAR * 260),
        ]

    kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
    kernel32.CreateToolhelp32Snapshot.argtypes = [wintypes.DWORD, wintypes.DWORD]
    kernel32.CreateToolhelp32Snapshot.restype = wintypes.HANDLE
    kernel32.Process32FirstW.argtypes = [wintypes.HANDLE, ctypes.POINTER(PROCESSENTRY32W)]
    kernel32.Process32FirstW.restype = wintypes.BOOL
    kernel32.Process32NextW.argtypes = [wintypes.HANDLE, ctypes.POINTER(PROCESSENTRY32W)]
    kernel32.Process32NextW.restype = wintypes.BOOL
    kernel32.CloseHandle.argtypes = [wintypes.HANDLE]
    kernel32.CloseHandle.restype = wintypes.BOOL

    snap = kernel32.CreateToolhelp32Snapshot(_TH32CS_SNAPPROCESS, 0)
    if not snap or snap == _INVALID_HANDLE_VALUE:
        raise OSError("CreateToolhelp32Snapshot failed")
    found: List[Tuple[str, int]] = []
    try:
        entry = PROCESSENTRY32W()
        entry.dwSize = ctypes.sizeof(PROCESSENTRY32W)
        ok = kernel32.Process32FirstW(snap, ctypes.byref(entry))
        while ok:
            found.append((entry.szExeFile, int(entry.th32ProcessID)))
            ok = kernel32.Process32NextW(snap, ctypes.byref(entry))
    finally:
        kernel32.CloseHandle(snap)
    return found


def _win_terminate_pids(pids: List[int], wait_total_sec: float = 1.5) -> List[int]:
    """Force-terminate ``pids`` via TerminateProcess.

    All processes are signalled first, then the handles are waited on within
    one shared time budget so a slow exit cannot multiply the delay.  Returns
    the PIDs that could not be opened or signalled (caller falls back to
    ``taskkill`` for those).
    """
    from ctypes import wintypes

    kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
    kernel32.OpenProcess.argtypes = [wintypes.DWORD, wintypes.BOOL, wintypes.DWORD]
    kernel32.OpenProcess.restype = wintypes.HANDLE
    kernel32.TerminateProcess.argtypes = [wintypes.HANDLE, wintypes.UINT]
    kernel32.TerminateProcess.restype = wintypes.BOOL
    kernel32.WaitForSingleObject.argtypes = [wintypes.HANDLE, wintypes.DWORD]
    kernel32.WaitForSingleObject.restype = wintypes.DWORD
    kernel32.CloseHandle.argtypes = [wintypes.HANDLE]
    kernel32.CloseHandle.restype = wintypes.BOOL

    failures: List[int] = []
    handles: List[Tuple[int, int]] = []
    for pid in pids:
        handle = kernel32.OpenProcess(_PROCESS_TERMINATE | _SYNCHRONIZE, False, int(pid))
        if not handle:
            failures.append(pid)
            continue
        if not kernel32.TerminateProcess(handle, 1):
            failures.append(pid)
            kernel32.CloseHandle(handle)
            continue
        handles.append((pid, handle))

    deadline = time.monotonic() + max(0.0, wait_total_sec)
    for _pid, handle in handles:
        remaining = max(0.0, deadline - time.monotonic())
        kernel32.WaitForSingleObject(handle, int(remaining * 1000))
        kernel32.CloseHandle(handle)
    return failures


def find_running_workbuddy_processes() -> Tuple[List[Dict[str, str]], bool]:
    """Find running WorkBuddy processes.
    Returns (list of dicts [{'name': ..., 'pid': ...}], is_trustworthy)
    """
    found = []
    system = platform.system()
    try:
        if system == "Windows":
            own_pid = os.getpid()
            try:
                for name, pid in _win_process_snapshot():
                    if pid == own_pid:
                        continue
                    if is_client_process_name(name):
                        found.append({"name": name, "pid": str(pid)})
                return found, True
            except Exception:
                # Fall back to tasklist on unusual Windows setups.
                res = subprocess.run(
                    ["tasklist", "/FO", "CSV", "/NH"],
                    capture_output=True,
                    text=True,
                    encoding="utf-8",
                    errors="replace",
                    timeout=10,
                    creationflags=_NO_WINDOW,
                )
                for line in res.stdout.splitlines():
                    if not line.strip():
                        continue
                    row = next(csv.reader([line]), [])
                    if row and len(row) >= 2:
                        pname = row[0]
                        pid = row[1]
                        if pid.strip() == str(own_pid):
                            continue
                        if is_client_process_name(pname):
                            found.append({"name": pname, "pid": pid})
                return found, True
        else:
            res = subprocess.run(
                ["ps", "-eo", "pid,comm,args"],
                capture_output=True,
                text=True,
                encoding="utf-8",
                errors="replace",
                timeout=10,
            )
            own_pid = str(os.getpid())
            for line in res.stdout.splitlines():
                parts = line.strip().split(None, 2)
                if len(parts) >= 2 and parts[0] == own_pid:
                    continue
                if len(parts) >= 2:
                    pid = parts[0]
                    cmd = parts[1]
                    full_cmd = parts[2] if len(parts) > 2 else cmd
                    if is_client_command_line(cmd, full_cmd):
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

    On Windows the processes are force-terminated directly through the Win32
    API.  The old per-process ``taskkill`` loop took ~1.2 s, which let the
    client's in-memory prompt queue fire more requests that also hit 429
    before the router could restart it.  ``taskkill /F /T`` remains the
    fallback for any PID the API could not terminate.
    """
    procs, ok = find_running_workbuddy_processes()
    own_pid = str(os.getpid())
    # Defence in depth: never terminate ourselves or a companion tool even if
    # a process provider returned one.
    procs = [
        p for p in procs
        if str(p.get("pid", "")).strip() != own_pid
        and not is_companion_process_name(str(p.get("name", "")))
    ]
    if not procs:
        return 0, "No running WorkBuddy processes detected."

    system = platform.system()
    killed = 0
    errors = []

    if system == "Windows":
        pids = []
        for p in procs:
            try:
                pids.append(int(p["pid"]))
            except (TypeError, ValueError):
                pass
        if pids:
            try:
                failures = _win_terminate_pids(pids)
            except Exception as e:  # noqa: BLE001 - fall through to taskkill
                failures = list(pids)
                errors.append(f"Win32 terminate failed: {e}")
            killed = len(pids) - len(failures)
            for pid in failures:
                try:
                    res = subprocess.run(
                        ["taskkill", "/F", "/T", "/PID", str(pid)],
                        capture_output=True,
                        timeout=5,
                        check=False,
                        creationflags=_NO_WINDOW,
                    )
                    if res.returncode == 0:
                        killed += 1
                    else:
                        errors.append(f"PID {pid}: taskkill exited {res.returncode}")
                except Exception as e:  # noqa: BLE001
                    errors.append(f"PID {pid}: {e}")
        if pids:
            if killed or not errors:
                msg = f"Successfully terminated {killed} WorkBuddy process(es)."
                if errors:
                    msg = (
                        f"Terminated {killed} process(es), with some errors: "
                        f"{'; '.join(errors)}"
                    )
                return killed, msg

    for p in procs:
        pid = p["pid"]
        try:
            if system == "Windows":
                subprocess.run(
                    ["taskkill", "/F", "/PID", str(pid)],
                    capture_output=True,
                    timeout=5,
                    check=False,
                    creationflags=_NO_WINDOW,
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
            if text and Path(text).exists() and is_client_executable_path(text):
                return text
    except Exception:
        pass
    return ""


def _save_cached_exe(path: str):
    try:
        if path and Path(path).exists() and is_client_executable_path(path):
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
                "(Get-Process -ErrorAction SilentlyContinue | Where-Object { ($_.ProcessName -like '*workbuddy*' -or $_.ProcessName -like '*codebuddy*') -and $_.Path } | ForEach-Object { $_.Path })"
            ]
            res = subprocess.run(cmd, capture_output=True, text=True, timeout=5, creationflags=_NO_WINDOW)
            for line in res.stdout.splitlines():
                p = line.strip()
                if p and is_client_executable_path(p):
                    _save_cached_exe(p)
                    return p
        elif system == "Darwin":
            cmd = ["pgrep", "-fl", "WorkBuddy"]
            res = subprocess.run(cmd, capture_output=True, text=True, timeout=5)
            for line in res.stdout.splitlines():
                parts = line.split(None, 1)
                if len(parts) > 1:
                    p = _command_token(parts[1])
                    if "/Applications" in p and is_client_executable_path(p):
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
        if c and Path(c).exists() and is_client_executable_path(c):
            _save_cached_exe(c)
            return c

    return ""


def launch_workbuddy(
    exe_path: str = "",
    args: Optional[List[str]] = None,
    env: Optional[Dict[str, str]] = None,
) -> Tuple[bool, str]:
    """Launch WorkBuddy process detached from GUI.

    ``args`` are extra command line arguments (for example a
    ``workbuddy-ai://chat/<id>`` deep link) and ``env`` holds extra environment
    variables for the child process, such as the debugging port.
    """
    target = exe_path or find_workbuddy_executable()
    if not target or not Path(target).exists():
        return False, "Could not find WorkBuddy executable automatically."
    if not is_client_executable_path(target):
        return False, "Refusing to launch WorkBuddy Quest as the WorkBuddy client."

    extra_args = list(args or [])
    child_env = {**os.environ, **env} if env else None
    system = platform.system()
    try:
        if system == "Windows":
            if not _launch_windows_detached(target, extra_args, child_env):
                return False, "Failed to launch WorkBuddy detached from this terminal."
        elif system == "Darwin":
            if target.endswith(".app"):
                command = ["open", "-a", target]
                if extra_args:
                    command.extend(["--args", *extra_args])
                subprocess.Popen(
                    command,
                    stdin=subprocess.DEVNULL,
                    stdout=subprocess.DEVNULL,
                    stderr=subprocess.DEVNULL,
                    close_fds=True,
                    env=child_env,
                )
            else:
                subprocess.Popen(
                    [target, *extra_args],
                    start_new_session=True,
                    stdin=subprocess.DEVNULL,
                    stdout=subprocess.DEVNULL,
                    stderr=subprocess.DEVNULL,
                    close_fds=True,
                    env=child_env,
                )
        else:
            subprocess.Popen(
                [target, *extra_args],
                start_new_session=True,
                stdin=subprocess.DEVNULL,
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
                close_fds=True,
                env=child_env,
            )

        _save_cached_exe(target)
        return True, f"Launched WorkBuddy ({Path(target).name})"
    except Exception as e:
        return False, f"Failed to launch WorkBuddy: {e}"


def _launch_windows_detached(
    target: str,
    args: Optional[List[str]] = None,
    env: Optional[Dict[str, str]] = None,
) -> bool:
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
        env=env,
    )
    command = [target, *(args or [])]
    flags = subprocess.DETACHED_PROCESS | subprocess.CREATE_NEW_PROCESS_GROUP

    # Preferred: fully detached, including breaking out of the terminal's job.
    try:
        subprocess.Popen(command, creationflags=flags | subprocess.CREATE_BREAKAWAY_FROM_JOB, **stdio)
        return True
    except OSError:
        pass

    if args:
        # ``explorer.exe`` and ``os.startfile`` cannot forward arguments, so a
        # plain detached launch is the only way to keep the deep link.
        try:
            subprocess.Popen(command, creationflags=flags, **stdio)
            return True
        except OSError:
            return False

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
        subprocess.Popen(command, creationflags=flags, **stdio)
        return True
    except OSError:
        return False


def _spawn_restart_helper(target: str, delay_secs: int = 3) -> bool:
    """Start a detached script that relaunches WorkBuddy after a short delay.

    The helper is spawned *before* the client is terminated, so the relaunch
    still happens even if the current process is closed as a side effect of
    killing WorkBuddy (for example when running inside WorkBuddy's own
    kill-on-close job object).
    """
    if platform.system() != "Windows":
        return False
    import tempfile

    try:
        script = Path(tempfile.gettempdir()) / f"workbuddy-restart-{os.getpid()}.cmd"
        safe = target.replace('"', "")
        parent = str(Path(safe).parent)
        cd_line = f'cd /d "{parent}"\r\n' if parent and parent != "." else ""
        pings = max(1, delay_secs) + 1  # ping -n N waits N-1 seconds
        script.write_text(
            "@echo off\r\nsetlocal\r\n"
            f"ping -n {pings} 127.0.0.1 >nul\r\n"
            f"{cd_line}"
            f'if exist "{safe}" start "" "{safe}"\r\n'
            '(goto) 2>nul & del "%~f0"\r\n',
            encoding="ascii",
        )
        stdio = dict(
            stdin=subprocess.DEVNULL,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            close_fds=True,
        )
        base_flags = subprocess.CREATE_NEW_PROCESS_GROUP | subprocess.CREATE_NO_WINDOW
        try:
            subprocess.Popen(
                ["cmd", "/C", str(script)],
                creationflags=base_flags | subprocess.CREATE_BREAKAWAY_FROM_JOB,
                **stdio,
            )
            return True
        except OSError:
            pass
        try:
            subprocess.Popen(["cmd", "/C", str(script)], creationflags=base_flags, **stdio)
            return True
        except OSError:
            return False
    except Exception:
        return False


def restart_workbuddy(exe_path: str = "") -> Tuple[bool, str]:
    """Terminate running WorkBuddy processes and start a fresh instance."""
    import time

    target = exe_path or find_workbuddy_executable()
    if target and (not Path(target).exists() or not is_client_executable_path(target)):
        return False, "Refusing to use WorkBuddy Quest as the WorkBuddy client."
    if not target or not Path(target).exists():
        # Never close the client when we cannot start it again.
        return False, (
            "Could not find the WorkBuddy executable to restart automatically. "
            "Please launch WorkBuddy manually."
        )

    if _spawn_restart_helper(target, 3):
        killed, kill_msg = kill_workbuddy_processes()
        return True, f"{kill_msg}\nRestarting WorkBuddy ({Path(target).name}) in a moment..."

    killed, kill_msg = kill_workbuddy_processes()

    # Wait briefly for Windows file handles and SQLite WAL to flush/release
    time.sleep(1.2)

    ok, launch_msg = launch_workbuddy(target)
    if ok:
        return True, f"Successfully restarted WorkBuddy ({killed} process(es) terminated, fresh instance launched)."
    else:
        return False, f"{kill_msg}\nFailed to re-launch: {launch_msg}"


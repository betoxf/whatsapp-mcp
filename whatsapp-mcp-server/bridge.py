"""Start the WhatsApp bridge on demand and stop it when this MCP server exits.

The bridge keeps its login in store/whatsapp.db, so restarting it reconnects
without a new QR scan. If it is not linked yet, run it once by hand to scan.

Before trusting whatever listens on the bridge's port, this checks it is our
bridge: /api/health must answer with our token. A process is only stopped
when it is the bridge this server started (or adopted).
"""
import atexit
import functools
import os
import signal
import subprocess
import sys
import threading
import time

import requests

from whatsapp import BRIDGE_PORT, WHATSAPP_API_BASE_URL, _bridge_headers

IS_WINDOWS = os.name == "nt"
BRIDGE_DIR = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "whatsapp-bridge")
BRIDGE_BIN = os.path.join(BRIDGE_DIR, "whatsapp-bridge.exe" if IS_WINDOWS else "whatsapp-bridge")
LOG_PATH = os.path.join(BRIDGE_DIR, "store", "bridge.log")
PID_PATH = os.path.join(BRIDGE_DIR, "store", "bridge.pid")  # "<bridge pid> <owner pid>"
START_TIMEOUT = 60  # seconds
CATCH_UP_SECONDS = 3  # let messages queued while offline arrive
EXIT_NOT_LINKED = 3  # the bridge's exit code when WhatsApp is not linked

_lock = threading.Lock()
_owned_pid = None  # bridge pid this process should stop on exit


def _health():
    """The bridge's /api/health answer, or None if our bridge is not answering."""
    try:
        r = requests.get(f"{WHATSAPP_API_BASE_URL}/health", headers=_bridge_headers(), timeout=2)
    except requests.RequestException:
        return None
    if r.status_code != 200:
        return False  # something answers, but not our bridge with our token
    try:
        return r.json()
    except ValueError:
        return False


def _alive(pid: int) -> bool:
    if IS_WINDOWS:
        import ctypes
        kernel32 = ctypes.windll.kernel32
        handle = kernel32.OpenProcess(0x1000, False, pid)  # PROCESS_QUERY_LIMITED_INFORMATION
        if not handle:
            return False
        code = ctypes.c_ulong()
        ok = kernel32.GetExitCodeProcess(handle, ctypes.byref(code))
        kernel32.CloseHandle(handle)
        return bool(ok) and code.value == 259  # STILL_ACTIVE
    try:
        os.kill(pid, 0)
        return True
    except ProcessLookupError:
        return False
    except PermissionError:
        return True


def _is_our_bridge(pid: int) -> bool:
    """True if pid is the bridge program of this install (not a reused pid)."""
    health = _health()
    if health and health.get("pid") == pid:
        return True
    if IS_WINDOWS or not _alive(pid):
        return False
    try:
        out = subprocess.run(["ps", "-p", str(pid), "-o", "command="],
                             capture_output=True, text=True, timeout=5).stdout.strip()
    except (OSError, subprocess.SubprocessError):
        return False
    return out.startswith(os.path.realpath(BRIDGE_BIN)) or out.startswith(BRIDGE_BIN)


def _write_pidfile(bridge_pid: int) -> None:
    fd = os.open(PID_PATH, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
    with os.fdopen(fd, "w") as f:
        f.write(f"{bridge_pid} {os.getpid()}")


def _adopt_orphan(running_pid: int) -> None:
    """Take over a bridge whose starting MCP server died without stopping it."""
    global _owned_pid
    try:
        bridge_pid, owner_pid = map(int, open(PID_PATH).read().split())
    except (OSError, ValueError):
        return
    if bridge_pid == running_pid and not _alive(owner_pid):
        _owned_pid = bridge_pid
        _write_pidfile(bridge_pid)


def _log_tail(n: int = 15) -> str:
    try:
        return "".join(open(LOG_PATH, errors="replace").readlines()[-n:])
    except OSError:
        return ""


def ensure_bridge() -> None:
    """Make sure our bridge is up, starting it if needed. Raises RuntimeError if it can't."""
    global _owned_pid
    health = _health()
    if health:
        if _owned_pid is None:
            _adopt_orphan(health.get("pid"))
        return
    if health is False:
        raise RuntimeError(
            f"Another program is using port {BRIDGE_PORT}, or a bridge with a different token is running. "
            "Stop it, or set WHATSAPP_BRIDGE_PORT to a free port."
        )
    with _lock:
        if _health():
            return
        if not os.path.isfile(BRIDGE_BIN):
            raise RuntimeError(f"The bridge is not built. Run: cd '{BRIDGE_DIR}' && go build -o whatsapp-bridge .")
        os.makedirs(os.path.dirname(LOG_PATH), mode=0o700, exist_ok=True)
        log = os.fdopen(os.open(LOG_PATH, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600), "w")
        env = dict(os.environ, WHATSAPP_BRIDGE_NO_QR="1")
        kwargs = {"creationflags": subprocess.CREATE_NEW_PROCESS_GROUP} if IS_WINDOWS else {"start_new_session": True}
        proc = subprocess.Popen(
            [BRIDGE_BIN], cwd=BRIDGE_DIR, stdin=subprocess.DEVNULL,
            stdout=log, stderr=subprocess.STDOUT, env=env, **kwargs,
        )
        log.close()
        _owned_pid = proc.pid
        _write_pidfile(proc.pid)

        deadline = time.time() + START_TIMEOUT
        while time.time() < deadline:
            if _health():
                time.sleep(CATCH_UP_SECONDS)
                return
            code = proc.poll()
            if code is not None:
                _owned_pid = None
                if code == EXIT_NOT_LINKED:
                    raise RuntimeError(
                        "WhatsApp is not linked (or was logged out). Run the bridge by hand once to scan the QR code: "
                        f"cd '{BRIDGE_DIR}' && ./whatsapp-bridge"
                    )
                raise RuntimeError(f"WhatsApp bridge exited (code {code}). Log:\n{_log_tail()}")
            time.sleep(0.5)
        stop_bridge()
        raise RuntimeError(f"WhatsApp bridge did not start within {START_TIMEOUT}s. Log:\n{_log_tail()}")


def stop_bridge() -> None:
    global _owned_pid
    pid, _owned_pid = _owned_pid, None
    if pid is None or not _alive(pid) or not _is_our_bridge(pid):
        return
    os.kill(pid, signal.SIGTERM)  # bridge disconnects cleanly on SIGTERM
    for _ in range(50):
        if not _alive(pid):
            break
        time.sleep(0.1)
    else:
        if not IS_WINDOWS:
            os.kill(pid, signal.SIGKILL)
    try:
        os.remove(PID_PATH)
    except OSError:
        pass


def needs_bridge(fn):
    """Tool decorator: start the bridge (if needed) before running the tool."""
    @functools.wraps(fn)
    def wrapper(*args, **kwargs):
        ensure_bridge()
        return fn(*args, **kwargs)
    return wrapper


def _stop_and_exit(*_):
    # Exit directly: raising SystemExit inside the MCP event loop can hang or
    # skip the atexit hook that stops the bridge
    try:
        stop_bridge()
    finally:
        os._exit(0)


def install() -> None:
    """Start the bridge in the background now and stop it when this process exits."""
    atexit.register(stop_bridge)
    for name in ("SIGTERM", "SIGHUP"):  # SIGHUP does not exist on Windows
        sig = getattr(signal, name, None)
        if sig is not None:
            signal.signal(sig, _stop_and_exit)
    threading.Thread(target=lambda: _quiet(ensure_bridge), daemon=True).start()


def _quiet(fn):
    try:
        fn()
    except Exception:
        pass  # surfaced again on the first tool call

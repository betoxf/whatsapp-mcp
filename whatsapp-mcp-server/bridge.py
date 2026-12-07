"""Start the WhatsApp bridge on demand and stop it when this MCP server exits.

The bridge keeps its login in store/whatsapp.db, so restarting it reconnects
without a new QR scan. If it is not linked yet, run it once by hand to scan.
"""
import atexit
import functools
import os
import signal
import socket
import subprocess
import sys
import threading
import time

BRIDGE_DIR = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "whatsapp-bridge")
BRIDGE_BIN = os.path.join(BRIDGE_DIR, "whatsapp-bridge")
LOG_PATH = os.path.join(BRIDGE_DIR, "store", "bridge.log")
PID_PATH = os.path.join(BRIDGE_DIR, "store", "bridge.pid")  # "<bridge pid> <owner pid>"
HOST, PORT = "127.0.0.1", 8080
START_TIMEOUT = 60  # seconds
CATCH_UP_SECONDS = 3  # let messages queued while offline arrive

_lock = threading.Lock()
_owned_pid = None  # bridge pid this process should stop on exit


def _port_open() -> bool:
    with socket.socket() as s:
        s.settimeout(0.5)
        return s.connect_ex((HOST, PORT)) == 0


def _alive(pid: int) -> bool:
    try:
        os.kill(pid, 0)
        return True
    except (ProcessLookupError, PermissionError):
        return False


def _write_pidfile(bridge_pid: int) -> None:
    with open(PID_PATH, "w") as f:
        f.write(f"{bridge_pid} {os.getpid()}")


def _adopt_orphan() -> None:
    """Take over a bridge whose starting MCP server died without stopping it."""
    global _owned_pid
    try:
        bridge_pid, owner_pid = map(int, open(PID_PATH).read().split())
    except (OSError, ValueError):
        return
    if _alive(bridge_pid) and not _alive(owner_pid):
        _owned_pid = bridge_pid
        _write_pidfile(bridge_pid)


def _log_tail(n: int = 15) -> str:
    try:
        return "".join(open(LOG_PATH, errors="replace").readlines()[-n:])
    except OSError:
        return ""


def ensure_bridge() -> None:
    """Make sure the bridge is up, starting it if needed. Raises RuntimeError if it can't."""
    global _owned_pid
    if _port_open():
        if _owned_pid is None:
            _adopt_orphan()
        return
    with _lock:
        if _port_open():
            return
        os.makedirs(os.path.dirname(LOG_PATH), exist_ok=True)
        log = open(LOG_PATH, "w")
        proc = subprocess.Popen(
            [BRIDGE_BIN], cwd=BRIDGE_DIR, stdin=subprocess.DEVNULL,
            stdout=log, stderr=subprocess.STDOUT, start_new_session=True,
        )
        log.close()
        _owned_pid = proc.pid
        _write_pidfile(proc.pid)

        deadline = time.time() + START_TIMEOUT
        while time.time() < deadline:
            if _port_open():
                time.sleep(CATCH_UP_SECONDS)
                return
            if proc.poll() is not None:
                _owned_pid = None
                raise RuntimeError(f"WhatsApp bridge exited (code {proc.returncode}). Log:\n{_log_tail()}")
            if "Scan this QR code" in _log_tail(200):
                stop_bridge()
                raise RuntimeError(
                    "WhatsApp is not linked. Run the bridge by hand once to scan the QR code: "
                    f"cd '{BRIDGE_DIR}' && ./whatsapp-bridge"
                )
            time.sleep(0.5)
        stop_bridge()
        raise RuntimeError(f"WhatsApp bridge did not start within {START_TIMEOUT}s. Log:\n{_log_tail()}")


def stop_bridge() -> None:
    global _owned_pid
    pid, _owned_pid = _owned_pid, None
    if pid is None or not _alive(pid):
        return
    os.kill(pid, signal.SIGTERM)  # bridge disconnects cleanly on SIGTERM
    for _ in range(50):
        if not _alive(pid):
            break
        time.sleep(0.1)
    else:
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


def install() -> None:
    """Start the bridge in the background now and stop it when this process exits."""
    atexit.register(stop_bridge)
    for sig in (signal.SIGTERM, signal.SIGHUP):
        signal.signal(sig, lambda *_: sys.exit(0))
    threading.Thread(target=lambda: _quiet(ensure_bridge), daemon=True).start()


def _quiet(fn):
    try:
        fn()
    except Exception:
        pass  # surfaced again on the first tool call

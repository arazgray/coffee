"""Opt-in live Linux test: update a disposable debug install from a public release.

Run under xvfb-run with the same executable and probe as playback-history.py.
The version override only exists in debug builds; it never overrides the
update server, artifact URL, or SHA-256.
"""

import importlib.util
import os
from pathlib import Path
import re
import shutil
import socket
import struct
import subprocess
import sys
import tempfile


spec = importlib.util.spec_from_file_location(
    "playback_history", Path(__file__).with_name("playback-history.py")
)
history = importlib.util.module_from_spec(spec)
spec.loader.exec_module(history)

source, probe = (Path(arg).resolve() for arg in sys.argv[1:])
with tempfile.TemporaryDirectory(prefix="coffee-try-update-") as temp:
    root = Path(temp)
    exe = root / "bin" / "coffee"
    exe.parent.mkdir()
    shutil.copy2(source, exe)
    ipc, overlay = root / "mpv.sock", root / "overlay"
    env = {**os.environ, "XDG_RUNTIME_DIR": temp, "XDG_STATE_HOME": str(root / "state"),
           "XDG_CONFIG_HOME": str(root / "config"), "TMPDIR": temp,
           "COFFEE_TEST_UPDATE_CURRENT": "1.0.0", "COFFEE_LIBMPV": str(probe),
           "COFFEE_TEST_IPC": str(ipc), "COFFEE_TEST_OSD": str(overlay)}
    env.pop("COFFEE_NO_UPDATE_CHECK", None)
    offer = subprocess.check_output([exe, "--check-update"], env=env, text=True, timeout=25)
    version = re.search(r"Coffee ([\d.]+) is available\.", offer)[1]
    unrelated = root / "unrelated.txt"
    unrelated.write_text("keep")
    new_pid = None
    with (root / "coffee.log").open("w+") as log:
        old = subprocess.Popen([exe], env=env, stdout=log, stderr=subprocess.STDOUT)
        try:
            history.wait(ipc.is_socket, "Coffee did not start")
            with socket.socket(socket.AF_UNIX) as peer:
                peer.settimeout(5)
                peer.connect(str(ipc))
                with peer.makefile("rwb") as pipe:
                    history.Player(pipe, overlay).click("Update")
            assert old.wait(timeout=80) == 0, "Coffee did not hand over to the updater"
            history.wait(
                lambda: subprocess.check_output([exe, "--version"], text=True).strip() == f"Coffee {version}",
                "The verified update did not replace the executable", timeout=45,
            )
            assert unrelated.read_text() == "keep"
            def connect_to_restarted():
                peer = socket.socket(socket.AF_UNIX)
                peer.settimeout(5)
                try:
                    peer.connect(str(ipc))
                    pid, _, _ = struct.unpack("iii", peer.getsockopt(
                        socket.SOL_SOCKET, socket.SO_PEERCRED, 12))
                    if pid != old.pid:
                        return peer, pid
                except OSError:
                    pass
                peer.close()
                return None
            restarted, new_pid = history.wait(connect_to_restarted, "Updated Coffee did not reopen")
            with restarted, restarted.makefile("rwb") as pipe:
                try:
                    history.Player(pipe, overlay).call("quit")
                except ConnectionError:
                    pass
        except Exception:
            log.seek(0)
            print(log.read(), file=sys.stderr)
            raise
        finally:
            if old.poll() is None:
                old.terminate()
                old.wait(timeout=8)
            if new_pid:
                def exited():
                    try:
                        return Path(f"/proc/{new_pid}/stat").read_text().rsplit(")", 1)[1].split()[0] == "Z"
                    except FileNotFoundError:
                        return True
                history.wait(exited, "Updated player did not close")
    print(f"Verified the real GitHub update button, checksum, installation, and restart into Coffee {version}.")

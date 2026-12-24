"""Exercise the Linux Open With request without launching a real editor.

Run on a private bus with python3-dbus, python3-gi and an X11 display:
  dbus-run-session -- xvfb-run -a python3 tests/open-with.py COFFEE PROBE
"""
import os
from pathlib import Path
import runpy
import socket
import subprocess
import sys
import tempfile
from threading import Thread

import dbus
import dbus.service
from dbus.mainloop.glib import DBusGMainLoop
from gi.repository import GLib


helpers = runpy.run_path(str(Path(__file__).with_name("playback-history.py")))
Player, wait = helpers["Player"], helpers["wait"]


class Request(dbus.service.Object):
    @dbus.service.signal("org.freedesktop.portal.Request", signature="ua{sv}")
    def Response(self, result, values):
        pass


class Portal(dbus.service.Object):
    def __init__(self, name):
        super().__init__(name, "/org/freedesktop/portal/desktop")
        self.name, self.opened, self.requests = name, [], []

    @dbus.service.method("org.freedesktop.DBus.Properties", in_signature="s", out_signature="a{sv}")
    def GetAll(self, interface):
        return {"version": dbus.UInt32(5)}

    @dbus.service.method("org.freedesktop.portal.OpenURI", in_signature="sha{sv}", out_signature="o",
                         sender_keyword="sender")
    def OpenFile(self, parent, fd, options, sender=None):
        with os.fdopen(fd.take(), "rb") as original:
            self.opened.append((original.read(), bool(options.get("ask")), bool(options.get("writeable"))))
        caller = sender[1:].replace(".", "_")
        path = f"/org/freedesktop/portal/desktop/request/{caller}/{options['handle_token']}"
        request = Request(self.name, path)
        self.requests.append(request)
        GLib.idle_add(lambda: request.Response(1, {}))  # The user cancelled the chooser.
        return path


def main(binary, probe):
    DBusGMainLoop(set_as_default=True)
    loop = GLib.MainLoop()
    portal = Portal(dbus.service.BusName("org.freedesktop.portal.Desktop", bus=dbus.SessionBus()))
    thread = Thread(target=loop.run, daemon=True)
    thread.start()
    try:
        with tempfile.TemporaryDirectory(prefix="coffee-open-with-") as temp:
            root = Path(temp)
            a, b = root / "a.ppm", root / "b.ppm"
            for file, rgb in ((a, (200, 10, 15)), (b, (15, 10, 200))):
                file.write_bytes(b"P6\n24 16\n255\n" + bytes(rgb) * (24 * 16))
            ipc, overlay = root / "mpv", root / "osd"
            env = dict(os.environ, COFFEE_LIBMPV=probe, COFFEE_TEST_IPC=str(ipc),
                       COFFEE_TEST_OSD=str(overlay), COFFEE_NO_UPDATE_CHECK="1",
                       XDG_RUNTIME_DIR=temp, XDG_STATE_HOME=str(root / "state"),
                       XDG_CONFIG_HOME=str(root / "config"))
            with (root / "coffee.log").open("w+") as log:
                proc = subprocess.Popen([binary, "--gallery", temp], env=env, stdout=log, stderr=log)
                try:
                    wait(ipc.is_socket, "Coffee IPC did not start")
                    with socket.socket(socket.AF_UNIX) as peer:
                        peer.settimeout(5)
                        peer.connect(str(ipc))
                        with peer.makefile("rwb") as pipe:
                            app = Player(pipe, overlay)
                            wait(lambda: app.label("Gallery · 1 / 2"), "Gallery was not ready")

                            def open_with(x, y):
                                app.call("mouse", x, y)

                                def context_ready():
                                    if app.label("Open With"):
                                        return True
                                    # A cancelled portal request is delivered asynchronously.
                                    app.call("keypress", "MBTN_RIGHT")
                                    return False

                                wait(context_ready, "The photo context menu didn’t open")
                                app.click("Open With")

                            open_with(200, 160)
                            wait(lambda: len(portal.opened) == 1, "No app chooser request for the current photo")
                            dims = app.get("osd-dimensions")
                            x, y = map(int, app.label("b.ppm").groups())
                            lw, lh = map(int, app.ass().splitlines()[0].split())
                            open_with(round(x * dims["w"] / lw), round(y * dims["h"] / lh))
                            wait(lambda: len(portal.opened) == 2, "No app chooser request for the other thumbnail")
                            assert portal.opened == [(a.read_bytes(), True, True), (b.read_bytes(), True, True)]
                            assert app.get("path") == str(a)
                            app.call("keypress", "CLOSE_WIN")
                            assert proc.wait(timeout=8) == 0
                except BaseException:
                    log.seek(0)
                    print(log.read())
                    raise
                finally:
                    if proc.poll() is None:
                        proc.terminate()
                        proc.wait(timeout=8)
    finally:
        loop.quit()
        thread.join(timeout=2)
    print("Verified Open With asks for an app using the exact original file, including a different gallery thumbnail.")


if __name__ == "__main__":
    main(*(str(Path(arg).resolve()) for arg in sys.argv[1:]))

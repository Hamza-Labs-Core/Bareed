"""Manual Windows regression test. Run on an idle desktop with pywin32 installed.
Moves the pointer while testing a separate setup window in a temporary profile.
"""

import argparse
import ctypes
import os
import subprocess
import tempfile
import time
from pathlib import Path

import win32gui as gui
import win32process

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("installer", type=Path)
parser.add_argument("--move-pointer", action="store_true", required=True)
args = parser.parse_args()
user = ctypes.windll.user32
user.SetProcessDpiAwarenessContext(ctypes.c_void_p(-4))


def drag(window, scale, x, y):
    before = gui.GetWindowRect(window)
    point = gui.ClientToScreen(window, (int(x * scale), int(y * scale)))
    user.SetCursorPos(*point)
    time.sleep(0.05)
    if gui.GetCursorPos() != point or gui.WindowFromPoint(point) != window:
        raise RuntimeError("Pointer moved or setup is obscured")
    user.mouse_event(2, 0, 0, 0, 0)
    try:
        time.sleep(0.12)
        for step in range(1, 8):
            user.SetCursorPos(point[0] + 10 * step, point[1] + 6 * step)
            time.sleep(0.045)
    finally:
        user.mouse_event(4, 0, 0, 0, 0)
    time.sleep(0.2)
    after = gui.GetWindowRect(window)
    delta = (after[0] - before[0], after[1] - before[1])
    assert abs(delta[0] - 70) <= 8 and abs(delta[1] - 42) <= 8, (point, delta)


def check(process, root):
    windows = []

    def collect(hwnd, _):
        if (
            win32process.GetWindowThreadProcessId(hwnd)[1] == process.pid
            and gui.GetWindowText(hwnd) == "Bareed Setup"
        ):
            windows.append(hwnd)

    for _ in range(50):
        gui.EnumWindows(collect, None)
        if windows:
            break
        time.sleep(0.1)
    time.sleep(0.8)
    window = windows[0]
    gui.SetWindowPos(window, -1, 320, 250, 0, 0, 1)
    scale = user.GetDpiForWindow(window) / 96
    time.sleep(0.4)
    for point in [(300, 23), (55, 30), (180, 84), (260, 175)]:
        drag(window, scale, *point)

    def click(x, y):
        pos = (int(y * scale) << 16) | int(x * scale)
        for message in (512, 513, 514):
            gui.PostMessage(window, message, int(message == 513), pos)

    click(469, 338)
    for _ in range(100):
        if list(root.rglob("Bareed.lnk")):
            break
        time.sleep(0.1)
    assert (root / "Programs/Bareed/current/Bareed.exe").is_file()
    assert list(root.rglob("Bareed.lnk"))
    time.sleep(0.4)
    click(500, 32)
    assert process.wait(timeout=3) == 0


with tempfile.TemporaryDirectory() as profile:
    old = gui.GetCursorPos()
    app = subprocess.Popen(
        [str(args.installer.resolve())],
        env=dict(os.environ, LOCALAPPDATA=profile, APPDATA=profile),
    )
    try:
        check(app, Path(profile))
    finally:
        user.SetCursorPos(*old)
        if app.poll() is None:
            app.terminate()
            app.wait()

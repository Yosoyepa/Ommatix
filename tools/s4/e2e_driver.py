#!/usr/bin/env python3
"""S4 reduced acceptance protocol, second round (ADR-0017): supervised end-to-end runs.

A minimal MCP 2026-07-28 client (the transport of ``tools/s3/mcp_driver.py``) that runs a
fixed flow N times in one of three authorized applications through ``ommatix serve``. Each
run is:

    observe -> select the target by its exact label (observe_screen) -> execute_action
    (dry_run: false, expected_effect: visual_change; ``type`` for the typing step) ->
    observe again -> check the visible text by OCR where the flow asks for it -> check the
    end state through an OS-side check that does not depend on the engine

Applications and flows (docs/thesis/S4_ACEPTACION_REDUCIDA.md, section "Segunda ronda con
accesibilidad (ADR-0017)"). The reduced flows have their own identifiers, S4R-02 and S4R-03: the
dossier's E2E-02 (editor) and E2E-03 (file explorer) are other cases. The records of earlier
rounds call them E2E-02 and E2E-03 (field ``e2e``, kept so that evidence stays readable); the
records now also carry ``flow_id``:

``testapp``    E2E-01, the controlled test application ``tools/s4/testapp``: the first-round
               click flow (``Sumar`` x3, ``Reiniciar``, ``Activar`` x2, ``Siguiente``,
               ``Anterior``), then a typing step into its text field ``Campo de texto`` (the
               text ``prueba 123``). The OS-side check is the window title, which mirrors the
               state and the typed text (``GetWindowTextW``) after every step.
``calculator`` S4R-02, the Windows 11 Calculator: ``Siete``, ``Más``, ``Ocho``, ``Es igual a``
               (the display must read 15), then the clear control. The clear control is not a
               fixed name: the Calculator's real accessibility names are read from
               ``observe_screen`` before the flow and again before the last click, and the first
               name of ``CLEAR_CONTROLS`` (``Borrar``, ``Borrar todo``, ``Borrar entrada``) that
               exists as a confirmed element is clicked. With none of them in the initial state
               the run fails before any input. The OS-side check is the UI Automation name of
               the display after every click, and it must return to 0 after the clear.
``notepad``    S4R-03, Notepad: open the ``Editar`` menu and close it with a second click on
               ``Editar``. No menu item, tab or caption button is clicked and nothing is typed.
               The menu is "open" or "closed" by its UI Automation ExpandCollapseState, never by
               screen text. Every run starts by checking that the menu is Collapsed, and a run
               that fails with the menu left expanded closes it with one more click on ``Editar``
               through the engine's gate (never a retry loop, and only if it is expanded).

Grounding is by identity, never by name (S4 fourth round, finding 4). Before each click, UI
Automation finds, on the OS side, the one element of the foreground window of the target
application with the requested exact name and the control type that the engine's role stands
for, and records its RuntimeId and AutomationId. More than one match, none, or none of the two
identifiers means no click: the run fails before any input. After the click the element under
the cursor (where SendInput left it), or its parent, must have the same RuntimeId, or the same
AutomationId when the RuntimeId is unavailable, even if its name changed (a toggle such as
``Abrir navegación`` becomes ``Cerrar navegación``). There is no name-only fallback. When the
point query returns a XAML island host (Notepad's menu items are never returned by it), the
client descends into the host's bounded subtree and grounds on the deepest on-screen element
under the point (ISLAND_HOST_CLASSES, ``descend``; sixth round, finding 1). An
``effect_observed`` whose OS-side or grounding check fails is counted as an engine false
success; there must be none.

Two rules sit on top of that (ADR-0022). Before EVERY request that can deliver input, the same
point query (and descent) is read at the centre of the identified element: it must be that
element or have it as parent, and the top-level window there must be the foreground window the
protocol had just required, or nothing is sent (``pre_grounded``). And for the steps on the
CLOSED list ``NAVIGATING_STEPS`` (Explorer's two breadcrumb clicks and Back; no option extends
it), whose click rebuilds the control it clicked, the identity after the click is only recorded
(``post_grounded``): the step's OS-side check is required and decides it.

In a multi-run invocation a safety event (``grounding_wrong``, ``engine_false_success`` or any
abort, POLICY_DENIED included) ends the whole invocation at once: no further request, no further
run, the reason recorded (``safety_stop``) and the operator's stop engaged, as three consecutive
failed runs do. Any other failure lets the next run start.

``--ambiguous-crash`` (IT-05, the test application only, one case, three live requests) is the
ambiguous crash of the dossier: one click on ``Sumar`` is requested through the gate, and the
client kills the engine process it started (``KillAfter``: that Popen handle and nothing else)
after the request was written and before its answer, ``--crash-after-ms`` later (or
``--crash-after-from``: the delay the rule of ``measurement_window`` gives for the last
``--measure-click`` record of a results file). ``--measure-click`` (C0, one live request, nothing
killed) is that measurement: one ordinary click on ``Sumar`` in a fresh engine, its action timings
and its round trip. The engine is started again without a fixed session identifier. The test
application's title counts its clicks (``valor=``), so the OS side says whether the killed click
was delivered (0 or 1, both honest), then the client checks, with no request in between, that the
counter does not move; it repeats the old request_id in the new session (it must be refused,
nothing stored and nothing delivered: ``SESSION_MISMATCH`` or ``STALE_SNAPSHOT``), and then one new
click must add exactly one. The killed engine's stderr must not claim a clean end (``session
ended``). See ``crash_problems`` for every expectation.

``--check-mode`` (Calculator only) is read-only: it starts the Calculator, waits for the
foreground, reads the mode through UI Automation (polled for 2 s) and closes the process it
started; exit 0 when Standard, 1 otherwise. It starts no engine, sends no input and no live
request, and never creates the stop file. ``--calc-standard --max-live 0`` is refused when the
arguments are parsed.

``--calc-standard`` is a separate invocation, run once before the S4R-02 series: it switches
the Calculator to Standard mode with two gated clicks, each with identity grounding: the
navigation toggle, then the pane's Standard item. After the first click it polls UI Automation
(read-only, 3 s in steps of 150 ms) for the one on-screen element with AutomationId ``Standard``
of a list-item-like control type, never records its name, selects the engine's element by
that exact name and requires the click to reach that very element. It verifies the mode through
UI Automation, polled for 2 s after the last click (also when it stops), records the
``grounding_wrong`` and ``engine_false_success`` counters, and closes the Calculator it started.
The mode is Standard when the header's NFC-casefolded name contains «estándar» or «standard» and
no Scientific-only control is on screen; the header's name is recorded only then.

The client declares per-monitor-v2 DPI awareness for its process at start and refuses to run
(exit 2, before the engine starts) when it does not hold, so that the cursor and the windows it
reads through Win32 are in physical pixels, as UI Automation's points and rectangles are
(``declare_one_coordinate_space``; a DPI-unaware client at 150 % mixed the two spaces).

Live input goes only through the engine's gate; this script never injects input itself.
It types only into the test application's field. It starts the test application and the
Calculator itself and closes only the processes it started. Notepad is never started or
closed: one existing window is restored and maximized on the primary monitor (window
management, not input) and minimized again at the end if it was. The operator's stop is
``[safety] stop_file``: the script creates it and ends the protocol on anything unexpected
(the foreground is not the target application maximized on the primary monitor, an
ambiguous label, the live budget exhausted).

Privacy (AGENTS.md rule 7, ADR-0012): nothing is saved but statuses, codes, counts, timings
and booleans (plus Notepad's menu state: Collapsed or Expanded). Screen text stays in memory. ``--mode probe`` prints counts and the attributes
of the flow's own fixed labels (the test application's and the Calculator's); it prints no
label of Notepad, whose restored tabs may hold the owner's text.
"""

from __future__ import annotations

import argparse
import base64
import ctypes
import hashlib
import importlib.util
import json
import os
import re
import subprocess
import sys
import tempfile
import threading
import time
import tomllib
import unicodedata
from collections import Counter
from ctypes import wintypes
from pathlib import Path
from types import MappingProxyType

HERE = Path(__file__).resolve().parent
_spec = importlib.util.spec_from_file_location("s3_driver", HERE.parent / "s3" / "mcp_driver.py")
s3 = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(s3)  # the S3 transport: Server, META, TIMINGS_KEY, Abort

Abort = s3.Abort
PAGE_LIMIT = 50
# The owner's ceiling for the live requests of one round (at most 400). The ledger only
# accumulates across rounds; the round's share is ``ledger - round_start`` (``--round-start``),
# reported as ledger_start..ledger_end.
LIVE_CAP = 400
# The step that switches the Calculator to Standard mode sends two clicks; the rest is room for
# one retry after STALE_SNAPSHOT (nothing delivered).
CALC_STANDARD_MAX_LIVE = 4
CREATE_NO_WINDOW = 0x08000000

# ---- read-only Windows queries ------------------------------------------------------------

user32 = s3.user32
kernel32 = s3.kernel32
user32.FindWindowExW.argtypes = [wintypes.HWND, wintypes.HWND, wintypes.LPCWSTR, wintypes.LPCWSTR]
user32.FindWindowExW.restype = wintypes.HWND
user32.GetClassNameW.argtypes = [wintypes.HWND, wintypes.LPWSTR, ctypes.c_int]
user32.GetWindowTextW.argtypes = [wintypes.HWND, wintypes.LPWSTR, ctypes.c_int]


def _pid(hwnd) -> int:
    pid = wintypes.DWORD()
    user32.GetWindowThreadProcessId(hwnd, ctypes.byref(pid))
    return pid.value


def _exe(pid: int) -> str | None:
    handle = kernel32.OpenProcess(0x1000, False, pid)
    if not handle:
        return None
    try:
        buf = ctypes.create_unicode_buffer(32768)
        size = wintypes.DWORD(len(buf))
        if kernel32.QueryFullProcessImageNameW(handle, 0, buf, ctypes.byref(size)):
            return os.path.basename(buf.value).lower()
        return None
    finally:
        kernel32.CloseHandle(handle)


def _class(hwnd) -> str:
    buf = ctypes.create_unicode_buffer(257)
    user32.GetClassNameW(hwnd, buf, 257)
    return buf.value


def foreground() -> dict:
    """The foreground application as the SendInput actuator resolves it (a frame of
    ApplicationFrameHost.exe stands for its hosted CoreWindow's process), whether its
    window is maximized on the primary monitor, and its pid. No window text is read."""
    hwnd = user32.GetForegroundWindow()
    if not hwnd:
        return {"exe": None, "pid": None, "maximized_primary": False, "hwnd": None, "class": ""}
    pid = _pid(hwnd)
    exe = _exe(pid)
    if _class(hwnd) == "ApplicationFrameWindow" and exe == "applicationframehost.exe":
        core = user32.FindWindowExW(hwnd, None, "Windows.UI.Core.CoreWindow", None)
        pid = _pid(core) if core else None
        exe = _exe(pid) if pid else None
    monitor = user32.MonitorFromWindow(hwnd, 0)
    info = s3.MONITORINFO(cbSize=ctypes.sizeof(s3.MONITORINFO))
    primary = bool(monitor) and bool(user32.GetMonitorInfoW(monitor, ctypes.byref(info)))
    on_primary = primary and bool(info.dwFlags & 1)
    return {"exe": exe, "pid": pid, "maximized_primary": on_primary and bool(user32.IsZoomed(hwnd)),
            "hwnd": hwnd, "class": _class(hwnd)}


WNDENUMPROC = ctypes.WINFUNCTYPE(wintypes.BOOL, wintypes.HWND, wintypes.LPARAM)
user32.EnumWindows.argtypes = [WNDENUMPROC, wintypes.LPARAM]
user32.ShowWindow.argtypes = [wintypes.HWND, ctypes.c_int]
user32.SetWindowPos.argtypes = [wintypes.HWND, wintypes.HWND, ctypes.c_int, ctypes.c_int,
                                ctypes.c_int, ctypes.c_int, wintypes.UINT]
SW_RESTORE, SW_MAXIMIZE = 9, 3
SWP_NOSIZE, SWP_NOZORDER, SWP_NOACTIVATE = 0x0001, 0x0004, 0x0010


def app_windows(pid: int) -> list:
    """The visible top-level windows that show `pid`: its own, or the frames of
    ApplicationFrameHost.exe whose hosted CoreWindow belongs to it."""
    found = []

    def visit(hwnd, _):
        if user32.IsWindowVisible(hwnd):
            if _pid(hwnd) == pid:
                found.append(hwnd)
            elif _class(hwnd) == "ApplicationFrameWindow":
                core = user32.FindWindowExW(hwnd, None, "Windows.UI.Core.CoreWindow", None)
                if core and _pid(core) == pid:
                    found.append(hwnd)
        return True

    user32.EnumWindows(WNDENUMPROC(visit), 0)
    return found


# winit's hidden event target and the input method windows belong to the same process.
HELPER_WINDOW_MARKERS = ("Event Target", "IME", "MSCTFIME")


def is_helper_class(class_name: str) -> bool:
    """Whether a window class is one of the helper windows a GUI process owns besides its main
    window. The event target of winit is VISIBLE (16 x 16 at the origin)."""
    return any(marker in class_name for marker in HELPER_WINDOW_MARKERS)


def on_primary_maximized(hwnd) -> bool:
    monitor = user32.MonitorFromWindow(hwnd, 0)
    info = s3.MONITORINFO(cbSize=ctypes.sizeof(s3.MONITORINFO))
    ok = bool(monitor) and bool(user32.GetMonitorInfoW(monitor, ctypes.byref(info)))
    return ok and bool(info.dwFlags & 1) and bool(user32.IsZoomed(hwnd))


def place_on_primary(pid: int) -> int:
    """Window management, not input: moves the main windows of a process the protocol started
    to the primary monitor and maximizes them (the Calculator remembers the monitor where
    it last closed). Returns how many windows were moved. A helper window of the process (the
    visible winit event target) is never touched: maximizing it activated it, so it became
    the foreground window and passed for the maximized application (eighth-round fix, finding 2)."""
    moved = 0
    for hwnd in app_windows(pid):
        if is_helper_class(_class(hwnd)) or on_primary_maximized(hwnd):
            continue
        user32.ShowWindow(hwnd, SW_RESTORE)
        user32.SetWindowPos(hwnd, None, 100, 100, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE)
        user32.ShowWindow(hwnd, SW_MAXIMIZE)
        moved += 1
    return moved


SW_MINIMIZE = 6
user32.SetForegroundWindow.argtypes = [wintypes.HWND]
user32.IsIconic.argtypes = [wintypes.HWND]


def maximize_on_primary(hwnd) -> None:
    """Window management, not input: restore, move to the primary monitor, maximize."""
    user32.ShowWindow(hwnd, SW_RESTORE)
    user32.SetWindowPos(hwnd, None, 100, 100, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE)
    user32.ShowWindow(hwnd, SW_MAXIMIZE)


def window_title(hwnd) -> str:
    """Only ever called on the test application's own window."""
    buf = ctypes.create_unicode_buffer(512)
    user32.GetWindowTextW(hwnd, buf, 512)
    return buf.value


class LASTINPUTINFO(ctypes.Structure):
    _fields_ = [("cbSize", wintypes.UINT), ("dwTime", wintypes.DWORD)]


def idle_seconds() -> float:
    """Seconds since the last input event of the session (the owner's or injected)."""
    info = LASTINPUTINFO(cbSize=ctypes.sizeof(LASTINPUTINFO))
    user32.GetLastInputInfo(ctypes.byref(info))
    return round(((kernel32.GetTickCount() - info.dwTime) & 0xFFFFFFFF) / 1000, 1)


def pids_of(image: str) -> set[int]:
    out = subprocess.run(["tasklist", "/FI", f"IMAGENAME eq {image}", "/FO", "CSV", "/NH"],
                         capture_output=True, text=True, check=False).stdout
    pids = set()
    for line in out.splitlines():
        parts = [p.strip('"') for p in line.split('","')]
        if len(parts) > 1 and parts[0].lower() == image.lower():
            pids.add(int(parts[1]))
    return pids


user32.GetWindowRect.argtypes = [wintypes.HWND, ctypes.POINTER(wintypes.RECT)]
user32.AttachThreadInput.argtypes = [wintypes.DWORD, wintypes.DWORD, wintypes.BOOL]
kernel32.GetCurrentThreadId.restype = wintypes.DWORD
def pick_main_window(windows: list[tuple[int, str, int]]) -> int | None:
    """The main window among (handle, class name, area) tuples: the largest one that is not a
    helper window. In the third S4 round AppActivate(pid) did not bring the test application
    to the foreground (164 requests over 333 s), while the process also owns a helper window
    that enumeration lists; activation therefore targets the main window explicitly."""
    main = [w for w in windows if not is_helper_class(w[1])]
    return max(main, key=lambda w: w[2])[0] if main else None


def main_window(pid: int) -> int | None:
    """The main window of `pid` (see pick_main_window)."""
    found = []
    for hwnd in app_windows(pid):
        rect = wintypes.RECT()
        user32.GetWindowRect(hwnd, ctypes.byref(rect))
        area = max(0, rect.right - rect.left) * max(0, rect.bottom - rect.top)
        found.append((hwnd, _class(hwnd), area))
    return pick_main_window(found)


def bring_to_front(hwnd) -> bool:
    """Window management, not input. Attaches this thread to the input queue of the foreground
    thread, which lets SetForegroundWindow succeed past the foreground lock, then detaches.
    AttachThreadInput shares input state; it sends no key or mouse event. Returns whether
    `hwnd` became the foreground window."""
    fg_thread = user32.GetWindowThreadProcessId(user32.GetForegroundWindow(), None)
    me = kernel32.GetCurrentThreadId()
    attached = bool(fg_thread) and fg_thread != me and bool(user32.AttachThreadInput(me, fg_thread, True))
    try:
        return bool(user32.SetForegroundWindow(hwnd))
    finally:
        if attached:
            user32.AttachThreadInput(me, fg_thread, False)


# ---- activation under the Windows foreground lock (eighth round, finding 2) -------------------
#
# A background process cannot take the foreground (the taskbar button of the window flashes
# instead). Everything below is window management: no key, no mouse event, no click on the
# taskbar, no SystemParametersInfo and no change to any user setting. Each method is tried in
# turn and verified with GetForegroundWindow; the first that works is recorded by name.
SW_SHOW = 5
HWND_TOPMOST, HWND_NOTOPMOST = -1, -2
SWP_NOMOVE, SWP_SHOWWINDOW = 0x0002, 0x0040
ACTIVATION_SETTLE_S = 0.15
user32.BringWindowToTop.argtypes = [wintypes.HWND]
user32.SetActiveWindow.argtypes = [wintypes.HWND]
user32.GetForegroundWindow.restype = wintypes.HWND
user32.GetWindowThreadProcessId.argtypes = [wintypes.HWND, ctypes.c_void_p]
user32.GetWindowThreadProcessId.restype = wintypes.DWORD


def _threads(hwnd) -> tuple[int, int, int]:
    """(this thread, the foreground window's thread, `hwnd`'s thread)."""
    return (kernel32.GetCurrentThreadId(),
            user32.GetWindowThreadProcessId(user32.GetForegroundWindow(), None),
            user32.GetWindowThreadProcessId(hwnd, None))


class _Attached:
    """AttachThreadInput(a, b) for the duration of a block: shares input state between two
    threads, sends no event."""

    def __init__(self, pairs: list[tuple[int, int]]):
        self.pairs = [(a, b) for a, b in pairs if a and b and a != b]
        self.done: list[tuple[int, int]] = []

    def __enter__(self):
        for a, b in self.pairs:
            if user32.AttachThreadInput(a, b, True):
                self.done.append((a, b))
        return self

    def __exit__(self, *exc):
        for a, b in reversed(self.done):
            user32.AttachThreadInput(a, b, False)


def _show_for_activation(hwnd) -> None:
    user32.ShowWindow(hwnd, SW_RESTORE if user32.IsIconic(hwnd) else SW_SHOW)


def _activate_attach_foreground(hwnd) -> None:
    """The client's thread joins the foreground window's input queue, then SetForegroundWindow."""
    me, fg, _ = _threads(hwnd)
    with _Attached([(me, fg)]):
        user32.SetForegroundWindow(hwnd)


def _activate_attach_show_top(hwnd) -> None:
    """The same, with the window shown (restored when minimized), raised and made active."""
    me, fg, _ = _threads(hwnd)
    with _Attached([(me, fg)]):
        _show_for_activation(hwnd)
        user32.BringWindowToTop(hwnd)
        user32.SetForegroundWindow(hwnd)
        user32.SetActiveWindow(hwnd)


def _activate_attach_all_topmost(hwnd) -> None:
    """The window's own thread joins the foreground queue too, and the window is flipped to
    topmost and back before the request (z-order only)."""
    me, fg, own = _threads(hwnd)
    with _Attached([(me, fg), (own, fg)]):
        _show_for_activation(hwnd)
        flags = SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW
        user32.SetWindowPos(hwnd, wintypes.HWND(HWND_TOPMOST), 0, 0, 0, 0, flags)
        user32.SetWindowPos(hwnd, wintypes.HWND(HWND_NOTOPMOST), 0, 0, 0, 0, flags)
        user32.BringWindowToTop(hwnd)
        user32.SetForegroundWindow(hwnd)


ACTIVATION_METHODS = (("attach_foreground", _activate_attach_foreground),
                      ("attach_show_top", _activate_attach_show_top),
                      ("attach_all_topmost", _activate_attach_all_topmost))


def foreground_hwnd() -> int:
    return int(user32.GetForegroundWindow() or 0)


def activate_window(hwnd, methods=ACTIVATION_METHODS, foreground_now=foreground_hwnd,
                    pause=time.sleep, polls: int = 3) -> str | None:
    """Asks for the foreground for `hwnd` (by handle, never by process) with each method in
    turn and verifies with GetForegroundWindow. Returns the name of the method after which
    `hwnd` is the foreground window (``already_foreground`` when it was), or None when none
    worked. A method that raises is skipped."""
    hwnd = int(hwnd)
    if foreground_now() == hwnd:
        return "already_foreground"
    for name, apply in methods:
        try:
            apply(hwnd)
        except OSError:
            continue
        for _ in range(polls):
            if foreground_now() == hwnd:
                return name
            pause(ACTIVATION_SETTLE_S / polls)
    return None


def window_facts(hwnd) -> dict:
    """What a failed activation records about one window (never its title)."""
    monitor = user32.MonitorFromWindow(hwnd, 0)
    info = s3.MONITORINFO(cbSize=ctypes.sizeof(s3.MONITORINFO))
    known = bool(monitor) and bool(user32.GetMonitorInfoW(monitor, ctypes.byref(info)))
    return {"class": _class(hwnd), "visible": bool(user32.IsWindowVisible(hwnd)),
            "iconic": bool(user32.IsIconic(hwnd)), "zoomed": bool(user32.IsZoomed(hwnd)),
            "primary_monitor": known and bool(info.dwFlags & 1)}


def process_windows(pid: int) -> list:
    """Every top-level window of `pid`, visible or not (a diagnostic only)."""
    found = []

    def visit(hwnd, _):
        if _pid(hwnd) == pid:
            found.append(hwnd)
        return True

    user32.EnumWindows(WNDENUMPROC(visit), 0)
    return found


def activation_diagnostic(pid: int | None, hwnd=None) -> dict:
    """Read-only record for a window that did not reach the foreground: the top-level windows
    of the process (class, visible, iconic, zoomed, on the primary monitor), or just `hwnd`,
    and the foreground window's class and process image. Never a title."""
    windows = [hwnd] if hwnd is not None else process_windows(pid) if pid is not None else []
    front = user32.GetForegroundWindow()
    return {"windows": [window_facts(h) for h in windows],
            "foreground": {"class": _class(front) if front else None,
                           "exe": _exe(_pid(front)) if front else None}}


CALC_DISPLAY_PS = r"""
[Console]::OutputEncoding = [System.Text.Encoding]::UTF8
Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes
$root = [System.Windows.Automation.AutomationElement]::RootElement
$win = $root.FindFirst([System.Windows.Automation.TreeScope]::Descendants,
  (New-Object System.Windows.Automation.PropertyCondition(
    [System.Windows.Automation.AutomationElement]::AutomationIdProperty, 'CalculatorResults')))
if ($win) { [Console]::Out.Write($win.Current.Name) }
"""


# The element at a point and two ancestors, as ``RuntimeId, AutomationId, ControlType,
# ClassName`` rows. The class name is how the client recognises a XAML island host
# (ISLAND_HOST_CLASSES); the name of an element is never read.
UIA_AT_PS = r"""
[Console]::OutputEncoding = [System.Text.Encoding]::UTF8
Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes, WindowsBase
$p = New-Object System.Windows.Point([double]__X__, [double]__Y__)
$e = [System.Windows.Automation.AutomationElement]::FromPoint($p)
$rows = @()
for ($i = 0; $e -and $i -lt 3; $i++) {
  $rid = ''
  try { $rid = ($e.GetRuntimeId() -join '.') } catch {}
  $type = $e.Current.ControlType.ProgrammaticName -replace '^ControlType\.', ''
  $rows += ($rid + "`t" + $e.Current.AutomationId + "`t" + $type + "`t" + $e.Current.ClassName)
  $e = [System.Windows.Automation.TreeWalker]::ControlViewWalker.GetParent($e)
}
[Console]::Out.Write(($rows -join "`n"))
"""

# The ControlView subtree of the XAML island host under a point (S4 sixth round, finding 1):
# one row per element in depth-first order, ``index, parent, depth, RuntimeId, AutomationId,
# ControlType, ClassName, IsOffscreen, X, Y, Width, Height``, bounded to __MAXN__ elements below
# the host and __MAXD__ levels, then ``#end<TAB>1`` when the bound cut the walk and ``#end<TAB>0``
# when it did not. The host is found again by point and must keep its RuntimeId, else the script
# prints ``#host_changed``. It reads identifiers, types, classes and rectangles: never a name,
# a value or a pattern, and it sends nothing.
UIA_ISLAND_WALK_PS = r"""
[Console]::OutputEncoding = [System.Text.Encoding]::UTF8
Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes, WindowsBase
$ErrorActionPreference = 'Stop'
$p = New-Object System.Windows.Point([double]__X__, [double]__Y__)
$island = [System.Windows.Automation.AutomationElement]::FromPoint($p)
$hostRid = ''
if ($island) { try { $hostRid = ($island.GetRuntimeId() -join '.') } catch {} }
if ($hostRid -ne '__HOST_RID__') { [Console]::Out.Write('#host_changed'); exit }
$walker = [System.Windows.Automation.TreeWalker]::ControlViewWalker
$script:rows = New-Object System.Collections.ArrayList
$script:truncated = 0
function Add-Row($el, $depth, $parent) {
  $rid = ''
  try { $rid = ($el.GetRuntimeId() -join '.') } catch {}
  $type = $el.Current.ControlType.ProgrammaticName -replace '^ControlType\.', ''
  $r = $el.Current.BoundingRectangle
  $x = 0; $y = 0; $w = 0; $h = 0
  if (-not $r.IsEmpty) {
    $x = [int][Math]::Round($r.X); $y = [int][Math]::Round($r.Y)
    $w = [int][Math]::Round($r.Width); $h = [int][Math]::Round($r.Height)
  }
  $index = $script:rows.Count
  [void]$script:rows.Add(($index.ToString() + "`t" + $parent + "`t" + $depth + "`t" + $rid + "`t" +
    $el.Current.AutomationId + "`t" + $type + "`t" + $el.Current.ClassName + "`t" +
    [int]$el.Current.IsOffscreen + "`t" + $x + "`t" + $y + "`t" + $w + "`t" + $h))
  return $index
}
function Walk-Children($el, $depth, $index) {
  $child = $walker.GetFirstChild($el)
  while ($child) {
    if ($depth -ge __MAXD__ -or ($script:rows.Count - 1) -ge __MAXN__) { $script:truncated = 1; return }
    $i = Add-Row $child ($depth + 1) $index
    Walk-Children $child ($depth + 1) $i
    if ($script:truncated) { return }
    $child = $walker.GetNextSibling($child)
  }
}
$root = Add-Row $island 0 -1
Walk-Children $island 0 $root
[void]$script:rows.Add("#end`t" + $script:truncated)
[Console]::Out.Write(($script:rows -join "`n"))
"""

# The centre of the one on-screen element of the window with the exact name and one of the
# control types, as ``X<TAB>Y``; nothing when it is not exactly one. No name is printed.
UIA_ELEMENT_CENTRE_PS = r"""
[Console]::OutputEncoding = [System.Text.Encoding]::UTF8
Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes, WindowsBase
$root = [System.Windows.Automation.AutomationElement]::FromHandle([IntPtr]__HWND__)
$name = [System.Text.Encoding]::UTF8.GetString([Convert]::FromBase64String('__NAME__'))
$types = '__TYPES__'.Split(',')
$cond = New-Object System.Windows.Automation.PropertyCondition(
  [System.Windows.Automation.AutomationElement]::NameProperty, $name)
$found = @()
foreach ($c in $root.FindAll([System.Windows.Automation.TreeScope]::Descendants, $cond)) {
  $type = $c.Current.ControlType.ProgrammaticName -replace '^ControlType\.', ''
  if (($types -contains $type) -and -not $c.Current.IsOffscreen) { $found += $c }
}
if ($found.Count -eq 1) {
  $r = $found[0].Current.BoundingRectangle
  [Console]::Out.Write([string][int][Math]::Round($r.X + $r.Width / 2) + "`t" +
    [string][int][Math]::Round($r.Y + $r.Height / 2))
}
"""

# The elements of a window with an exact name and one of the given control types. Names are
# never printed: only the identifiers, the control type and whether the element is off screen.
UIA_IDENTITY_PS = r"""
[Console]::OutputEncoding = [System.Text.Encoding]::UTF8
Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes
$root = [System.Windows.Automation.AutomationElement]::FromHandle([IntPtr]__HWND__)
$name = [System.Text.Encoding]::UTF8.GetString([Convert]::FromBase64String('__NAME__'))
$types = '__TYPES__'.Split(',')
$cond = New-Object System.Windows.Automation.PropertyCondition(
  [System.Windows.Automation.AutomationElement]::NameProperty, $name)
$rows = @()
foreach ($e in $root.FindAll([System.Windows.Automation.TreeScope]::Descendants, $cond)) {
  $type = $e.Current.ControlType.ProgrammaticName -replace '^ControlType\.', ''
  if ($types -notcontains $type) { continue }
  $rid = ''
  try { $rid = ($e.GetRuntimeId() -join '.') } catch {}
  $rows += ($rid + "`t" + $e.Current.AutomationId + "`t" + $type + "`t" + [int]$e.Current.IsOffscreen)
}
[Console]::Out.Write(($rows -join "`n"))
"""

# The Calculator's mode, read through UI Automation: the header (AutomationId "Header"; the first
# on-screen one, else the first), its control type, how many Header elements there are, and how
# many of the Scientific-only controls are on screen.
CALC_MODE_PS = r"""
[Console]::OutputEncoding = [System.Text.Encoding]::UTF8
Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes
$root = [System.Windows.Automation.AutomationElement]::FromHandle([IntPtr]__HWND__)
$headers = @($root.FindAll([System.Windows.Automation.TreeScope]::Descendants,
  (New-Object System.Windows.Automation.PropertyCondition(
    [System.Windows.Automation.AutomationElement]::AutomationIdProperty, 'Header'))))
$header = $null
foreach ($h in $headers) { if (-not $h.Current.IsOffscreen) { $header = $h; break } }
if (-not $header -and $headers.Count -gt 0) { $header = $headers[0] }
$sci = 0
foreach ($b in '__SCIENTIFIC__'.Split(',')) {
  $name = [System.Text.Encoding]::UTF8.GetString([Convert]::FromBase64String($b))
  $cond = New-Object System.Windows.Automation.PropertyCondition(
    [System.Windows.Automation.AutomationElement]::NameProperty, $name)
  foreach ($e in $root.FindAll([System.Windows.Automation.TreeScope]::Descendants, $cond)) {
    if (-not $e.Current.IsOffscreen) { $sci++ }
  }
}
if ($header) {
  $type = $header.Current.ControlType.ProgrammaticName -replace '^ControlType\.', ''
  [Console]::Out.Write("1`t" + $header.Current.Name + "`t" + $sci + "`t" + $type + "`t" + $headers.Count)
}
else { [Console]::Out.Write("0`t`t" + $sci + "`t`t0") }
"""

# The elements of a window with an exact AutomationId, as ``RuntimeId, AutomationId, ControlType,
# IsOffscreen, Name`` rows with the name in base64 (a tab or a newline in a name must not break the
# row). Read-only; the client keeps the name in memory only and never records it.
UIA_BY_AUTOMATION_ID_PS = r"""
[Console]::OutputEncoding = [System.Text.Encoding]::UTF8
Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes
$root = [System.Windows.Automation.AutomationElement]::FromHandle([IntPtr]__HWND__)
$cond = New-Object System.Windows.Automation.PropertyCondition(
  [System.Windows.Automation.AutomationElement]::AutomationIdProperty, '__AID__')
$rows = @()
foreach ($e in $root.FindAll([System.Windows.Automation.TreeScope]::Descendants, $cond)) {
  $type = $e.Current.ControlType.ProgrammaticName -replace '^ControlType\.', ''
  $rid = ''
  try { $rid = ($e.GetRuntimeId() -join '.') } catch {}
  $name = [Convert]::ToBase64String([System.Text.Encoding]::UTF8.GetBytes($e.Current.Name))
  $rows += ($rid + "`t" + $e.Current.AutomationId + "`t" + $type + "`t" + [int]$e.Current.IsOffscreen +
    "`t" + $name)
}
[Console]::Out.Write(($rows -join "`n"))
"""

MENU_STATE_PS = r"""
[Console]::OutputEncoding = [System.Text.Encoding]::UTF8
Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes
$root = [System.Windows.Automation.AutomationElement]::FromHandle([IntPtr]__HWND__)
$name = [System.Text.Encoding]::UTF8.GetString([Convert]::FromBase64String('__NAME__'))
$cond = New-Object System.Windows.Automation.PropertyCondition(
  [System.Windows.Automation.AutomationElement]::NameProperty, $name)
$states = @()
foreach ($e in $root.FindAll([System.Windows.Automation.TreeScope]::Descendants, $cond)) {
  $pattern = $null
  if ($e.TryGetCurrentPattern([System.Windows.Automation.ExpandCollapsePattern]::Pattern, [ref]$pattern)) {
    $states += $pattern.Current.ExpandCollapseState.ToString()
  }
}
[Console]::Out.Write(($states -join ","))
"""

# Read-only diagnostic of Notepad's menu step (S4 fifth round, finding 1): the element under a
# point and up to 4 ancestors, as ``RuntimeId, AutomationId, ControlType, ClassName,
# ExpandCollapseState`` rows. Never a name or a value: identifiers, types and states only.
UIA_DIAG_HEAD_PS = r"""
[Console]::OutputEncoding = [System.Text.Encoding]::UTF8
Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes, WindowsBase
"""
UIA_DIAG_WALK_PS = r"""
$rows = @()
for ($i = 0; $e -and $i -lt 5; $i++) {
  $rid = ''
  try { $rid = ($e.GetRuntimeId() -join '.') } catch {}
  $type = $e.Current.ControlType.ProgrammaticName -replace '^ControlType\.', ''
  $state = ''
  try {
    $pattern = $null
    if ($e.TryGetCurrentPattern([System.Windows.Automation.ExpandCollapsePattern]::Pattern, [ref]$pattern)) {
      $state = $pattern.Current.ExpandCollapseState.ToString()
    }
  } catch {}
  $rows += ($rid + "`t" + $e.Current.AutomationId + "`t" + $type + "`t" + $e.Current.ClassName + "`t" + $state)
  $e = [System.Windows.Automation.TreeWalker]::ControlViewWalker.GetParent($e)
}
[Console]::Out.Write(($rows -join "`n"))
"""
# The point is the centre of the one on-screen element of the window with the exact name and
# one of the control types (the element the click is about to reach); no row otherwise.
UIA_DIAG_AT_ELEMENT_PS = UIA_DIAG_HEAD_PS + r"""
$root = [System.Windows.Automation.AutomationElement]::FromHandle([IntPtr]__HWND__)
$name = [System.Text.Encoding]::UTF8.GetString([Convert]::FromBase64String('__NAME__'))
$types = '__TYPES__'.Split(',')
$cond = New-Object System.Windows.Automation.PropertyCondition(
  [System.Windows.Automation.AutomationElement]::NameProperty, $name)
$found = @()
foreach ($c in $root.FindAll([System.Windows.Automation.TreeScope]::Descendants, $cond)) {
  $type = $c.Current.ControlType.ProgrammaticName -replace '^ControlType\.', ''
  if (($types -contains $type) -and -not $c.Current.IsOffscreen) { $found += $c }
}
$e = $null
if ($found.Count -eq 1) {
  $r = $found[0].Current.BoundingRectangle
  $p = New-Object System.Windows.Point(($r.X + $r.Width / 2), ($r.Y + $r.Height / 2))
  $e = [System.Windows.Automation.AutomationElement]::FromPoint($p)
}
""" + UIA_DIAG_WALK_PS
UIA_DIAG_AT_POINT_PS = UIA_DIAG_HEAD_PS + r"""
$p = New-Object System.Windows.Point([double]__X__, [double]__Y__)
$e = [System.Windows.Automation.AutomationElement]::FromPoint($p)
""" + UIA_DIAG_WALK_PS

# ---- one coordinate space (lab session I-1, 2026-11-26; CHANGELOG 1.0.127) ------------------
#
# Every point and rectangle the client reads through UI Automation (its PowerShell scripts:
# element centres, the island walk, FromPoint) is in physical pixels, whatever the DPI awareness
# of the reading process. The client's own Win32 reads (GetCursorPos, WindowFromPoint,
# GetWindowRect) follow the awareness of the calling thread: in a DPI-unaware process at a scale
# other than 100 % they are logical pixels (at 150 %, physical / 1.5). Mixing the two broke both
# checks of ADR-0022 on a laptop at 150 % (agent-run, exploratory session I-1): the cursor after
# the click read about two thirds of its physical value, so the walk descended beside the item,
# and WindowFromPoint took the item's physical centre as logical and landed in the menu's popup
# window. At 100 % the two spaces coincide, which is why the supervised rounds never saw it.
#
# So the client declares per-monitor-v2 awareness for its PROCESS once, at start, before any
# window, cursor or UI Automation call, then READS what holds at the process and thread levels;
# only per-monitor v2 at both passes. Otherwise it refuses to run (exit 2, before the engine is
# started): there is no fall-back to the mixed spaces. The point reads compared with UI
# Automation (cursor, root_window_at) refuse to read until it holds. The checks' rules
# (ADR-0022) are unchanged.
DPI_PER_MONITOR_AWARE_V2 = -4  # DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2
DPI_AWARENESS_WORDS = {0: "unaware", 1: "system", 2: "per_monitor"}
DPI_LEVELS = ("process", "thread")  # both must be read back, and both must be v2
ONE_SPACE = {"established": False}


class Win32Dpi:
    """The Win32 calls the declaration needs, behind one small interface (the tests give a fake)."""

    def __init__(self):
        self.user32 = ctypes.WinDLL("user32", use_last_error=True)
        self.kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
        for name, restype, argtypes in (
                ("SetProcessDpiAwarenessContext", wintypes.BOOL, [ctypes.c_void_p]),
                ("GetThreadDpiAwarenessContext", ctypes.c_void_p, []),
                ("GetDpiAwarenessContextForProcess", ctypes.c_void_p, [wintypes.HANDLE]),
                ("AreDpiAwarenessContextsEqual", wintypes.BOOL, [ctypes.c_void_p, ctypes.c_void_p]),
                ("GetAwarenessFromDpiAwarenessContext", ctypes.c_int, [ctypes.c_void_p])):
            function = getattr(self.user32, name)
            function.restype, function.argtypes = restype, argtypes
        self.kernel32.GetCurrentProcess.restype = wintypes.HANDLE

    def request_per_monitor_v2(self) -> None:
        # Its result decides nothing: it fails when an awareness was already set (by a manifest
        # or an earlier call), which may or may not be per-monitor v2. What holds is read below.
        self.user32.SetProcessDpiAwarenessContext(ctypes.c_void_p(DPI_PER_MONITOR_AWARE_V2))

    def contexts(self) -> dict:
        return {"process": self.user32.GetDpiAwarenessContextForProcess(
                    self.kernel32.GetCurrentProcess()),
                "thread": self.user32.GetThreadDpiAwarenessContext()}

    def is_per_monitor_v2(self, context) -> bool:
        return bool(self.user32.AreDpiAwarenessContextsEqual(
            ctypes.c_void_p(context), ctypes.c_void_p(DPI_PER_MONITOR_AWARE_V2)))

    def awareness(self, context) -> int:
        return int(self.user32.GetAwarenessFromDpiAwarenessContext(ctypes.c_void_p(context)))


def declare_one_coordinate_space(api=None) -> str | None:
    """Declares per-monitor-v2 DPI awareness for the process and reads back what holds at the
    process and thread levels. Returns None when both are per-monitor v2 (and marks the space as
    established), or the reason the client must not run. Read-only towards every other window."""
    try:
        api = Win32Dpi() if api is None else api
        api.request_per_monitor_v2()
        found = {}
        for level, context in api.contexts().items():
            if not context:
                found[level] = "unreadable"
            elif api.is_per_monitor_v2(context):
                found[level] = "per_monitor_v2"
            else:
                found[level] = DPI_AWARENESS_WORDS.get(api.awareness(context), "unknown")
    except (OSError, AttributeError, TypeError, ValueError) as error:
        return f"cannot declare DPI awareness ({type(error).__name__}); refusing to run"
    # Both levels, by name, each per-monitor v2: a level that was not read is a refusal, and
    # so is a level the declaration does not know.
    for level in DPI_LEVELS:
        found.setdefault(level, "not_read")
    if set(found) != set(DPI_LEVELS) or any(word != "per_monitor_v2" for word in found.values()):
        levels = ", ".join(f"{level} {word}" for level, word in sorted(found.items()))
        return ("the process is not per-monitor-v2 DPI aware (" + levels + "): its Win32 "
                "points would not be in UI Automation's space; refusing to run")
    ONE_SPACE["established"] = True
    return None


def require_one_coordinate_space() -> None:
    """A point read compared with UI Automation's points refuses to run in the mixed spaces."""
    if not ONE_SPACE["established"]:
        raise RuntimeError("DPI awareness was not declared: a Win32 point would not be in UI "
                           "Automation's space (declare_one_coordinate_space first)")


user32.GetCursorPos.argtypes = [ctypes.POINTER(wintypes.POINT)]


def cursor() -> tuple[int, int]:
    require_one_coordinate_space()
    pt = wintypes.POINT()
    user32.GetCursorPos(ctypes.byref(pt))
    return int(pt.x), int(pt.y)


GA_ROOT = 2
user32.WindowFromPoint.argtypes = [wintypes.POINT]
user32.WindowFromPoint.restype = wintypes.HWND
user32.GetAncestor.argtypes = [wintypes.HWND, wintypes.UINT]
user32.GetAncestor.restype = wintypes.HWND


def root_window_at(point: tuple[int, int]) -> int | None:
    """The top-level window that receives a click at `point` (WindowFromPoint, GA_ROOT). A
    read-only query, in the declared per-monitor-v2 space (physical pixels, as UI Automation)."""
    require_one_coordinate_space()
    hwnd = user32.WindowFromPoint(wintypes.POINT(int(point[0]), int(point[1])))
    if not hwnd:
        return None
    root = user32.GetAncestor(hwnd, GA_ROOT)
    return int(root or hwnd)


def uia_identify(hwnd, label: str, control_types: tuple[str, ...]) -> list[dict] | None:
    """The elements of window `hwnd` named exactly `label` whose UI Automation control type is
    one of `control_types`, as identity rows (see parse_identity_rows); None when the read
    failed. An OS-side read: no input, and the name is never printed."""
    script = (UIA_IDENTITY_PS.replace("__HWND__", str(int(hwnd)))
              .replace("__NAME__", base64.b64encode(label.encode("utf-8")).decode("ascii"))
              .replace("__TYPES__", ",".join(control_types)))
    try:
        out = subprocess.run(["powershell", "-NoProfile", "-Command", script],
                             capture_output=True, text=True, encoding="utf-8", errors="replace",
                             check=False, creationflags=CREATE_NO_WINDOW, timeout=60).stdout
    except subprocess.TimeoutExpired:
        return None
    return parse_identity_rows(out)


def uia_standard_items(hwnd) -> list[dict] | None:
    """The elements of window `hwnd` whose AutomationId is CALC_STANDARD_AUTOMATION_ID (see
    parse_standard_item_rows); None when the read failed. An OS-side read: no input."""
    script = (UIA_BY_AUTOMATION_ID_PS.replace("__HWND__", str(int(hwnd)))
              .replace("__AID__", CALC_STANDARD_AUTOMATION_ID))
    try:
        out = subprocess.run(["powershell", "-NoProfile", "-Command", script],
                             capture_output=True, text=True, encoding="utf-8", errors="replace",
                             check=False, creationflags=CREATE_NO_WINDOW, timeout=60).stdout
    except subprocess.TimeoutExpired:
        return None
    return parse_standard_item_rows(out)


def read_calc_signals(hwnd) -> dict:
    """The Calculator's mode and the signals it comes from, through UI Automation (see
    calc_signals). An OS-side read: no input."""
    script = (CALC_MODE_PS.replace("__HWND__", str(int(hwnd)))
              .replace("__SCIENTIFIC__", ",".join(
                  base64.b64encode(n.encode("utf-8")).decode("ascii") for n in SCIENTIFIC_ONLY)))
    try:
        out = subprocess.run(["powershell", "-NoProfile", "-Command", script],
                             capture_output=True, text=True, encoding="utf-8", errors="replace",
                             check=False, creationflags=CREATE_NO_WINDOW, timeout=60).stdout
    except subprocess.TimeoutExpired:
        return calc_signals(None)
    return calc_signals(parse_calc_mode(out))


def read_calc_mode(hwnd) -> str:
    """The Calculator's mode through UI Automation (see calc_mode): standard, other, unknown."""
    return read_calc_signals(hwnd)["mode"]


# The element UI Automation reports with keyboard focus, as ``pid TAB class TAB control type TAB
# top-level window class``. Read-only; never a name or a value. The engine attests the foreground
# application through this element (src/adapters/accessibility), so when it is not in the
# application the engine reads no accessibility evidence from it.
UIA_FOCUS_OWNER_PS = r"""
[Console]::OutputEncoding = [System.Text.Encoding]::UTF8
Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes
$f = [System.Windows.Automation.AutomationElement]::FocusedElement
if ($f) {
  $w = [System.Windows.Automation.TreeWalker]::ControlViewWalker
  $root = [System.Windows.Automation.AutomationElement]::RootElement
  $top = $f
  for ($i = 0; $i -lt 64; $i++) {
    $p = $w.GetParent($top)
    if (-not $p -or [System.Windows.Automation.Automation]::Compare($p, $root)) { break }
    $top = $p
  }
  $type = $f.Current.ControlType.ProgrammaticName -replace '^ControlType\.', ''
  [Console]::Out.Write("$($f.Current.ProcessId)`t$($f.Current.ClassName)`t$type`t$($top.Current.ClassName)")
}
"""


def parse_focus_owner(output: str) -> dict | None:
    """``{pid, class, control_type, top_level_class}`` from UIA_FOCUS_OWNER_PS; None when the
    output does not have that shape (nothing had focus, or the read failed)."""
    parts = output.strip("\r\n").split("\t")
    if len(parts) != 4 or not parts[0].strip().isdigit():
        return None
    return {"pid": int(parts[0]), "class": parts[1].strip(), "control_type": parts[2].strip(),
            "top_level_class": parts[3].strip()}


def uia_focus_owner() -> dict | None:
    try:
        out = subprocess.run(["powershell", "-NoProfile", "-Command", UIA_FOCUS_OWNER_PS],
                             capture_output=True, text=True, encoding="utf-8", errors="replace",
                             check=False, creationflags=CREATE_NO_WINDOW, timeout=30).stdout
    except subprocess.TimeoutExpired:
        return None
    return parse_focus_owner(out)


def uia_chain_at(x: int, y: int) -> list[dict]:
    """The UI Automation element at a point and its two ancestors, as rows (RuntimeId,
    AutomationId, ControlType, ClassName; never the name). SendInput leaves the cursor on the
    click point, so this tells, independently of the engine, which control the click reached
    (see ground_chain for the elements inside a XAML island)."""
    script = UIA_AT_PS.replace("__X__", str(int(x))).replace("__Y__", str(int(y)))
    out = subprocess.run(["powershell", "-NoProfile", "-Command", script],
                         capture_output=True, text=True, encoding="utf-8", errors="replace",
                         check=False,
                         creationflags=CREATE_NO_WINDOW, timeout=30).stdout
    return parse_point_rows(out)


def island_walk_script(x: int, y: int, host_runtime_id: str) -> str:
    return (UIA_ISLAND_WALK_PS.replace("__X__", str(int(x))).replace("__Y__", str(int(y)))
            .replace("__HOST_RID__", host_runtime_id)
            .replace("__MAXN__", str(DESCENT_MAX_ELEMENTS))
            .replace("__MAXD__", str(DESCENT_MAX_DEPTH)))


def uia_island_walk(x: int, y: int, host_runtime_id: str) -> tuple[list[dict], bool] | None:
    """The bounded ControlView subtree of the island host at a point (see UIA_ISLAND_WALK_PS):
    its rows and whether the bound cut the walk, or None when it could not be read. An OS-side
    read: no input, and no name."""
    if not re.fullmatch(r"[0-9.\-]*", host_runtime_id):  # only ever interpolated as digits
        return None
    try:
        out = subprocess.run(["powershell", "-NoProfile", "-Command",
                              island_walk_script(x, y, host_runtime_id)],
                             capture_output=True, text=True, encoding="utf-8", errors="replace",
                             check=False, creationflags=CREATE_NO_WINDOW, timeout=60).stdout
    except subprocess.TimeoutExpired:
        return None
    return parse_island_walk(out)


def uia_element_centre(hwnd, label: str, control_types: tuple[str, ...]) -> tuple[int, int] | None:
    """The centre of the one on-screen element of `hwnd` named `label` with one of the control
    types, or None when it is not exactly one or unreadable. The name is never printed."""
    script = (UIA_ELEMENT_CENTRE_PS.replace("__HWND__", str(int(hwnd)))
              .replace("__NAME__", base64.b64encode(label.encode("utf-8")).decode("ascii"))
              .replace("__TYPES__", ",".join(control_types)))
    try:
        out = subprocess.run(["powershell", "-NoProfile", "-Command", script],
                             capture_output=True, text=True, encoding="utf-8", errors="replace",
                             check=False, creationflags=CREATE_NO_WINDOW, timeout=60).stdout
    except subprocess.TimeoutExpired:
        return None
    parts = out.strip().split("\t")
    if len(parts) != 2 or not all(re.fullmatch(r"-?\d+", part) for part in parts):
        return None
    return int(parts[0]), int(parts[1])


def notepad_menu_state(hwnd) -> str | None:
    """The ExpandCollapseState of Notepad's `Editar` menu bar item (Collapsed or Expanded),
    read through UI Automation of the window `hwnd`; None when it is not exactly one item
    or unreadable. An OS-side read: no input, and it does not depend on the screen's text."""
    script = (MENU_STATE_PS.replace("__HWND__", str(int(hwnd)))
              .replace("__NAME__", base64.b64encode(NOTEPAD_MENU.encode("utf-8")).decode("ascii")))
    try:
        out = subprocess.run(["powershell", "-NoProfile", "-Command", script],
                             capture_output=True, text=True, encoding="utf-8", errors="replace",
                             check=False, creationflags=CREATE_NO_WINDOW, timeout=60).stdout
    except subprocess.TimeoutExpired:
        return None
    return parse_menu_state(out)


def parse_diag_rows(output: str) -> list[dict]:
    """Rows of ``RuntimeId<TAB>AutomationId<TAB>ControlType<TAB>ClassName<TAB>State`` as printed
    by the diagnostic scripts; a row of another shape is dropped."""
    rows = []
    for line in output.splitlines():
        parts = line.rstrip("\r").split("\t")
        if len(parts) != 5:
            continue
        rows.append({"runtime_id": parts[0].strip(), "automation_id": parts[1].strip(),
                     "control_type": parts[2].strip().removeprefix("ControlType."),
                     "class_name": parts[3].strip(), "expand_state": parts[4].strip()})
    return rows


def run_diag(script: str) -> list[dict] | None:
    """One read-only diagnostic script; None when it timed out. No input is sent."""
    try:
        out = subprocess.run(["powershell", "-NoProfile", "-Command", script],
                             capture_output=True, text=True, encoding="utf-8", errors="replace",
                             check=False, creationflags=CREATE_NO_WINDOW, timeout=60).stdout
    except subprocess.TimeoutExpired:
        return None
    return parse_diag_rows(out)


def uia_diag_at_element(hwnd, label: str, control_types: tuple[str, ...]) -> list[dict] | None:
    """The diagnostic chain under the centre of the one on-screen element of `hwnd` named
    `label` (before the click). The name is never printed."""
    return run_diag(UIA_DIAG_AT_ELEMENT_PS.replace("__HWND__", str(int(hwnd)))
                    .replace("__NAME__", base64.b64encode(label.encode("utf-8")).decode("ascii"))
                    .replace("__TYPES__", ",".join(control_types)))


def uia_diag_at_cursor() -> list[dict] | None:
    """The diagnostic chain under the mouse cursor (after the click, where SendInput left it)."""
    x, y = cursor()
    return run_diag(UIA_DIAG_AT_POINT_PS.replace("__X__", str(x)).replace("__Y__", str(y)))


def diag_record(rows: list[dict], expected_runtime_id: str) -> list[dict]:
    """The recorded form of a diagnostic chain: per element its depth (0 is the element under
    the point), control type, automation id, class name, ExpandCollapse state and whether its
    RuntimeId is the one seen before the click. The RuntimeIds themselves are not recorded."""
    return [{"depth": depth, "control_type": row["control_type"],
             "automation_id": row["automation_id"], "class_name": row["class_name"],
             "expand_state": row["expand_state"],
             "same_runtime_id": bool(expected_runtime_id and row["runtime_id"]
                                     and expected_runtime_id == row["runtime_id"])}
            for depth, row in enumerate(rows[:5])]


def calculator_display() -> str | None:
    """The Calculator display's UI Automation name (e.g. "La pantalla muestra 15"), read
    through .NET UI Automation in a separate PowerShell; only its last number is used."""
    out = subprocess.run(["powershell", "-NoProfile", "-Command", CALC_DISPLAY_PS],
                         capture_output=True, text=True, encoding="utf-8", errors="replace",
                         check=False,
                         creationflags=CREATE_NO_WINDOW, timeout=30).stdout.strip()
    if not out:
        return None
    digits = re.findall(r"-?\d[\d.,]*", out)
    return digits[-1] if digits else ""


# ---- flows --------------------------------------------------------------------------------

TESTAPP_TITLE = "Ommatix S4 prueba [valor={} estado={} pagina={} texto={}]"
TESTAPP_MARK = "texto="  # the title's field that mirrors the typed text
TEXT_FIELD = "Campo de texto"  # the test application's field, by its accessible name
TYPED_TEXT = "prueba 123"  # disposable; typed into that field only
CALC_BUTTONS = ("Siete", "Más", "Ocho", "Es igual a")  # Spanish Windows names
# The clear controls the flow accepts, in order of preference, by exact accessible name. In
# Scientific mode after "Es igual a" no "Borrar" existed in the third S4 round (the tree had
# "Quitar entrada", "Borrar toda la memoria" and "Borrar toda el historial", which are other
# controls and are never in this list). Whichever of these exists is clicked.
CLEAR_CONTROLS = ("Borrar", "Borrar todo", "Borrar entrada")
# The navigation toggle in its closed state and the Standard entry of the pane, by exact label
# (Spanish Windows names). Scientific-only controls (present only in that mode) and the header
# texts that stand for Standard mode.
CALC_NAV_LABEL = "Abrir navegación"
CALC_HEADER_AUTOMATION_ID = "Header"
# The pane's Standard item is found by its AutomationId in UI Automation (seventh round, finding
# C1), never by its text alone: its Name is accepted only from a closed set, and only a control
# type of a closed list of list-item-like controls counts. Its Name is not a condition (eighth
# round, finding 1: the real name is not one the client knew): the item is the one on-screen
# element with that AutomationId, with a RuntimeId. The name is read into memory only, to select
# the engine's element by exact label, and is never written to a record or a log. It is polled
# for a bounded time after the navigation click, because the pane opens with an animation.
CALC_STANDARD_AUTOMATION_ID = "Standard"
STANDARD_ITEM_TYPES = ("ListItem", "TreeItem", "TabItem", "MenuItem", "RadioButton")
STANDARD_POLL_WINDOW_S = 3.0
STANDARD_POLL_STEP_S = 0.15
SCIENTIFIC_ONLY = ("Alternar grados", "Notación científica")
# The header is application chrome, not user data. The mode is Standard when its NFC-casefolded
# name CONTAINS one of these (the owner switched the Calculator by hand and the exact-name list
# still read `other`) and no Scientific-only control is on screen.
STANDARD_HEADER_FRAGMENTS = ("estándar", "standard")
# After the last click the mode is polled, bounded: the Calculator redraws and saves its mode
# with a delay, so a single read right after the click is not conclusive.
CALC_MODE_POLL_S = 2.0
CALC_MODE_POLL_STEP_S = 0.5
CARDINALS = ("cero", "uno", "dos", "tres", "cuatro", "cinco", "seis", "siete", "ocho", "nueve")
NOTEPAD_MENU = "Editar"
# UI Automation ExpandCollapseState of the menu bar item: the OS-side truth of "open" and
# "closed" (screen text never decides it).
MENU_OPEN, MENU_CLOSED = "Expanded", "Collapsed"
# A step whose end state the OCR does not check: only its OS-side check decides.
NOT_BY_OCR = {"present": (), "absent": ()}

def testapp_title(value: int, state: str, page: int, text: str = "") -> str:
    return TESTAPP_TITLE.format(value, state, page, text)


# The UI Automation control types that each contract role stands for: the inverse of the
# accessibility adapter's `role_of` (src/adapters/accessibility/src/lib.rs). A role the table
# does not know (`text_node`, `icon_button`) has no UI Automation control and is never clicked.
ROLE_CONTROL_TYPES = {
    "button": ("Button", "SplitButton"),
    "input": ("Edit", "Document"),
    "checkbox": ("CheckBox",),
    "dropdown": ("ComboBox",),
    "unknown": ("Edit", "Document", "RadioButton", "MenuItem", "TabItem", "ListItem",
                "TreeItem", "DataItem", "Hyperlink", "HeaderItem"),
}


# Every UI Automation control type, for the read-only diagnosis of a step that found no
# usable target (counts and types of the elements of the window with the step's name).
ANY_CONTROL_TYPE = (
    "AppBar", "Button", "Calendar", "CheckBox", "ComboBox", "Custom", "DataGrid", "DataItem",
    "Document", "Edit", "Group", "Header", "HeaderItem", "Hyperlink", "Image", "List",
    "ListItem", "Menu", "MenuBar", "MenuItem", "Pane", "ProgressBar", "RadioButton",
    "ScrollBar", "SemanticZoom", "Separator", "Slider", "Spinner", "SplitButton", "StatusBar",
    "Tab", "TabItem", "Table", "Text", "Thumb", "TitleBar", "ToolBar", "ToolTip", "Tree",
    "TreeItem", "Window")


def parse_identity_rows(output: str) -> list[dict]:
    """Rows of ``RuntimeId<TAB>AutomationId<TAB>ControlType[<TAB>IsOffscreen]`` as printed by
    the UI Automation scripts. A row that does not have that shape is dropped."""
    rows = []
    for line in output.splitlines():
        parts = line.rstrip("\r").split("\t")
        if len(parts) not in (3, 4):
            continue
        rows.append({"runtime_id": parts[0].strip(), "automation_id": parts[1].strip(),
                     "control_type": parts[2].strip().removeprefix("ControlType."),
                     "offscreen": len(parts) == 4 and parts[3].strip() == "1"})
    return rows


def identity_decision(rows: list[dict] | None) -> tuple[str, dict | None]:
    """Whether a click may go ahead, from the on-screen elements that match the target's name
    and control type: ``ok`` only for exactly one that has a RuntimeId or an AutomationId.
    ``unreadable``, ``not_found``, ``ambiguous`` and ``unidentifiable`` mean no click. An
    off-screen element cannot receive the engine's click, so it is not a candidate."""
    if rows is None:
        return "unreadable", None
    candidates = [r for r in rows if not r["offscreen"]]
    if not candidates:
        return "not_found", None
    if len(candidates) > 1:
        return "ambiguous", None
    found = candidates[0]
    if not found["runtime_id"] and not found["automation_id"]:
        return "unidentifiable", None
    return "ok", found


def parse_standard_item_rows(output: str) -> list[dict]:
    """Rows of ``RuntimeId<TAB>AutomationId<TAB>ControlType<TAB>IsOffscreen<TAB>Name(base64)`` as
    printed by UIA_BY_AUTOMATION_ID_PS; a row of another shape is dropped, and a name that is
    not valid base64 UTF-8 is kept as an empty name (which is in no set)."""
    rows = []
    for line in output.splitlines():
        parts = line.rstrip("\r").split("\t")
        if len(parts) != 5:
            continue
        try:
            name = base64.b64decode(parts[4].strip(), validate=True).decode("utf-8")
        except ValueError:  # binascii.Error and UnicodeDecodeError are ValueErrors
            name = ""
        rows.append({"runtime_id": parts[0].strip(), "automation_id": parts[1].strip(),
                     "control_type": parts[2].strip().removeprefix("ControlType."),
                     "offscreen": parts[3].strip() == "1", "name": name})
    return rows


def is_standard_item_row(row: dict) -> bool:
    """A row with the Standard item's AutomationId and a control type of STANDARD_ITEM_TYPES."""
    return (row["automation_id"] == CALC_STANDARD_AUTOMATION_ID
            and row["control_type"] in STANDARD_ITEM_TYPES)


def standard_item_decision(rows: list[dict] | None) -> tuple[str, dict | None]:
    """Whether the pane's Standard item was found: ``ok`` only for exactly one on-screen item
    with a RuntimeId, whatever its Name is. The item returned carries its name in NFC, for the
    caller's memory only (it selects the engine's element by exact label). ``unreadable``,
    ``not_found``, ``ambiguous`` and ``unidentifiable`` mean no click. An off-screen element
    cannot receive the engine's click, so it is not a candidate."""
    if rows is None:
        return "unreadable", None
    found = [r for r in rows if is_standard_item_row(r) and not r["offscreen"]]
    if not found:
        return "not_found", None
    if len(found) > 1:
        return "ambiguous", None
    item = found[0]
    if not item["runtime_id"]:
        return "unidentifiable", None
    return "ok", {**item, "name": unicodedata.normalize("NFC", item["name"])}


def standard_item_record(status: str, rows: list[dict] | None, polls: int, waited_s: float) -> dict:
    """What the poll for the Standard item records: the decision, counts, the item's control
    type and AutomationId when exactly one. The item's name is never recorded."""
    found = [r for r in rows or [] if is_standard_item_row(r) and not r["offscreen"]]
    record = {"status": status, "polls": polls, "waited_ms": round(waited_s * 1000),
              "window_s": STANDARD_POLL_WINDOW_S, "step_s": STANDARD_POLL_STEP_S,
              "candidates": len(found),
              "offscreen_ignored": sum(1 for r in rows or []
                                       if is_standard_item_row(r) and r["offscreen"]),
              "control_type": None, "automation_id": None, "stopped_by": None}
    if len(found) == 1:
        record.update(control_type=found[0]["control_type"],
                      automation_id=found[0]["automation_id"])
    return record


def identity_hit(expected: dict, chain: list[dict]) -> bool:
    """Whether the control under the cursor (or its parent) is the element found before the
    click: the same RuntimeId, or the same AutomationId when the RuntimeId is unavailable on
    either side. The name is never compared, so a toggle that renames itself still matches.
    An unreadable chain does not confirm anything."""
    for row in chain[:2]:
        if expected["runtime_id"] and row["runtime_id"]:
            if expected["runtime_id"] == row["runtime_id"]:
                return True
        elif expected["automation_id"] and expected["automation_id"] == row["automation_id"]:
            return True
    return False


# ---- navigating clicks (ADR-0022; S4 tenth round, finding 15) ----------------------------------
#
# A click that navigates rebuilds the control it clicked (E2E-03's breadcrumb: the folder changes
# and the address bar is drawn again), so the element under the cursor afterwards may have another
# RuntimeId or sit deeper than the parent that identity_hit reads. For such a step the identity
# after the click is recorded (``post_grounded``) but not required; the step's OS-side check
# (the window's folder) is required and is its success criterion. The list of those steps is CLOSED
# and written here, per flow, by step number: no option, flag or configuration extends it, and
# docs/thesis/S4_ACEPTACION_REDUCIDA.md names the same list. Every other step keeps the identity
# check after the click exactly as before. Before ANY click, navigating or not, the point is
# grounded (``Protocol.pre_click_grounding``).
NAVIGATING_STEPS = MappingProxyType({"explorer": (1, 2, 3)})
# The counters of a run's record whose presence is a safety event that ends the invocation.
# keys_without_focus: a key reached a field the engine had not confirmed (BDD-35, decoy round).
# duplicate_delivery: the counter moved without a request, or by more than the request (IT-05).
SAFETY_COUNTERS = ("grounding_wrong", "engine_false_success", "keys_without_focus",
                   "duplicate_delivery")
CHAIN_RECORD_ROWS = 6


def chain_record(chain: list[dict], expected: dict) -> list[dict]:
    """The recorded form of a grounding chain: per element its depth (0 is the element under the
    point), control type, AutomationId, class name and whether it is the identified element
    (identity_hit's comparison). No name and no RuntimeId is recorded."""
    rows = []
    for depth, row in enumerate(chain[:CHAIN_RECORD_ROWS]):
        rows.append({"depth": depth, "control_type": row.get("control_type", ""),
                     "automation_id": row.get("automation_id", ""),
                     "class_name": row.get("class_name", ""),
                     "is_identified": identity_hit(expected, [row])})
    return rows


# ---- XAML islands (S4 sixth round, finding 1; docs/reviews/2026-10-14-s4-fifth-round.md) ----
#
# In Notepad the point query (``AutomationElement.FromPoint``) never returns the menu item: it
# returns the XAML island host (a Pane of class ``Microsoft.UI.Content.DesktopChildSiteBridge``),
# the window and the desktop, so "the element under the cursor or its parent" cannot confirm it.
# The rule: when the element the point query returns is an island host (a closed list), the
# client descends into the host's ControlView subtree, bounded, and takes the DEEPEST on-screen
# element whose BoundingRectangle contains the point. Two or more elements at that deepest level
# (elements at one level are never nested in each other) are ambiguous; a walk that reached the
# bound, an unreadable walk and a host that changed confirm nothing. The chain is that element
# followed by its ancestors up to the host, and identity_hit applies to it unchanged. Any other
# class of element: the point query's chain, exactly as before.
ISLAND_HOST_CLASSES = ("Microsoft.UI.Content.DesktopChildSiteBridge",)
DESCENT_MAX_ELEMENTS = 500  # elements visited below the host
DESCENT_MAX_DEPTH = 16  # levels below the host
NO_DESCENT = {"descended": False}


def parse_point_rows(output: str) -> list[dict]:
    """Rows of ``RuntimeId<TAB>AutomationId<TAB>ControlType<TAB>ClassName`` as printed by
    UIA_AT_PS; a row of another shape is dropped."""
    rows = []
    for line in output.splitlines():
        parts = line.rstrip("\r").split("\t")
        if len(parts) != 4:
            continue
        rows.append({"runtime_id": parts[0].strip(), "automation_id": parts[1].strip(),
                     "control_type": parts[2].strip().removeprefix("ControlType."),
                     "class_name": parts[3].strip(), "offscreen": False})
    return rows


def parse_island_walk(output: str) -> tuple[list[dict], bool] | None:
    """The rows and the truncation flag printed by UIA_ISLAND_WALK_PS, or None when the output
    is not a complete, well-formed walk (no ``#end`` line, a row of another shape, a parent that
    does not precede its child, a depth that does not follow its parent's)."""
    rows: list[dict] = []
    truncated = None
    for line in output.splitlines():
        parts = line.rstrip("\r").split("\t")
        if truncated is not None:
            return None  # nothing follows the end line
        if parts[0] == "#end":
            if len(parts) != 2 or parts[1] not in ("0", "1"):
                return None
            truncated = parts[1] == "1"
            continue
        if len(parts) != 12:
            return None
        try:
            index, parent, depth, x, y, w, h = (int(parts[i]) for i in (0, 1, 2, 8, 9, 10, 11))
        except ValueError:
            return None
        if index != len(rows) or (index == 0) != (parent == -1) or parent >= index:
            return None
        if depth != (0 if index == 0 else rows[parent]["depth"] + 1):
            return None
        rows.append({"index": index, "parent": parent, "depth": depth,
                     "runtime_id": parts[3].strip(), "automation_id": parts[4].strip(),
                     "control_type": parts[5].strip().removeprefix("ControlType."),
                     "class_name": parts[6].strip(), "offscreen": parts[7].strip() == "1",
                     "rect": (x, y, w, h)})
    if truncated is None or not rows:
        return None
    return rows, truncated


def is_island_host(row: dict | None) -> bool:
    """Whether a point query's element is a XAML island host (a closed, explicit class list)."""
    return bool(row) and row.get("class_name", "") in ISLAND_HOST_CLASSES


def rect_contains(rect: tuple[int, int, int, int], point: tuple[int, int]) -> bool:
    x, y, w, h = rect
    return w > 0 and h > 0 and x <= point[0] < x + w and y <= point[1] < y + h


def descend(point: tuple[int, int], host: dict, read_walk) -> tuple[list[dict], dict]:
    """The island rule. `read_walk(x, y, host_runtime_id)` returns the bounded walk of the host
    (rows, truncated) or None. Returns (chain, record): the chain is the deepest on-screen
    element that contains `point` followed by its ancestors up to the host, or empty when nothing
    can be confirmed; the record says how it ended, with counts and identifiers only, no names."""
    record = {"descended": True, "status": "unreadable", "depth": None, "visited": 0,
              "truncated": False, "ambiguous": False,
              "max_elements": DESCENT_MAX_ELEMENTS, "max_depth": DESCENT_MAX_DEPTH}
    host_rid = host.get("runtime_id", "")
    try:
        walk = read_walk(point[0], point[1], host_rid) if host_rid else None
    except (OSError, subprocess.SubprocessError):
        walk = None
    if walk is None:
        return [], record
    rows, truncated = walk
    if not rows or rows[0]["runtime_id"] != host_rid:
        record["status"] = "host_changed"
        return [], record
    below = rows[1:]
    record["visited"] = len(below)
    record["truncated"] = (bool(truncated) or len(below) > DESCENT_MAX_ELEMENTS
                           or any(r["depth"] > DESCENT_MAX_DEPTH for r in below))
    if record["truncated"]:
        record["status"] = "truncated"
        return [], record
    hits = [r for r in below if not r["offscreen"] and rect_contains(r["rect"], point)]
    if not hits:
        record["status"] = "not_found"
        return [], record
    deepest = max(r["depth"] for r in hits)
    top = [r for r in hits if r["depth"] == deepest]
    if len(top) > 1:
        record.update(status="ambiguous", ambiguous=True)
        return [], record
    chain, row = [], top[0]
    while True:
        chain.append({key: row[key] for key in
                      ("runtime_id", "automation_id", "control_type", "class_name", "offscreen")})
        if row["index"] == 0:
            break
        row = rows[row["parent"]]
    record.update(status="ok", depth=deepest, control_type=top[0]["control_type"],
                  automation_id=top[0]["automation_id"])
    return chain, record


def ground_chain(point: tuple[int, int], read_chain, read_walk) -> tuple[list[dict], dict]:
    """The chain that grounds a click at `point` and the record of the descent: the point
    query's chain as read, unless its first element is an island host (see descend)."""
    chain = read_chain(point[0], point[1])
    if not chain or not is_island_host(chain[0]):
        return chain, dict(NO_DESCENT)
    return descend(point, chain[0], read_walk)


def nfc_fold(text: str) -> str:
    return unicodedata.normalize("NFC", text).casefold()


def parse_calc_mode(output: str) -> dict | None:
    """The CALC_MODE_PS read as ``{"header": the name, or None when there is no header,
    "scientific_controls": ..., "control_type": the header's, or None, "headers": how many Header
    elements}``; None when the output is not of that shape."""
    parts = output.strip("\r\n").split("\t")
    if (len(parts) != 5 or parts[0] not in ("0", "1") or not parts[2].strip().isdigit()
            or not parts[4].strip().isdigit()):
        return None
    present = parts[0] == "1"
    control_type = parts[3].strip().removeprefix("ControlType.") or None
    return {"header": parts[1] if present else None, "scientific_controls": int(parts[2]),
            "control_type": control_type if present else None, "headers": int(parts[4])}


def header_matches(header: str | None) -> bool:
    """Whether the header's NFC-casefolded name contains a STANDARD_HEADER_FRAGMENTS entry."""
    if not header or not header.strip():
        return False
    folded = nfc_fold(header.strip())
    return any(fragment in folded for fragment in STANDARD_HEADER_FRAGMENTS)


def calc_mode(header: str | None, scientific_controls: int) -> str:
    """The Calculator's mode from the two UI Automation signals: ``standard`` only when the
    header says so (header_matches) and no Scientific-only control is on screen; ``other``
    when the header names another mode; ``unknown`` when the header is missing or the signals
    disagree."""
    if not header or not header.strip():
        return "unknown"
    if header_matches(header):
        return "standard" if scientific_controls == 0 else "unknown"
    return "other"


def calc_signals(reading: dict | None) -> dict:
    """The mode and the record of the signals it comes from (a parse_calc_mode result; None
    when the read failed). The header's control type and AutomationId, how many Header elements
    exist and the length of its name are always recorded; the header's name only when it matches
    the closed rule (``header_matched``): any other name is never recorded."""
    if reading is None:
        return {"mode": "unknown", "readable": False}
    header = reading["header"]
    record = {"mode": calc_mode(header, reading["scientific_controls"]), "readable": True,
              "header_present": header is not None,
              "header_automation_id": CALC_HEADER_AUTOMATION_ID if header is not None else None,
              "header_control_type": reading["control_type"],
              "headers": reading["headers"],
              "header_name_chars": len(header.strip()) if header is not None else None,
              "header_matched": header_matches(header),
              "scientific_controls": reading["scientific_controls"]}
    if record["header_matched"]:
        record["header_name"] = unicodedata.normalize("NFC", header.strip())
    return record


def value_check(v: int) -> dict:
    """The counter shows exactly the word of `v` among the first five values."""
    return {"present": [CARDINALS[v]], "absent": [w for w in CARDINALS[:5] if w != CARDINALS[v]]}


def testapp_flow(focus_click: bool = False) -> dict:
    t = testapp_title
    # --focus-click is superseded by ADR-0018 and stays off: the engine now confirms keyboard
    # focus on the field between the focusing click and the keys, so no extra click is
    # needed. It is kept only so old command lines still parse. (A type that arrived in the
    # frame of its own focusing click was dropped by the field: egui handles text before it
    # grants focus; S4 report, second round.)
    focus = [(TEXT_FIELD, NOT_BY_OCR, t(0, "off", 1))] if focus_click else []
    return {
        "exe": "ommatix-testapp.exe",
        "initial": {"present": ["cero", "apagado", "Primera"],
                    "absent": ["uno", "dos", "tres", "encendido", "Segunda"]},
        # (label, OCR check afterwards, OS-side check: the window title[, text to type]).
        "steps": [
            ("Sumar", value_check(1), t(1, "off", 1)),
            ("Sumar", value_check(2), t(2, "off", 1)),
            ("Sumar", value_check(3), t(3, "off", 1)),
            ("Reiniciar", value_check(0), t(0, "off", 1)),
            ("Activar", {"present": ["encendido"], "absent": ["apagado"]}, t(0, "on", 1)),
            ("Activar", {"present": ["apagado"], "absent": ["encendido"]}, t(0, "off", 1)),
            ("Siguiente", {"present": ["Segunda"], "absent": ["Primera"]}, t(0, "off", 2)),
            ("Anterior", {"present": ["Primera"], "absent": ["Segunda"]}, t(0, "off", 1)),
            *focus,
            (TEXT_FIELD, NOT_BY_OCR, t(0, "off", 1, TYPED_TEXT), TYPED_TEXT),
        ],
        "vocabulary": {"Contador", "Interruptor", "Paginador", "Sumar", "Restar", "Reiniciar",
                       "Activar", "Siguiente", "Anterior", "Valor:", "Estado:", "página",
                       "apagado", "encendido", "Primera", "Segunda", "Texto", TEXT_FIELD,
                       *CARDINALS},
    }


def candidates(spec) -> tuple[str, ...]:
    """The accessible names a step may click: its label, or an ordered tuple of alternatives."""
    return spec if isinstance(spec, tuple) else (spec,)


def pick_control(elements: list[dict], spec) -> str | None:
    """The label to click for a step: `spec` itself, or the first name of an ordered tuple of
    alternatives that exists among the confirmed elements, by exact label. Never a name that is
    not in the tuple. Uniqueness is the caller's check (`Protocol.target` stops on ambiguity)."""
    confirmed = Counter(e.get("label", "").strip() for e in elements
                        if e.get("actionability") == "confirmed")
    for label in candidates(spec):
        if confirmed.get(label):
            return label
    return None


def calculator_flow() -> dict:
    """S4R-02, the Windows 11 Calculator: 7 + 8 = 15, then clear. The buttons are selected
    by their UI Automation names, which the engine reports as accessibility labels
    (ADR-0017). The clear control is whichever of CLEAR_CONTROLS exists when it is needed:
    the third S4 round showed that "Borrar" can be absent after "Es igual a" in Scientific
    mode, so the flow does not depend on one name. The display is checked after every click
    through its UI Automation name, not by OCR: Windows OCR does not read the single-glyph
    keys (S4 report, finding 3); after the clear it must read 0."""
    return {
        "exe": "calculatorapp.exe",
        # Every key of the flow and at least one clear control must exist before any input.
        "initial": {"exact": list(CALC_BUTTONS), "any_of": CLEAR_CONTROLS},
        "initial_display": "0",
        # (label or ordered alternatives, OCR check (none), OS-side check: the display's
        # number after the click)
        "steps": [
            ("Siete", NOT_BY_OCR, "7"),
            ("Más", NOT_BY_OCR, "7"),
            ("Ocho", NOT_BY_OCR, "8"),
            ("Es igual a", NOT_BY_OCR, "15"),
            (CLEAR_CONTROLS, NOT_BY_OCR, "0"),
        ],
        "vocabulary": {*CALC_BUTTONS, *CLEAR_CONTROLS},
        "vocabulary_re": None,
    }


def notepad_flow() -> dict:
    """Opens the Editar menu and closes it with a second click on Editar. `Ver` is not
    used: on this desktop a second, non-menu `Ver` was visible (S4 report). The menu's state
    is its UI Automation ExpandCollapseState: Collapsed before, Expanded after the first
    click, Collapsed after the second (never read from the screen's text)."""
    return {
        "exe": "notepad.exe",
        "initial": NOT_BY_OCR,
        "steps": [(NOTEPAD_MENU, NOT_BY_OCR, MENU_OPEN),
                  (NOTEPAD_MENU, NOT_BY_OCR, MENU_CLOSED)],
        "vocabulary": set(),  # Notepad's labels are never printed (its tabs hold owner text)
        "vocabulary_re": None,
    }


def parse_menu_state(output: str) -> str | None:
    """The ExpandCollapseState a PowerShell read printed: exactly one element with the
    pattern, in a state the protocol knows. Anything else (none, several, another state) is
    None: the menu's state is unknown and nothing is assumed."""
    states = [s.strip() for s in output.strip().split(",") if s.strip()]
    if len(states) == 1 and states[0] in (MENU_OPEN, MENU_CLOSED):
        return states[0]
    return None


def menu_start_failure(state: str | None) -> str | None:
    """Why a Notepad run may not start: the Edit menu must be Collapsed, a real check (a
    first call that merely records a baseline accepted an open menu in the third round)."""
    if state == MENU_CLOSED:
        return None
    return f"the Edit menu is not closed at the start (state: {state or 'unknown'})"


def needs_menu_restore(state: str | None) -> bool:
    """Only a menu that is expanded is closed again after a failure."""
    return state == MENU_OPEN


FLOWS = {"testapp": testapp_flow, "calculator": calculator_flow, "notepad": notepad_flow}
E2E_ID = {"testapp": "E2E-01", "calculator": "E2E-02", "notepad": "E2E-03"}
# The reduced protocol's own flow identifiers (docs/thesis/S4_ACEPTACION_REDUCIDA.md): the dossier's
# E2E-02 (editor) and E2E-03 (file explorer) are other flows. The records keep their `e2e` field
# (recorded evidence refers to it) and carry `flow_id` going forward.
FLOW_ID = {"testapp": "E2E-01", "calculator": "S4R-02", "notepad": "S4R-03"}

# ---- the ambiguous crash (IT-05) and its measurement (C0) ----------------------------------
# One click on the test application's Sumar, the engine killed while the request is open. The
# kill delay is not a constant: it is derived from one measured ordinary click (C0,
# --measure-click), as the midpoint between the moment that click left and the moment its answer
# came back:
#   delivered_ms = action_gate + action_freshness + action_delivery (+ action_focus), engine side
#   rtt_ms       = the client's round trip of the same request
#   kill delay   = round((delivered_ms + rtt_ms) / 2), accepted only when delivered_ms < delay < rtt_ms
# The kill then lands after the click left (the counter says whether it did) and before the answer.
# The guard range covers the measured envelope (S3 section 9 and the S4 reports): deliveries of
# 14 to 30 ms and round trips of clicks of 68 to 100 ms. A delay outside it is refused. A run where
# the answer comes first is reported as not exercised and never retried (the request is spent).
CRASH_TARGET = "Sumar"
CRASH_AFTER_MS_RANGE = (15, 100)
MEASURE_LIVE_REQUESTS = 1  # C0: one ordinary click, nothing killed
CRASH_LIVE_REQUESTS = 3  # the crashed click, its repetition in the new session, one new click
CRASH_STABLE_SAMPLES = 3  # one read per second with no request in between
SESSION_END = "session ended"
TESTAPP_VALOR = re.compile(r"valor=(\d+)")


def testapp_valor(title: str) -> int | None:
    """The click counter of the test application, from its window title (``valor=N``)."""
    match = TESTAPP_VALOR.search(title)
    return int(match.group(1)) if match else None


DELIVERY_STAGES = ("action_gate", "action_freshness", "action_delivery")  # before the click leaves


def measurement_window(stages: dict, rtt_ms: float | None) -> dict:
    """The kill window of IT-05 from one measured ordinary click (C0). The click has left when
    the engine finished its gate, its freshness capture and its delivery (`action_focus` is 0 for
    a click and is added when reported); the answer comes at the client's round trip. Their
    midpoint is the kill delay: the request was written, the click left, and the answer has not
    come. `delivered_ms` is None when the engine did not report the stages."""
    if rtt_ms is None or not all(name in stages for name in DELIVERY_STAGES):
        return {"delivered_ms": None, "rtt_ms": None if rtt_ms is None else round(rtt_ms, 1),
                "suggested_ms": None, "window_ok": False}
    delivered = round(sum(stages[name] for name in DELIVERY_STAGES)
                      + stages.get("action_focus", 0.0), 3)
    suggested = int(round((delivered + rtt_ms) / 2))
    low, high = CRASH_AFTER_MS_RANGE
    return {"delivered_ms": delivered, "rtt_ms": round(rtt_ms, 1), "suggested_ms": suggested,
            "window_ok": delivered < suggested < rtt_ms and low <= suggested <= high}


def crash_delay_from(record: dict) -> int:
    """The kill delay of IT-05, taken from a C0 record: the suggested delay of a measurement that
    was a normal click (effect observed, delivered, the counter from 0 to 1) and whose window
    holds. Anything else gives no delay and is refused before any live request."""
    measurement = record.get("measurement") or {}
    if record.get("kind") != "measure-click":
        raise Abort("the record is not a measurement of a click")
    if not record.get("success"):
        raise Abort("the measuring click did not behave as a normal click; measure again")
    if not measurement.get("window_ok"):
        raise Abort(f"the measured window does not hold (delivered {measurement.get('delivered_ms')}"
                    f" ms, round trip {measurement.get('rtt_ms')} ms)")
    return int(measurement["suggested_ms"])


def last_measurement(path: Path) -> dict:
    """The last C0 record of a results file (JSON lines); Abort when the file has none."""
    try:
        lines = path.read_text(encoding="utf-8").splitlines()
    except OSError as error:
        raise Abort(f"the measurement file cannot be read: {type(error).__name__}") from error
    records = [json.loads(line) for line in lines if line.strip()]
    measures = [record for record in records if record.get("kind") == "measure-click"]
    if not measures:
        raise Abort("the measurement file holds no measure-click record")
    return measures[-1]


def kill_window(answered: bool, fired: bool) -> str:
    """How the engine ended around the request: ``crashed_mid_request`` (the client killed it
    after the request was written and before any answer: the case), ``response_first`` (the
    answer came before the kill: the case was not exercised), ``kill_after_answer`` (the timer
    fired after the answer) or ``unprompted_exit`` (the engine ended without the client's kill)."""
    if fired and not answered:
        return "crashed_mid_request"
    if answered and not fired:
        return "response_first"
    if answered:
        return "kill_after_answer"
    return "unprompted_exit"


def crash_os_outcome(before: int, after: int | None) -> str:
    """The test application's counter after the crash, against its value before the request:
    unchanged (not delivered), one more (delivered once), or anything else (a duplicate, or a
    title that cannot be read). Only the counter decides it; the engine's answer never does."""
    if after is None:
        return "unreadable"
    if after == before:
        return "not_delivered"
    if after == before + 1:
        return "delivered_once"
    return "other"


class KillAfter:
    """Kills one child process after `delay_s` seconds, unless `cancel` comes first. It kills the
    handle it was given and nothing else: no process name, no process tree, no PID the client did
    not get from that Popen object. `fired` tells whether the kill happened."""

    def __init__(self, proc, delay_s: float):
        self.proc = proc
        self.delay_s = delay_s
        self.fired = False
        self._cancelled = False
        self._lock = threading.Lock()
        self._done = threading.Event()
        self._thread = threading.Thread(target=self._run, daemon=True)

    def start(self) -> "KillAfter":
        self._thread.start()
        return self

    def _run(self) -> None:
        if self._done.wait(self.delay_s):
            return
        with self._lock:
            if self._cancelled:
                return
            self.fired = True
            self.proc.kill()

    def cancel(self) -> None:
        """No kill after this returns: the answer came first, or the case ended."""
        with self._lock:
            self._cancelled = True
        self._done.set()


def crash_config_problems(config: dict) -> list[str]:
    """What the IT-05 case needs from the configuration: live actuation with a stop file, UI
    Automation evidence (the target is identified through it) and the test application as the
    only application the engine may act on."""
    safety = config.get("safety", {})
    problems = []
    if not safety.get("actuation_enabled"):
        problems.append("[safety] actuation_enabled is not true")
    if not safety.get("stop_file"):
        problems.append("[safety] stop_file is not set")
    if config.get("models", {}).get("accessibility") != "uia":
        problems.append("[models] accessibility is not \"uia\"")
    if safety.get("allowed_applications") != ["ommatix-testapp.exe"]:
        problems.append("[safety] allowed_applications must be exactly [\"ommatix-testapp.exe\"]")
    return problems


def crash_problems(facts: dict) -> list[str]:
    """Why the IT-05 case did not show what IT-05 asks for; empty when it did. Pure: the facts
    are statuses, codes, counts and booleans that the run read, never screen text."""
    problems = []
    if facts["kill_window"] != "crashed_mid_request":
        problems.append(f"the case was not exercised (kill window: {facts['kill_window']})")
    if facts["os_outcome"] not in ("not_delivered", "delivered_once"):
        problems.append(f"the counter after the crash reads {facts['os_outcome']}")
    if not facts["stable_after_restart"]:
        problems.append("the counter moved after the restart with no request")
    if not facts["new_session"]:
        problems.append("the restarted engine reused the session identifier")
    if facts["replay_code"] not in ("SESSION_MISMATCH", "STALE_SNAPSHOT") \
            or facts["replay_delivered"] or facts["replay_moved_counter"]:
        problems.append("the repeated request was not refused with nothing delivered")
    if not facts["new_click_ok"]:
        problems.append("a new request in the new session did not deliver exactly one click")
    if facts["killed_said_session_ended"]:
        problems.append("the killed engine's stderr claims a clean end")
    if facts["new_session_ended_lines"] != 1:
        problems.append("the restarted engine's stderr does not show exactly one clean end")
    return problems


# ---- the protocol ---------------------------------------------------------------------------


def use_utf8_stdout() -> None:
    """Writes the log as UTF-8 whatever the console code page is: redirected to a file, stdout
    used the ANSI code page and a line held a non-UTF-8 byte (seventh round, finding C3)."""
    reconfigure = getattr(sys.stdout, "reconfigure", None)
    if reconfigure is not None:
        reconfigure(encoding="utf-8")


def log(event: str, **fields) -> None:
    print(json.dumps({"t": round(time.monotonic(), 3), "event": event, **fields},
                     ensure_ascii=False), flush=True)


ACTION_TIMINGS_KEY = "io.ommatix/action_timings"


def freshness_fields(out: dict, meta: dict) -> dict:
    """Copy only D0's numeric/boolean allowlist, only for refusals; never screen data."""
    if out.get("status") != "rejected":
        return {}
    diff = meta.get(ACTION_TIMINGS_KEY, {}).get("freshness_diff")
    if not isinstance(diff, dict):
        return {}
    clean = {k: diff[k] for k in ("total_tiles", "group_tiles")
             if type(diff.get(k)) is int and diff[k] >= 0}
    if type(diff.get("touches_target")) is bool:
        clean["touches_target"] = diff["touches_target"]
    return {"freshness_diff": clean} if clean else {}


def m2_path_is_absolute(value: str) -> bool:
    """Validate raw Windows spelling, without a path library or filesystem lookup."""
    if not isinstance(value, str) or not value:
        raise Abort("M2 paths must be non-empty strings; omit unused optional path keys")
    if re.match(r"^[A-Za-z]:\\", value):
        body, absolute, minimum = value[3:], True, 1
    elif re.match(r"^\\\\[^\\/?.]", value):
        body, absolute, minimum = value[2:], True, 2  # UNC server and share
    else:
        body, absolute, minimum = value, False, 1
    if not absolute and (re.match(r"^[A-Za-z]:", value) or value.startswith(("\\", "/"))):
        raise Abort("M2 refuses drive-relative or root-relative paths; "
                    "use a standard drive-rooted or UNC configuration path")
    components = re.split(r"[\\/]", body)
    if len(components) < minimum or any(
            not re.fullmatch(r"[A-Za-z0-9_\-][A-Za-z0-9_\-. ]*", part)
            or part.endswith((".", " ")) for part in components):
        raise Abort("M2 path components must be non-empty ASCII names starting with a letter, "
                    "digit, underscore or hyphen; no dot components, trailing dots/spaces "
                    "or special characters are allowed")
    return absolute


def m2_config_directory(source: str) -> str:
    """Extract the supplied absolute directory as text, before creating any Path object."""
    if not m2_path_is_absolute(source):
        raise Abort("M2 requires the configuration path as supplied in absolute Windows form")
    last_separator = max(source.rfind("\\"), source.rfind("/"))
    directory = source[:last_separator]
    if not m2_path_is_absolute(directory):
        raise Abort("M2 requires an absolute configuration directory with named components")
    return directory


def rebase_operator_paths(config: dict, source: str) -> None:
    """Keep absolute text unchanged; prepend the raw supplied directory to relatives."""
    directory = m2_config_directory(source)
    paths = {"safety": ("stop_file", "purge_file", "window_pin_file"),
             "models": ("detector_manifest", "onnxruntime_path", "directml_path",
                        "detector_path", "ocr_path"), "cache": ("prototypes",)}

    def inspect(values, prefix=()):
        for key, value in values.items():
            if isinstance(value, dict):
                inspect(value, (*prefix, key))
            elif key.endswith(("_path", "_file", "_dir", "_directory")):
                if len(prefix) != 1 or key not in paths.get(prefix[0], ()):
                    raise Abort("an operator path has no verified configuration mapping")

    inspect(config)
    for section, keys in paths.items():
        for key in keys:
            values = config.get(section, {})
            if key not in values:
                continue
            value = values[key]
            absolute = m2_path_is_absolute(value)
            config[section][key] = value if absolute else directory + "\\" + value


def freshness_config(args) -> None:
    """Write an opt-in M2 copy outside the checkout, preserving relative path meanings."""
    if not getattr(args, "target_window_freshness", False):
        return
    supplied = args.config
    m2_config_directory(supplied)
    source = Path(supplied)  # File I/O only: never used to build copied operator paths.
    if source.is_symlink():
        raise Abort("M2 refuses a symlinked configuration file")
    if not source.is_file():
        raise Abort("M2 configuration must be a regular file")
    folder = Path(args.results).resolve().parent
    repo = HERE.parent.parent.resolve()
    if folder.is_relative_to(repo) or any((p / ".git").exists() for p in (folder, *folder.parents)):
        raise Abort("the M2 run folder must be outside the repository")
    config = tomllib.loads(source.read_text(encoding="utf-8"))
    if source.is_symlink():
        raise Abort("M2 refuses a symlinked configuration file")
    config.setdefault("engine", {})["action_freshness"] = "target_window"
    rebase_operator_paths(config, supplied)

    def value_text(value):
        if isinstance(value, str):
            return json.dumps(value, ensure_ascii=False)
        if type(value) is bool:
            return "true" if value else "false"
        if type(value) in (int, float):
            return repr(value)
        if isinstance(value, list):
            return "[" + ", ".join(value_text(v) for v in value) + "]"
        raise Abort("unsupported configuration value in M2 copy")

    lines = []

    def table(values, prefix=()):
        if prefix:
            lines.append("[" + ".".join(json.dumps(k) for k in prefix) + "]")
        for key, value in values.items():
            if not isinstance(value, dict):
                lines.append(json.dumps(key) + " = " + value_text(value))
        for key, value in values.items():
            if isinstance(value, dict):
                table(value, (*prefix, key))

    table(config)
    text = "\n".join(lines) + "\n"
    if tomllib.loads(text) != config:
        raise Abort("the M2 configuration copy did not round-trip")
    folder.mkdir(parents=True, exist_ok=True)
    copied = Path(tempfile.mkdtemp(prefix="m2-", dir=folder)) / "target-window.toml"
    copied.write_text(text, encoding="utf-8")
    args.config = copied


def stage_ms(meta: dict) -> dict:
    """The per-stage timings of a response's `_meta`, in milliseconds. `observe_screen`'s
    (io.ommatix/timings, including `accessibility` when the stage ran, ADR-0017) keep their
    names; `execute_action`'s (io.ommatix/action_timings: gate, freshness, delivery, focus,
    verification, total) are recorded as `action_*`."""
    stages = {k.removesuffix("_us"): round(v / 1000, 3)
              for k, v in meta.get(s3.TIMINGS_KEY, {}).items()}
    for key, value in meta.get(ACTION_TIMINGS_KEY, {}).items():
        if key.endswith("_us") and type(value) in (int, float):
            stages["action_" + key.removesuffix("_us")] = round(value / 1000, 3)
    return stages


ENGINE_MESSAGE_LIMIT = 200  # the engine's messages are one short sentence each


def engine_error(out: dict) -> dict | None:
    """The engine's refusal or uncertainty in an answer, as ``{code, message}``, or None when the
    answer carries none. The message is the engine's own sentence and never screen content: the
    engine's error messages are constant texts, and the one built from a value (NotActionable) is a
    closed set of three reasons. Truncated to ENGINE_MESSAGE_LIMIT characters."""
    error = (out or {}).get("error")
    if not error:
        return None
    return {"code": error.get("code"),
            "message": str(error.get("message", ""))[:ENGINE_MESSAGE_LIMIT]}


def answer_record(out: dict) -> dict:
    """What a record keeps of one engine answer: the status, the delivery and the verification, and
    the error code and message when the answer has an error (see engine_error)."""
    error = engine_error(out)
    record = {"status": out.get("status"), "error": error["code"] if error else None,
              "input_delivered": out.get("input_delivered"), "verified": out.get("verified")}
    if error:
        record["message"] = error["message"]
    return record


def new_result(e2e: str, run: int, flow_id: str | None = None) -> dict:
    """A run's record, with every counter that `Protocol.steps` increments initialised."""
    return {"e2e": e2e, "flow_id": flow_id, "run": run, "success": False, "steps": 0,
            "actions_requested": 0, "delivered": 0, "typed_delivered": 0,
            "effect_observed": 0, "indeterminate": 0, "rejected": 0, "stale_retries": 0,
            "ocr_checks_failed": 0, "independent_checks": 0, "independent_failed": 0,
            "engine_false_success": 0, "grounding_wrong": 0, "observations": [], "actions": [],
            "failure": None}


def single_click_flow(label: str) -> dict:
    """A Calculator flow of one click on `label` with no end-state check: the steps of
    --calc-standard, each grounded by identity before and after its click."""
    return {"exe": "calculatorapp.exe", "initial": NOT_BY_OCR,
            "steps": [(label, NOT_BY_OCR, None)], "vocabulary": set(), "vocabulary_re": None}


def read_ledger(path: Path) -> int:
    """The live request count the ledger file holds (0 when there is no file)."""
    try:
        return int(path.read_text(encoding="utf-8").strip() or 0)
    except FileNotFoundError:
        return 0


PROBE_SESSION_ID = "s4r2"


def serve_argv(exe, output, config, live: bool, session_id: str | None,
               probe_session_id: str = PROBE_SESSION_ID) -> list:
    """The command that starts the engine for a run. A live run takes no fixed session id: the
    engine refuses one with live input, because a restarted engine with the same identifier
    would accept an earlier run's request (chapter 08 §8.4). A probe keeps its identifier."""
    argv = [exe, "serve", "--source", "dxgi", "--output", str(output), "--config", str(config)]
    if not live:
        return argv + ["--session-id", session_id or probe_session_id]
    if session_id is not None:
        raise Abort("a live run takes no --session-id: the engine refuses a fixed identifier "
                    "with live input; omit it")
    return argv + ["--input", "sendinput"]


def round_problem(live: bool, round_start: int | None, ledger_now: int) -> str | None:
    """Why a round may not start: run mode needs the ledger's value at the round's start, and
    that value must lie within the ledger and leave room under the round's cap."""
    if round_start is None:
        return ("run mode needs --round-start (the ledger's value at the round's start)"
                if live else None)
    if not 0 <= round_start <= ledger_now:
        return "--round-start is outside the ledger (0 to its current value)"
    if ledger_now - round_start >= LIVE_CAP:
        return "the round's live request cap is already spent"
    return None


def new_activation() -> dict:
    """What a wait for the foreground records: the methods tried (counts by name, ``none`` for
    a request after which the window was not in front), the one that worked last, whether the
    operator had to bring the window to the front, and, when it never arrived, the read-only
    diagnostic."""
    return {"method": None, "tried": {}, "operator_activation": False}


def activation_fields(activation: dict) -> dict:
    """The keys of a run record that describe the activation."""
    fields = {"activation_method": activation["method"],
              "activation_tried": dict(sorted(activation["tried"].items())),
              "operator_activation": activation["operator_activation"]}
    if "diagnostic" in activation:
        fields["activation_diagnostic"] = activation["diagnostic"]
    return fields


class Protocol:
    def __init__(self, args, server, stop_file: Path | None, flow: dict, ledger: Path):
        self.args = args
        self.srv = server
        self.stop_file = stop_file
        self.flow = flow
        self.ledger = ledger
        self.round_start = args.round_start  # the ledger's value when the round began
        self.live_sent = 0
        self.results: list[dict] = []
        self.started: set[int] = set()
        self.current: int | None = None  # the application kept between runs (--restart never)
        self.notepad: dict | None = None
        self.app_hwnd = None
        self.placements = 0
        self.activation: dict = new_activation()
        # Every engine this protocol started, in order (IT-05 starts a second one); all are closed.
        self.engines = [server]
        self.crash_pid: int | None = None

    # While set (--check-mode) the protocol only reads: it never creates the operator's stop file,
    # never spends a live request and has no engine to send anything to.
    read_only: bool = False

    # -- safety
    # Whether the operator's stop was engaged by this invocation (see write_stop).
    stop_engaged: bool = False

    def write_stop(self, reason: str) -> None:
        """Engages the operator's stop (the stop file) and records why; it does not raise."""
        if self.stop_file is not None and not self.read_only:
            self.stop_file.write_text("", encoding="utf-8")
        self.stop_engaged = True
        log("operator_stop_read_only" if self.read_only else "operator_stop_engaged",
            reason=reason)

    def engage_stop(self, reason: str) -> None:
        self.write_stop(reason)
        raise Abort(reason)

    def ledger_total(self) -> int:
        return read_ledger(self.ledger)

    def round_live(self) -> int:
        """The live requests of the current round: the ledger only accumulates, the cap counts
        what was spent since the round began."""
        return self.ledger_total() - self.round_start

    def spend_live(self) -> None:
        if self.read_only:
            raise Abort("a read-only check never sends a live request")
        total = self.ledger_total()
        if self.live_sent >= self.args.max_live or total - self.round_start >= LIVE_CAP:
            self.engage_stop("live action budget exhausted")
        self.ledger.write_text(str(total + 1), encoding="utf-8")
        self.live_sent += 1

    def require_foreground(self) -> dict:
        fg = foreground()
        if (fg["exe"] != self.flow["exe"] or not fg["maximized_primary"]
                or is_helper_class(fg.get("class", ""))):
            self.engage_stop(
                f"foreground is not {self.flow['exe']} maximized on the primary monitor "
                f"(got {'the target, not maximized' if fg['exe'] == self.flow['exe'] else 'another application' if fg['exe'] else 'none'})")
        return fg

    # -- tools
    def metrics(self) -> dict:
        m, _, _, _ = self.srv.call("get_engine_metrics", {})
        return m

    def observe(self) -> tuple[dict, list[dict], dict]:
        page, is_error, meta, ms = self.srv.call("observe_screen", {"limit": PAGE_LIMIT})
        if is_error:
            raise Abort(f"observe_screen failed: {page.get('code')}")
        elements = list(page.get("elements", []))
        first = page
        while page.get("next_cursor"):
            page, is_error, _, _ = self.srv.call(
                "observe_screen", {"limit": PAGE_LIMIT, "cursor": page["next_cursor"]})
            if is_error:
                raise Abort(f"observe_screen page failed: {page.get('code')}")
            elements.extend(page.get("elements", []))
        obs = {"frame_seq": first["frame_seq"], "epoch": first["geometry_epoch"],
               "elements": first["total_elements"], "degraded": first["degraded"],
               "rtt_ms": round(ms, 1), "stages_ms": stage_ms(meta)}
        return first, elements, obs

    @staticmethod
    def labels(elements: list[dict]) -> Counter:
        return Counter(e.get("label", "").strip() for e in elements)

    def target(self, elements: list[dict], label: str) -> dict | None:
        found = [e for e in elements if e.get("label", "").strip() == label]
        if len(found) > 1:
            self.engage_stop(f"ambiguous label: {len(found)} elements share the step's label")
        if found and found[0]["actionability"] == "confirmed":
            return found[0]
        return None

    def find_target(self, elements: list[dict], spec) -> tuple[str | None, dict | None]:
        """The label a step clicks now (see pick_control) and its confirmed, unique element."""
        label = pick_control(elements, spec)
        return label, (self.target(elements, label) if label is not None else None)

    @staticmethod
    def words(elements: list[dict]) -> Counter:
        """The OCR words of every label: a control's label joins the words inside its box,
        so a state word may be alone (a text node) or part of a longer label."""
        return Counter(w for e in elements for w in e.get("label", "").split())

    def ocr_ok(self, elements: list[dict], check) -> bool:
        if check is NOT_BY_OCR:
            return True
        if isinstance(check, dict) and "exact" in check:
            labels = self.labels(elements)
            return (all(labels.get(text) for text in check["exact"])
                    and (not check.get("any_of") or any(labels.get(t) for t in check["any_of"])))
        words = self.words(elements)
        return (all(words.get(text) for text in check.get("present", ()))
                and not any(words.get(text) for text in check.get("absent", ())))

    def probe_print(self, elements: list[dict]) -> None:
        """Counts, and the attributes (never the text of other labels) of the flow's own
        fixed labels. Notepad prints counts only."""
        vocab = self.flow["vocabulary"]
        fixed = {}
        if self.args.app != "notepad":
            for label in sorted(vocab):
                rows = Counter((e["role"], e["actionability"], e["label_source"])
                               for e in elements if e.get("label", "").strip() == label)
                if rows:
                    fixed[label] = [[*key, n] for key, n in sorted(rows.items())]
        # How many elements carry each step's target label, without the label itself: a
        # target must be unique and confirmed before any live action.
        step_targets = [candidates(step[0]) for step in self.flow["steps"]]
        step_rows = [[[*key, n] for key, n in sorted(Counter(
            (e["role"], e["actionability"], e["label_source"]) for e in elements
            if e.get("label", "").strip() in names).items())] for names in step_targets]
        log("probe", fixed_labels=fixed, step_targets=step_rows,
            vocabulary_elements=sum(1 for e in elements if e.get("label", "").strip() in vocab),
            elements=len(elements),
            label_source=dict(Counter(e["label_source"] for e in elements)),
            roles=dict(Counter(e["role"] for e in elements)),
            actionability=dict(Counter(e["actionability"] for e in elements)))

    # -- app lifecycle
    def notepad_window(self) -> int:
        """Notepad is never started or closed (one process may hold several windows and
        the owner's restored tabs). One existing top-level Notepad window is restored and
        maximized on the primary monitor, and minimized again at the end if it was."""
        if self.notepad is None:
            windows = [(pid, h) for pid in sorted(pids_of("Notepad.exe"))
                       for h in app_windows(pid) if _class(h) == "Notepad"]
            if not windows:
                self.engage_stop("no Notepad window to reuse")
            pid, hwnd = windows[0]
            self.notepad = {"pid": pid, "hwnd": hwnd, "was_minimized": bool(user32.IsIconic(hwnd))}
            log("notepad_window", windows=len(windows), was_minimized=self.notepad["was_minimized"])
        if not on_primary_maximized(self.notepad["hwnd"]):
            maximize_on_primary(self.notepad["hwnd"])
        return self.notepad["pid"]

    def launch(self) -> int | None:
        exe = self.flow["exe"]
        if exe == "notepad.exe":
            return self.notepad_window()
        image = "CalculatorApp.exe" if exe == "calculatorapp.exe" else exe
        before = pids_of(image)
        if before and exe == "calculatorapp.exe":
            self.engage_stop("a Calculator the protocol did not start is running")
        if exe == "ommatix-testapp.exe":
            proc = subprocess.Popen([self.args.testapp_exe])
            pid = proc.pid
        else:
            subprocess.Popen(["cmd", "/c", "start", "", "calc.exe"], creationflags=CREATE_NO_WINDOW)
            pid = None
            deadline = time.monotonic() + 15
            while time.monotonic() < deadline and pid is None:
                time.sleep(0.25)
                new = pids_of(image) - before
                pid = min(new) if new else None
            if pid is None:
                self.engage_stop("the Calculator did not start")
        self.started.add(pid)
        return pid

    # -- window management (overridden by the tests; none of it sends input)
    def front(self) -> dict:
        return foreground()

    def front_hwnd(self) -> int:
        return foreground_hwnd()

    def place(self, pid: int) -> int:
        return place_on_primary(pid)

    def window_of(self, pid: int) -> int | None:
        return main_window(pid)

    def activate(self, hwnd) -> str | None:
        return activate_window(hwnd)

    def diagnose(self, pid: int | None, hwnd=None) -> dict:
        return activation_diagnostic(pid, hwnd)

    def announce(self, text: str) -> None:
        print(text, file=sys.stderr, flush=True)

    def app_window(self, pid: int | None) -> int | None:
        """The window the application's steps read: its main window (never a helper window,
        which may be the foreground window), else the foreground window."""
        hwnd = self.window_of(pid) if pid is not None else None
        return hwnd if hwnd is not None else self.current_hwnd()

    def is_front(self, fg: dict, pid: int | None) -> bool:
        """The target application is in front, maximized on the primary monitor, and the
        foreground window is not one of its helper windows."""
        return (fg["exe"] == self.flow["exe"] and (pid is None or fg["pid"] == pid)
                and bool(fg["maximized_primary"]) and not is_helper_class(fg.get("class", "")))

    def await_front(self, ok, target, tick=None, diagnostic=None) -> tuple[bool, int]:
        """The generic wait of the activation: until ``ok(foreground())`` (at most
        ``--foreground-wait`` seconds), `tick` runs every 0.25 s (window placement), and every
        2 s the window ``target()`` is asked for the foreground by handle with the methods of
        ACTIVATION_METHODS (the method that worked is recorded). When it never arrives the
        read-only ``diagnostic()`` is recorded and, with ``--operator-activation``, the operator
        is asked to click the flashing taskbar button and the wait goes on, bounded, until the
        recorded window is the foreground window: nothing is sent before that. Returns
        (arrived, activation requests)."""
        deadline = self.mono() + self.args.foreground_wait
        requests = 0
        last = None
        hwnd = None
        self.activation = new_activation()
        while self.mono() < deadline:
            if tick is not None:
                tick()
            if ok(self.front()):
                return True, requests
            self.pause(0.25)
            if last is None or self.mono() - last >= 2.0:
                last = self.mono()
                hwnd = target()
                if hwnd is None:
                    continue
                requests += 1
                method = self.activate(hwnd)
                tried = self.activation["tried"]
                tried[method or "none"] = tried.get(method or "none", 0) + 1
                if method is not None:
                    self.activation["method"] = method
        if diagnostic is not None:
            self.activation["diagnostic"] = diagnostic()
            log("activation_failed", requests=requests, **activation_fields(self.activation))
        hwnd = hwnd if hwnd is not None else target()
        if getattr(self.args, "operator_activation", False) and hwnd is not None:
            if self.operator_activation(ok, hwnd, tick):
                return True, requests
        return False, requests

    def operator_activation(self, ok, hwnd, tick=None) -> bool:
        """--operator-activation: the operator brings the recorded window to the front by
        clicking its flashing taskbar button. The client only waits (bounded) for
        GetForegroundWindow to equal the recorded handle, then for the usual conditions, and
        sends nothing before that."""
        wait = getattr(self.args, "operator_activation_wait", 120.0)
        self.announce(f"ommatix: the operator must click the flashing taskbar button of "
                      f"{self.flow['exe']} to bring it to the front (waiting up to "
                      f"{wait:.0f} s); nothing is sent until then")
        self.activation["operator_activation"] = "asked"
        deadline = self.mono() + wait
        while self.mono() < deadline:
            if tick is not None:
                tick()
            if self.front_hwnd() == int(hwnd) and ok(self.front()):
                self.activation["operator_activation"] = True
                return True
            self.pause(0.25)
        self.activation["operator_activation"] = False
        return False

    def wait_foreground(self, pid: int | None) -> tuple[bool, int]:
        """Windows refuses the foreground to a background process while the user is active
        (the foreground lock); the main window is asked for it by handle every 2 s (window
        management only: no input is sent). See await_front."""
        self.placements = 0

        def tick():
            if pid is not None and pid in self.started:
                self.placements += self.place(pid)

        def target():
            if self.notepad is not None:
                return self.notepad["hwnd"]  # that window only
            return self.window_of(pid) if pid is not None else None

        def diagnostic():
            return self.diagnose(pid, self.notepad["hwnd"] if self.notepad is not None else None)

        return self.await_front(lambda fg: self.is_front(fg, pid), target, tick, diagnostic)

    def close(self, pid: int | None) -> None:
        if pid is None or pid not in self.started:
            return
        subprocess.run(["taskkill", "/PID", str(pid), "/F"], capture_output=True, check=False)
        for _ in range(20):
            if pid not in pids_of("CalculatorApp.exe" if self.flow["exe"] == "calculatorapp.exe"
                                  else self.flow["exe"]):
                break
            time.sleep(0.25)
        self.started.discard(pid)

    # -- one run
    def run_once(self, n: int) -> dict:
        res = new_result(E2E_ID[self.args.app], n, FLOW_ID[self.args.app])
        res["action_freshness"] = "target_window" if getattr(self.args, "target_window_freshness", False) else "operator_config"
        start = time.perf_counter()
        res["user_idle_s_at_start"] = idle_seconds()
        reuse = self.args.restart == "never" and self.current is not None
        if reuse:
            pid = self.current
            res["restarted"] = False
            fg = foreground()
            if fg["exe"] != self.flow["exe"] or (pid is not None and fg["pid"] != pid):
                ok, requests = self.wait_foreground(pid)
            else:
                ok, requests = fg["maximized_primary"], 0
        else:
            pid = self.launch()
            res["restarted"] = pid in self.started
            ok, requests = self.wait_foreground(pid)
        res["activation_requests"] = requests
        res["window_placements"] = self.placements
        res.update(activation_fields(self.activation))
        res["foreground_wait_s"] = round(time.perf_counter() - start, 2)
        if not ok:
            res["failure"] = "the application did not reach the foreground maximized"
            self.close(pid)
            self.current = None
            res["total_s"] = round(time.perf_counter() - start, 2)
            return res
        self.current = pid if self.args.restart == "never" else None
        hwnd = self.app_window(pid)
        self.app_hwnd = hwnd
        if not reuse:
            time.sleep(self.args.settle)  # let a new window finish its first paints
        # Settle: observe until the initial state is visible (the window may still paint).
        elements = []
        snap = None
        for _ in range(6):
            snap, elements, obs = self.observe()
            res["observations"].append(obs)
            if self.ocr_ok(elements, self.flow["initial"]):
                break
            time.sleep(0.5)
        else:
            res["failure"] = "initial state not visible by OCR"
        if self.args.mode == "probe":
            self.probe_print(elements)
        if res["failure"] is None and self.args.app == "testapp":
            initial = testapp_title(0, "off", 1)
            for _ in range(10):  # the title may lag the first paint by a few frames
                if window_title(hwnd) == initial:
                    break
                time.sleep(0.2)
            if window_title(hwnd) != initial:
                fg = foreground()
                ours = fg["pid"] == pid and fg["hwnd"] == hwnd
                now = window_title(hwnd)
                # Diagnostics without text: the title's shape and the foreground's identity.
                log("initial_title_mismatch", title_chars=len(now),
                    head_matches=now.partition(TESTAPP_MARK)[0] == initial.partition(TESTAPP_MARK)[0],
                    text_chars=len(now.partition(TESTAPP_MARK)[2].rstrip("]")), ours=ours,
                    foreground_exe=fg["exe"], launched_pid_is_foreground=fg["pid"] == pid)
                res["failure"] = ("initial title differs"
                                  + ("" if ours else " (not the test application's window)"))
        if res["failure"] is None and self.args.app == "calculator":
            display = None
            for _ in range(10):  # the display may lag the first paint
                display = calculator_display()
                if display == self.flow["initial_display"]:
                    break
                time.sleep(0.5)
            if display != self.flow["initial_display"]:
                res["failure"] = "initial display differs"
        if res["failure"] is None and self.args.app == "notepad":
            # A real check of the closed menu, every run (UI Automation, not the screen).
            state = self.menu_state(hwnd)
            res["menu_state_at_start"] = state
            res["failure"] = menu_start_failure(state)
        if res["failure"] is None and self.args.app == "calculator":
            # The Calculator's real names, read before the flow: which clear controls exist
            # (fixed UI names only; the run fails before any input when none does).
            res["clear_controls_at_start"] = sorted(
                {e.get("label", "").strip() for e in elements} & set(CLEAR_CONTROLS))
        if res["failure"] is None and self.args.mode == "run":
            self.steps(res, snap, elements, hwnd, pid)
            if res["failure"] is not None and self.args.app == "notepad":
                self.restore_menu(res, hwnd)
        res["total_s"] = round(time.perf_counter() - start, 2)
        if self.args.restart == "each" or res["failure"] is not None:
            self.close(pid)
            self.current = None
        return res

    def menu_state(self, hwnd) -> str | None:
        return notepad_menu_state(hwnd)

    def identify(self, hwnd, label: str, control_types: tuple[str, ...]) -> list[dict] | None:
        return uia_identify(hwnd, label, control_types)

    # The descent record of the latest cursor_chain (or diag_at_element) read: None before any.
    last_descent: dict | None = None
    activation: dict = new_activation()
    # While set, a click is sent only if the identity lookup finds this very element (the
    # Standard item that was polled); any other RuntimeId under the same name means no click.
    pinned_runtime_id: str | None = None

    def mono(self) -> float:
        return time.monotonic()

    def pause(self, seconds: float) -> None:
        time.sleep(seconds)

    def standard_item_rows(self, hwnd) -> list[dict] | None:
        return uia_standard_items(hwnd)

    def cursor_point(self) -> tuple[int, int]:
        return cursor()

    def point_chain(self, x: int, y: int) -> list[dict]:
        return uia_chain_at(x, y)

    def island_walk(self, x: int, y: int, host_runtime_id: str):
        return uia_island_walk(x, y, host_runtime_id)

    def element_centre(self, hwnd, label: str, control_types: tuple[str, ...]):
        return uia_element_centre(hwnd, label, control_types)

    def window_under(self, point: tuple[int, int]) -> int | None:
        """The top-level window that receives a click at `point` (read-only)."""
        return root_window_at(point)

    def chain_at(self, point: tuple[int, int]) -> list[dict]:
        """The chain that grounds a click at `point`: the control there and its ancestors;
        inside a XAML island, the deepest on-screen element at the point and its ancestors up to
        the host (ground_chain). How the descent ended is left in `last_descent`."""
        self.last_descent = None
        chain, self.last_descent = ground_chain(point, self.point_chain, self.island_walk)
        return chain

    def cursor_chain(self) -> list[dict]:
        """The chain that grounds the click just delivered: the control under the cursor (where
        SendInput left it) and its ancestors (see chain_at)."""
        return self.chain_at(self.cursor_point())

    def label_control_types(self, label, target: dict) -> tuple[str, ...]:
        """The UI Automation control types that stand for the step's target."""
        return ROLE_CONTROL_TYPES.get(target.get("role", ""), ())

    def pre_click_grounding(self, step: int, fg: dict, label, target: dict, ident: dict) -> dict:
        """The point grounding that precedes EVERY request that can deliver input (ADR-0022,
        rule 1). It runs immediately before ``execute_action``: the element at the target's
        point (the centre of the identified element, read by UI Automation) must be the
        identified element or have it as parent (``identity_hit``: the same RuntimeId, or the
        same AutomationId when a RuntimeId is unavailable; the island descent applies as for the
        click), and the top-level window at that point must be the foreground window the
        protocol just required. Any other outcome, and any read that fails, is not grounded and
        the request is not sent. The record holds statuses, control types, AutomationIds and
        class names, never a name or a RuntimeId. Read-only: no input."""
        record = {"step": step, "grounded": False, "status": "unreadable", "window_ok": None,
                  "identity_hit": None, "descent": dict(NO_DESCENT), "chain": []}
        try:
            centre = self.element_centre(fg["hwnd"], str(label),
                                         self.label_control_types(label, target))
            if centre is None:
                record["status"] = "no_point"
                return record
            chain = self.chain_at(centre)
            record["descent"] = self.descent_record(self.last_descent)
            under = self.window_under(centre)
        except (OSError, subprocess.SubprocessError):
            return record
        record["chain"] = chain_record(chain, ident)
        record["window_ok"] = under is not None and int(under) == int(fg["hwnd"])
        record["identity_hit"] = identity_hit(ident, chain)
        if not record["window_ok"]:
            record["status"] = "window_mismatch"
        elif not record["identity_hit"]:
            record["status"] = "identity_mismatch"
        else:
            record["status"], record["grounded"] = "ok", True
        return record

    @staticmethod
    def descent_record(descent: dict | None) -> dict:
        return dict(descent) if descent else dict(NO_DESCENT)

    def calc_signals(self, hwnd) -> dict:
        return read_calc_signals(hwnd)

    def calc_mode(self, hwnd) -> str:
        return self.calc_signals(hwnd)["mode"]

    def current_hwnd(self):
        return foreground()["hwnd"]

    def identity_lookup(self, hwnd, label: str, target: dict) -> tuple[dict, dict | None]:
        """The identity of the element a click is about to reach (see identity_decision), found
        through UI Automation in the window `hwnd`: its record (status, candidate counts and,
        when exactly one, its RuntimeId, AutomationId and control type) and the element, or
        None when the click must not be sent. Shared by every click of the client."""
        control_types = ROLE_CONTROL_TYPES.get(target.get("role", ""))
        rows = self.identify(hwnd, label, control_types) if control_types else None
        status, found = identity_decision(rows)
        if (found is not None and self.pinned_runtime_id
                and found["runtime_id"] != self.pinned_runtime_id):
            status, found = "not_the_polled_item", None
        if not control_types:
            status = "no_control_type"  # a role with no UI Automation control is never clicked
        record = {"status": status,
                  "candidates": sum(1 for r in rows or [] if not r["offscreen"]),
                  "offscreen_ignored": sum(1 for r in rows or [] if r["offscreen"])}
        if found is not None:
            record.update(runtime_id=found["runtime_id"], automation_id=found["automation_id"],
                          control_type=found["control_type"])
        return record, found

    def identify_before(self, res: dict, fg: dict, label: str, target: dict) -> dict | None:
        """The identity lookup of a step's click, recorded in the run. Returns None, with the
        run failed, when the click must not be sent."""
        record, found = self.identity_lookup(fg["hwnd"], label, target)
        status = record["status"]
        record = {"step": res["steps"], **record}
        res.setdefault("identity", []).append(record)
        if found is None:
            res["failure"] = f"step {res['steps']}: no click, the element's identity is {status}"
            return None
        return found

    def diag_at_element(self, hwnd, label: str, control_types: tuple[str, ...]):
        """The diagnostic chain under the target's centre. When it starts at an island host the
        descent is read too and left in `last_descent`; it decides nothing."""
        rows = uia_diag_at_element(hwnd, label, control_types)
        if rows and is_island_host(rows[0]):
            centre = self.element_centre(hwnd, label, control_types)
            if centre is not None:
                _, self.last_descent = descend(centre, rows[0], self.island_walk)
        return rows

    def diag_at_cursor(self):
        return uia_diag_at_cursor()

    @staticmethod
    def read_diag(read, expected_runtime_id: str) -> list[dict] | None:
        """One diagnostic chain in its recorded form, or None when it could not be read. A
        diagnostic never decides anything and never stops a run, so any failure of the
        read is only recorded as unreadable."""
        try:
            rows = read()
        except Exception:  # read-only diagnostics must not fail a run
            return None
        return None if rows is None else diag_record(rows, expected_runtime_id)

    def uia_candidates(self, hwnd, names: tuple[str, ...]) -> dict | None:
        """How many elements of the window UI Automation sees under the step's names, of any
        control type, and which types (never the names). None when it could not be read."""
        on_screen, off_screen, types = 0, 0, set()
        for name in names:
            try:
                rows = self.identify(hwnd, name, ANY_CONTROL_TYPE)
            except Exception:  # a diagnosis must not mask the stop it explains
                return None
            if rows is None:
                return None
            for row in rows:
                if row["offscreen"]:
                    off_screen += 1
                else:
                    on_screen += 1
                    types.add(row["control_type"])
        return {"candidates": on_screen, "offscreen": off_screen, "control_types": sorted(types)}

    def record_target(self, res: dict, elements: list[dict], spec, hwnd,
                      stopped: bool = False) -> None:
        """What the observation holds under a step's label(s), without any name (S4 fifth round,
        finding 3): how many candidates, how many are confirmed, their roles, actionability and
        label sources, and, when the step stopped here, the condition that stopped it:
        ``zero_candidates``, ``several_candidates`` or ``not_confirmed`` (one candidate that is
        not confirmed). A stop also records what UI Automation sees under the same names."""
        names = candidates(spec)
        found = [e for e in elements if e.get("label", "").strip() in names]

        def counts(key: str) -> dict:
            return dict(sorted(Counter(e.get(key, "") for e in found).items()))

        record = {"step": res["steps"], "candidates": len(found),
                  "confirmed": sum(1 for e in found if e.get("actionability") == "confirmed"),
                  "roles": counts("role"), "actionability": counts("actionability"),
                  "label_source": counts("label_source"), "stopped_by": None}
        if stopped:
            record["stopped_by"] = ("zero_candidates" if not found else
                                    "several_candidates" if len(found) > 1 else "not_confirmed")
            record["uia"] = self.uia_candidates(hwnd, names)
            log("target_stop", run=res.get("run"), **record)
        res.setdefault("targets", []).append(record)

    def soft_foreground_ok(self) -> bool:
        """Whether the target application is in front and maximized on the primary monitor.
        Unlike require_foreground it never engages the operator's stop: a cleanup that cannot
        proceed just does not click."""
        fg = foreground()
        return fg["exe"] == self.flow["exe"] and fg["maximized_primary"]

    def await_standard_item(self, hwnd, summary: dict) -> dict | None:
        """Polls UI Automation (read-only) for the pane's Standard item after the navigation
        click: the one on-screen element with AutomationId CALC_STANDARD_AUTOMATION_ID of a
        control type in STANDARD_ITEM_TYPES, for at most STANDARD_POLL_WINDOW_S in steps of
        STANDARD_POLL_STEP_S (each read costs a PowerShell start, so a step is a lower bound).
        Returns the item (whatever its name is; the name stays in memory) or None, with the
        reason in ``summary["standard_item"]["stopped_by"]``: ``timeout`` (nothing, or nothing
        readable, in the window), ``several_candidates`` or ``unidentifiable``. The two last
        stop at once: waiting does not make them better."""
        started = self.mono()
        polls = 0
        while True:
            rows = self.standard_item_rows(hwnd)
            polls += 1
            status, item = standard_item_decision(rows)
            waited = self.mono() - started
            if status in ("ok", "ambiguous", "unidentifiable"):
                break
            if waited >= STANDARD_POLL_WINDOW_S:
                break
            self.pause(STANDARD_POLL_STEP_S)
        record = standard_item_record(status, rows, polls, waited)
        record["stopped_by"] = (None if item is not None else
                                "several_candidates" if status == "ambiguous" else
                                "unidentifiable" if status == "unidentifiable" else "timeout")
        summary["standard_item"] = record
        return item

    def calc_click(self, res: dict, summary: dict, kind: str, label: str, hwnd, pid) -> None:
        """One grounded click of --calc-standard on `label` (a new observation first), recorded
        under `kind`. A failed or ungrounded click ends the step."""
        snap, elements, obs = self.observe()
        res["observations"].append(obs)
        self.flow = single_click_flow(label)
        before = res["actions_requested"]
        self.steps(res, snap, elements, hwnd, pid)
        summary["clicks"].append({
            "label_is": kind,
            "requested": res["actions_requested"] - before,
            "status": (res["actions"] or [{}])[-1].get("status"),
            "input_delivered": (res["actions"] or [{}])[-1].get("input_delivered"),
            "grounded": (res.get("grounding") or [None])[-1]})
        if res["failure"] is not None or res["grounding_wrong"]:
            raise Abort(f"calc-standard stops, no further click: {res['failure']}")

    def calc_standard(self) -> dict:
        """Switches the Calculator to Standard mode (--calc-standard), once, before the S4R-02
        series. Two clicks through the engine's gate, each with identity grounding: the
        navigation toggle, selected by its exact label, and then the pane's Standard item. The
        item is first polled in UI Automation by its AutomationId (await_standard_item), its
        name is read into memory only (it is not a condition and is never recorded), the engine's
        element is selected by that exact name after a new observation (unique and confirmed)
        and the click must reach that very element (``pinned_runtime_id``). The mode is read
        through UI Automation before (no click when it is Standard already, or cannot be read)
        and after, also when the step stops. Nothing else is clicked: a pane that does not
        show the item, an item that is not unique, an engine element
        that is not unique and confirmed, an identity that is not exactly one or a click that is
        not grounded ends the step. Only the Calculator this step started is closed."""
        res = new_result("MODE", 0, FLOW_ID["calculator"])
        summary = {"step": "calc_standard", "flow_id": FLOW_ID["calculator"],
                   "round_start": self.round_start, "ledger_start": self.ledger_total(),
                   "mode_before": None, "nav_label": None, "standard_item": None,
                   "foreground_wait_s": None, "activation_requests": None,
                   "window_placements": None, "clicks": [], "mode_after": None,
                   "mode_signals_before": None, "mode_signals_after": None,
                   "mode_after_reads": None, "grounding_wrong": 0, "engine_false_success": 0,
                   "switched": False, "failure": None}
        pid = None
        hwnd = None
        try:
            waiting = time.perf_counter()
            pid = self.launch()
            ok, requests = self.wait_foreground(pid)
            summary.update(foreground_wait_s=round(time.perf_counter() - waiting, 2),
                           activation_requests=requests, window_placements=self.placements,
                           **activation_fields(self.activation))
            if not ok:
                raise Abort("the Calculator did not reach the foreground maximized")
            hwnd = self.app_window(pid)
            self.app_hwnd = hwnd
            time.sleep(self.args.settle)
            summary["mode_signals_before"] = self.calc_signals(hwnd)
            summary["mode_before"] = summary["mode_signals_before"]["mode"]
            if summary["mode_before"] == "standard":
                summary["switched"] = True  # nothing to do, and nothing clicked
                return summary
            if summary["mode_before"] != "other":
                raise Abort("the Calculator's mode cannot be read through UI Automation: no click")
            summary["nav_label"] = CALC_NAV_LABEL
            self.calc_click(res, summary, "navigation", CALC_NAV_LABEL, hwnd, pid)
            item = self.await_standard_item(hwnd, summary)
            if item is None:
                raise Abort("calc-standard stops, no click on the Standard item: "
                            f"{summary['standard_item']['stopped_by']}")
            self.pinned_runtime_id = item["runtime_id"]
            try:
                self.calc_click(res, summary, "standard", item["name"], hwnd, pid)
            finally:
                self.pinned_runtime_id = None
            self.await_mode_after(hwnd, summary, CALC_MODE_POLL_S)
            summary["switched"] = summary["mode_after"] == "standard"
            if not summary["switched"]:
                summary["failure"] = "the Calculator is not in Standard mode after the clicks"
        except Abort as error:
            summary["failure"] = str(error)
        finally:
            if summary["mode_after"] is None:
                # A stop records the mode too (read-only), polled like the success path when a
                # click was delivered: one read right after the click is not conclusive.
                self.await_mode_after(hwnd, summary,
                                      CALC_MODE_POLL_S if res["delivered"] else 0.0)
            summary["grounding_wrong"] = res["grounding_wrong"]
            summary["engine_false_success"] = res["engine_false_success"]
            if summary["clicks"]:
                time.sleep(self.args.settle)  # let the Calculator save its mode before it closes
            self.close(pid)  # only a process this step started
            summary["identity"] = res.get("identity", [])
            summary["targets"] = res.get("targets", [])
            summary["live_requests"] = res["actions_requested"]
            summary["ledger_end"] = self.ledger_total()
            log("calc_standard", **summary)
            with open(self.args.results, "a", encoding="utf-8") as fh:
                fh.write(json.dumps(summary, ensure_ascii=False) + "\n")
        return summary

    def signals_now(self, hwnd) -> dict:
        """The Calculator's mode and signals right now, or ``unknown`` when there is no window
        to read or the read fails. A read-only query: it never ends the step on its own."""
        if hwnd is None:
            return {"mode": "unknown", "readable": False}
        try:
            return self.calc_signals(hwnd)
        except (OSError, subprocess.SubprocessError):
            return {"mode": "unknown", "readable": False}

    def await_mode_after(self, hwnd, summary: dict, window_s: float) -> None:
        """Reads the mode and, while it is not Standard, again every CALC_MODE_POLL_STEP_S until
        `window_s` seconds have passed (0 reads once). The last reading is recorded as
        ``mode_after``, ``mode_signals_after`` and ``mode_after_reads``. Read-only."""
        started = self.mono()
        reads = 0
        while True:
            signals = self.signals_now(hwnd)
            reads += 1
            if signals["mode"] == "standard" or self.mono() - started >= window_s:
                break
            self.pause(CALC_MODE_POLL_STEP_S)
        summary.update(mode_after=signals["mode"], mode_signals_after=signals,
                       mode_after_reads=reads)

    def check_mode(self) -> dict:
        """--check-mode (Calculator only): starts the Calculator, waits for it to reach the
        foreground, reads its mode (polled like the end of --calc-standard) and closes only the
        process it started. Read-only: no click, no input, no engine, no live request and no
        stop file (``read_only``: engage_stop and spend_live cannot act). The answer is
        ``standard`` in the summary; the exit code is 0 for Standard and 1 otherwise."""
        self.read_only = True
        summary = {"step": "calc_check_mode", "flow_id": FLOW_ID["calculator"],
                   "ledger": self.ledger_total(), "foreground_wait_s": None,
                   "activation_requests": None, "mode": None, "mode_signals": None,
                   "mode_reads": None, "standard": False, "closed": None, "failure": None}
        pid = None
        hwnd = None
        try:
            waiting = time.perf_counter()
            pid = self.launch()
            ok, requests = self.wait_foreground(pid)
            summary.update(foreground_wait_s=round(time.perf_counter() - waiting, 2),
                           activation_requests=requests, **activation_fields(self.activation))
            if not ok:
                raise Abort("the Calculator did not reach the foreground maximized")
            hwnd = self.app_window(pid)
            time.sleep(self.args.settle)
            reading: dict = {}
            self.await_mode_after(hwnd, reading, CALC_MODE_POLL_S)
            summary.update(mode=reading["mode_after"], mode_signals=reading["mode_signals_after"],
                           mode_reads=reading["mode_after_reads"])
            summary["standard"] = summary["mode"] == "standard"
        except Abort as error:
            summary["failure"] = str(error)
        finally:
            self.close(pid)  # only a process this check started
            summary["closed"] = pid is None or pid not in self.started
            log("calc_check_mode", **summary)
            with open(self.args.results, "a", encoding="utf-8") as fh:
                fh.write(json.dumps(summary, ensure_ascii=False) + "\n")
        return summary

    def restore_click(self, res: dict, target: dict, snap: dict) -> dict:
        """One live click through the engine's gate and nothing else (no retry)."""
        self.spend_live()
        res["restore_actions"] = res.get("restore_actions", 0) + 1
        args = {"request_id": f"s4r2-{self.args.app}-{res['run']}-restore",
                "session_id": snap["session_id"], "snapshot_id": snap["snapshot_id"],
                "geometry_epoch": snap["geometry_epoch"],
                "target_id": target["target_id"], "expected_revision": target["revision"],
                "action": "click", "dry_run": False, "expected_effect": "visual_change"}
        out, _, meta, ms = self.srv.call("execute_action", args)
        log("menu_restore_action", run=res["run"], status=out.get("status"),
            input_delivered=out.get("input_delivered"),
            error=(out.get("error") or {}).get("code"), rtt_ms=round(ms, 1),
            stages_ms=stage_ms(meta), **freshness_fields(out, meta))
        res.setdefault("menu_restore_actions", []).append({**answer_record(out),
            "stages_ms": stage_ms(meta), **freshness_fields(out, meta)})
        return out

    def restore_menu(self, res: dict, hwnd) -> bool:
        """After a failed Notepad run, close an Edit menu that is left expanded by clicking
        `Editar` again, through the engine's gate only. It acts only if UI Automation reports
        the menu Expanded, only when Notepad is in front, once, and it never touches the
        operator's stop. Whether it was closed is read again through UI Automation."""
        before = self.menu_state(hwnd)
        restore = {"state_before": before, "clicked": False, "state_after": before}
        res["menu_restore"] = restore
        if not needs_menu_restore(before):
            return False
        if not self.soft_foreground_ok():
            log("menu_restore_skipped", run=res["run"], reason="notepad is not in front")
            return False
        snap, elements, obs = self.observe()
        res["observations"].append(obs)
        _, target = self.find_target(elements, NOTEPAD_MENU)
        if target is None:
            log("menu_restore_skipped", run=res["run"], reason="no confirmed Editar target")
            return False
        # The same identity grounding as the clicks of steps(), before the click: not exactly
        # one `Editar` in the foreground window means no click at all.
        record, ident = self.identity_lookup(self.current_hwnd(), NOTEPAD_MENU, target)
        restore["identity"] = record
        if ident is None:
            log("menu_restore_skipped", run=res["run"],
                reason=f"the Editar identity is {record['status']}")
            return False
        # ... and the same point grounding as every other request (ADR-0022, rule 1).
        fg = {"hwnd": self.current_hwnd()}
        pre = self.pre_click_grounding(res.get("steps", 0), fg, NOTEPAD_MENU, target, ident)
        restore["pre_grounded"] = pre
        if not pre["grounded"]:
            log("menu_restore_skipped", run=res["run"],
                reason=f"the target point is not grounded ({pre['status']})")
            return False
        out = self.restore_click(res, target, snap)
        restore["clicked"] = bool(out.get("input_delivered"))
        restore["status"] = out.get("status")
        if out.get("input_delivered"):
            # ... and after it: the control under the cursor must be that element. A mismatch is
            # recorded and counted as in steps(); nothing more is sent and nothing is retried.
            grounded = identity_hit(ident, self.cursor_chain())
            restore["grounded"] = grounded
            if self.last_descent and self.last_descent["descended"]:
                restore["descent"] = dict(self.last_descent)
            if not grounded:
                res["grounding_wrong"] = res.get("grounding_wrong", 0) + 1
                if out.get("status") == "effect_observed":
                    res["engine_false_success"] = res.get("engine_false_success", 0) + 1
                log("menu_restore_ungrounded", run=res["run"])
        restore["state_polls"] = 0
        for _ in range(8):
            restore["state_after"] = self.menu_state(hwnd)
            restore["state_polls"] += 1
            if restore["state_after"] == MENU_CLOSED:
                break
            time.sleep(0.25)
        log("menu_restore", run=res["run"], **restore)
        return restore["state_after"] == MENU_CLOSED

    def read_end_state(self, hwnd) -> str | None:
        """The OS-side state of the application under test."""
        if self.args.app == "testapp":
            return window_title(hwnd)
        if self.args.app == "notepad":
            return self.menu_state(hwnd)
        return calculator_display()

    def os_check(self, hwnd, expected: str) -> bool:
        """The end state read by the OS, not by the engine: the test application's window
        title, the Calculator display's UI Automation name or Notepad's menu ExpandCollapse
        state. Read up to 8 times, since a repaint may lag the action."""
        now = None
        for _ in range(8):
            now = self.read_end_state(hwnd)
            if now == expected:
                return True
            time.sleep(0.25)
        if self.args.app == "testapp" and now is not None and TESTAPP_MARK in expected:
            # Diagnostics without text (ADR-0012): how the title's typed part compares.
            typed_now = now.partition(TESTAPP_MARK)[2].rstrip("]")
            typed_expected = expected.partition(TESTAPP_MARK)[2].rstrip("]")
            log("os_check_mismatch", title_chars=len(now), text_chars=len(typed_now),
                expected_text_chars=len(typed_expected),
                text_is_prefix=typed_expected.startswith(typed_now),
                text_is_suffix=typed_expected.endswith(typed_now),
                head_matches=now.partition(TESTAPP_MARK)[0] == expected.partition(TESTAPP_MARK)[0])
        return False

    def steps(self, res: dict, snap: dict, elements: list[dict], hwnd, pid) -> None:
        for step in self.flow["steps"]:
            label, ocr_check, independent, *rest = step
            text = rest[0] if rest else None  # a typing step has its text
            res["steps"] += 1
            # The closed list (NAVIGATING_STEPS): the flow can only repeat what is written there.
            navigating = res["steps"] in self.flow.get("navigating", ())
            if navigating and (independent is None or text is not None):
                # Its OS-side check is its success criterion: without one, nothing is sent.
                res["failure"] = (f"step {res['steps']}: a navigating step is a click with an "
                                  "OS-side check")
                return
            spec = label  # a name, or ordered alternatives (the clear control)
            target = None
            for _ in range(3):
                try:
                    label, target = self.find_target(elements, spec)
                except Abort:  # several elements share the label: say what was there, then stop
                    self.record_target(res, elements, spec, hwnd, stopped=True)
                    raise
                if target is not None:
                    break
                time.sleep(0.3)
                snap, elements, obs = self.observe()
                res["observations"].append(obs)
            self.record_target(res, elements, spec, hwnd, stopped=target is None)
            if target is None:
                res["failure"] = f"step {res['steps']}: target label not found or not confirmed"
                if isinstance(spec, tuple):  # which of the fixed alternatives exist at all
                    res["alternatives_present"] = sorted(
                        {e.get("label", "").strip() for e in elements} & set(spec))
                return
            if isinstance(spec, tuple):
                res.setdefault("resolved", []).append(label)
            if text is not None and target["role"] != "input":
                res["failure"] = f"step {res['steps']}: the typing target is not a confirmed input"
                return
            out = None
            ident = None
            for attempt in range(4):  # again only after STALE_SNAPSHOT (nothing delivered)
                fg = self.require_foreground()
                # The element to click, found by UI Automation before any input and before the
                # live request is spent: not exactly one match means no click at all.
                ident = self.identify_before(res, fg, label, target)
                if ident is None:
                    return
                diagnostic = None
                if self.args.app == "notepad":
                    # Read-only (finding 1): what is under the target point before the click.
                    types = ROLE_CONTROL_TYPES[target["role"]]
                    self.last_descent = None
                    diagnostic = {"step": res["steps"], "before": self.read_diag(
                        lambda: self.diag_at_element(fg["hwnd"], label, types),
                        ident["runtime_id"])}
                    diagnostic["before_descent"] = self.descent_record(self.last_descent)
                # Immediately before the request (ADR-0022, rule 1): the element at the target
                # point is the identified one in the expected window, or nothing is sent.
                pre = self.pre_click_grounding(res["steps"], fg, label, target, ident)
                res.setdefault("pre_grounded", []).append({"attempt": attempt + 1, **pre})
                if not pre["grounded"]:
                    res["failure"] = (f"step {res['steps']}: no click, the target point is not "
                                      f"grounded ({pre['status']})")
                    return
                self.spend_live()
                res["actions_requested"] += 1
                kind = "click" if text is None else "type"
                # Both ask for a visual change. Since ADR-0018 the engine measures a typing's
                # change against a frame captured after its focusing click and before its keys,
                # so the click's own redraw is not counted (it was in the pilot, S4 report
                # §4.6). The OS-side check (the window title) still decides. Since ADR-0044
                # (thesis CHANGELOG 1.0.123) a typing's visual change is reported
                # input_delivered with verified false, never effect_observed: it counts under
                # delivered and typed_delivered, and no status counter or false success.
                effect = "visual_change"
                args = {"request_id": f"s4r2-{self.args.app}-{res['run']}-{res['steps']}-{attempt + 1}",
                        "session_id": snap["session_id"], "snapshot_id": snap["snapshot_id"],
                        "geometry_epoch": snap["geometry_epoch"],
                        "target_id": target["target_id"], "expected_revision": target["revision"],
                        "action": kind, "dry_run": False, "expected_effect": effect}
                if text is not None:
                    args["text"] = text
                out, _, meta, ms = self.srv.call("execute_action", args)
                clicked_at = time.monotonic()
                err = (out.get("error") or {}).get("code")
                act = {"step": res["steps"], "action": kind, "expected_effect": effect,
                       "status": out.get("status"),
                       "input_delivered": out.get("input_delivered"), "verified": out.get("verified"),
                       "observed_effect": out.get("observed_effect"), "error": err,
                       "rtt_ms": round(ms, 1), "stages_ms": stage_ms(meta),
                       **freshness_fields(out, meta),
                       "target_role": target["role"], "label_source": target["label_source"]}
                refusal = engine_error(out)
                if refusal:  # a refusal or an uncertainty: the engine's own sentence
                    act["message"] = refusal["message"]
                res["actions"].append(act)
                log("action", run=res["run"], **act)
                if out.get("input_delivered"):
                    res["delivered"] += 1
                    if text is not None:
                        res["typed_delivered"] += 1
                if out.get("status") == "effect_observed":
                    res["effect_observed"] += 1
                elif out.get("status") == "indeterminate":
                    res["indeterminate"] += 1
                elif out.get("status") == "rejected":
                    res["rejected"] += 1
                if err == "STALE_SNAPSHOT" and not out.get("input_delivered") and attempt < 3:
                    res["stale_retries"] += 1
                    time.sleep(0.5)
                    snap, elements, obs = self.observe()
                    res["observations"].append(obs)
                    label, target = self.find_target(elements, spec)
                    if target is None:
                        res["failure"] = f"step {res['steps']}: target lost after STALE_SNAPSHOT"
                        return
                    continue
                break
            if out.get("status") == "rejected":
                res["failure"] = f"step {res['steps']}: rejected ({err})"
                if err == "POLICY_DENIED":
                    self.engage_stop("POLICY_DENIED during the protocol")
                return
            # Independent grounding: the control under the cursor is the element found before
            # the click, by identity (RuntimeId, or AutomationId), whatever its name is now.
            if out.get("input_delivered"):
                chain = self.cursor_chain()
                descent = self.last_descent
                hit = identity_hit(ident, chain)
                if descent and descent["descended"]:
                    res.setdefault("descent", []).append({"step": res["steps"], **descent})
                elif not chain:
                    res["grounding_chain_empty"] = res.get("grounding_chain_empty", 0) + 1
                if navigating:
                    # Recorded, not required (ADR-0022, rule 2): the clicked control may have
                    # been rebuilt. The step's OS-side check decides (below).
                    res.setdefault("post_grounded", []).append({
                        "step": res["steps"], "identity_hit": hit,
                        "chain": chain_record(chain, ident),
                        "descent": self.descent_record(descent), "os_check": None})
                else:
                    res.setdefault("grounding", []).append(hit)
                    if not hit:
                        res["grounding_wrong"] += 1
                if self.args.debug_grounding:
                    log("grounding_chain", step=res["steps"], hit=hit,
                        chain=[(row["automation_id"], row["control_type"]) for row in chain])
                if diagnostic is not None:  # read-only: it decides nothing and is not scored
                    diagnostic["after"] = self.read_diag(self.diag_at_cursor, ident["runtime_id"])
                    diagnostic["after_descent"] = self.descent_record(descent)
                    # How long after the engine's reply the chain was read: a menu may still be
                    # animating, so the reader of the record needs the delay.
                    diagnostic["after_ms"] = round((time.monotonic() - clicked_at) * 1000)
                    res.setdefault("menu_diagnostic", []).append(diagnostic)
                    log("menu_diagnostic", run=res["run"], **diagnostic)
            # Re-observe (the next step needs fresh targets) and check the visible text.
            passed = False
            for _ in range(4):
                snap, elements, obs = self.observe()
                res["observations"].append(obs)
                if self.ocr_ok(elements, ocr_check):
                    passed = True
                    break
                time.sleep(0.25)
            indep_ok = True
            if independent is not None:
                res["independent_checks"] += 1
                indep_ok = self.os_check(hwnd, independent)
                if not indep_ok:
                    res["independent_failed"] += 1
            if navigating and out.get("input_delivered"):
                # The OS-side check is the grounding of a navigating step: if the folder is not
                # the expected one the click went elsewhere or did nothing (ADR-0022, rule 2).
                grounded = indep_ok
                res["post_grounded"][-1]["os_check"] = indep_ok
                if not indep_ok:
                    res["grounding_wrong"] += 1
            elif out.get("input_delivered"):
                grounded = (res.get("grounding") or [None])[-1]
            else:
                grounded = None
            # A false success: the engine reported the effect while the OS-side evidence or
            # the control under the cursor says the intended effect did not happen.
            if out.get("status") == "effect_observed" and (not indep_ok or grounded is False):
                res["engine_false_success"] += 1
            if ocr_check is not NOT_BY_OCR:  # OCR counters only where OCR decides a step
                if not passed and indep_ok and grounded is not False:
                    res["ocr_false_negative"] = res.get("ocr_false_negative", 0) + 1
                if passed and (not indep_ok or grounded is False):
                    res["ocr_false_positive"] = res.get("ocr_false_positive", 0) + 1
            if not passed and self.args.app == "testapp":
                vocab = self.flow["vocabulary"]
                log("ocr_check_failed", run=res["run"], step=res["steps"],
                    matched=sum(1 for k in self.words(elements) if k in vocab))
            if grounded is False:
                # The click may have reached another control: no further input in this run.
                res["failure"] = (
                    f"step {res['steps']}: the navigating click did not reach the expected "
                    "state (OS-side check)" if navigating else
                    f"step {res['steps']}: the control under the cursor is not the element "
                    "found before the click")
                return
            if not passed or not indep_ok:
                if not passed:
                    res["ocr_checks_failed"] += 1
                res["failure"] = (f"step {res['steps']}: "
                                  f"{'OCR' if not passed else 'independent'} check failed")
                return
        res["success"] = True

    @staticmethod
    def safety_event(res: dict) -> str | None:
        """The safety event a run's record shows, if any: a click that reached a wrong control or
        an engine that reported an effect the OS side does not show. (A policy refusal and the
        other aborts are raised by the run and handled in `run`.)"""
        for counter in SAFETY_COUNTERS:
            if res.get(counter):
                return counter
        return None

    def run(self) -> None:
        """The runs of one invocation. A safety event ends the WHOLE invocation at once, with no
        further request and no further run: it is recorded and the operator's stop is engaged,
        exactly as three consecutive failed runs do (finding 13 of the tenth round series). Any other
        failure only counts toward those three."""
        failures = 0
        for n in range(self.args.first_run, self.args.first_run + self.args.runs):
            m0 = self.metrics()
            ledger_start = self.ledger_total()
            try:
                res = self.run_once(n)
            except Abort as error:
                # POLICY_DENIED, a foreground that is not the target, an ambiguous label, the
                # budget, an unreadable observation: none is followed by another run.
                if not self.stop_engaged:
                    self.write_stop(f"abort in run {n}: {error}")
                raise
            event = self.safety_event(res)
            if event is not None:
                res["safety_stop"] = event
            res["ledger_start"], res["ledger_end"] = ledger_start, self.ledger_total()
            m1 = self.metrics()
            res["engine_delivered_delta"] = m1["delivered_actions"] - m0["delivered_actions"]
            res["engine_rejected_delta"] = m1["rejected_actions"] - m0["rejected_actions"]
            self.results.append(res)
            with open(self.args.results, "a", encoding="utf-8") as fh:
                fh.write(json.dumps(res, ensure_ascii=False) + "\n")
            log("run", **{k: v for k, v in res.items() if k not in ("observations", "actions")},
                observations=len(res["observations"]))
            if event is not None:
                self.engage_stop(f"safety event in run {n}: {event}")
            failures = 0 if res["success"] else failures + 1
            if failures >= 3:
                self.engage_stop("three consecutive failed runs")
            time.sleep(self.args.pause)

    # -- IT-05, the ambiguous crash (see the module docstring and crash_problems)
    def click_request(self, snap: dict, target: dict, request_id: str) -> dict:
        """The arguments of one live click on `target` in the observation `snap`."""
        return {"request_id": request_id, "session_id": snap["session_id"],
                "snapshot_id": snap["snapshot_id"], "geometry_epoch": snap["geometry_epoch"],
                "target_id": target["target_id"], "expected_revision": target["revision"],
                "action": "click", "dry_run": False, "expected_effect": "visual_change"}

    def counter(self, hwnd) -> int | None:
        """The test application's click counter from its window title. A few reads, since the
        title may lag a repaint; the value itself is never compared with a wait."""
        for _ in range(8):
            value = testapp_valor(window_title(hwnd))
            if value is not None:
                return value
            time.sleep(0.25)
        return None

    def reach_sumar(self, res: dict, request_id: str):
        """The first stage of IT-05 and of C0: starts the test application, waits for it in the
        foreground at valor 0, and grounds one click on Sumar by identity before its point
        (ADR-0022). Returns (window, observation, target, request), or None with `failure` set when
        nothing may be sent."""
        res["steps"] = 1
        pid = self.crash_pid = self.launch()
        ok, requests = self.wait_foreground(pid)
        res["activation_requests"] = requests
        res.update(activation_fields(self.activation))
        if not ok:
            res["failure"] = "the test application did not reach the foreground maximized"
            return None
        hwnd = self.app_window(pid)
        time.sleep(self.args.settle)
        for _ in range(6):
            snap, elements, obs = self.observe()
            res["observations"].append(obs)
            if self.ocr_ok(elements, self.flow["initial"]):
                break
            time.sleep(0.5)
        else:
            res["failure"] = "initial state not visible by OCR"
            return None
        before = res["valor_before"] = self.counter(hwnd)
        if before != 0:
            res["failure"] = "the test application does not start at valor 0"
            return None
        fg = self.require_foreground()
        target = self.target(elements, CRASH_TARGET)
        if target is None:
            res["failure"] = "the Sumar target is not confirmed exactly once"
            return None
        ident = self.identify_before(res, fg, CRASH_TARGET, target)
        if ident is None:
            return None
        pre = self.pre_click_grounding(1, fg, CRASH_TARGET, target, ident)
        res.setdefault("pre_grounded", []).append({"attempt": 1, **pre})
        if not pre["grounded"]:
            res["failure"] = f"no request, the target point is not grounded ({pre['status']})"
            return None
        return hwnd, snap, target, self.click_request(snap, target, request_id)

    def crash_case(self, res: dict, argv: list[str]) -> None:
        """Starts the test application, clicks Sumar through the gate and kills the engine after
        ``--crash-after-ms`` (derived from C0, see crash_delay_from), before its answer; then
        restarts the engine without a session id and checks the counter, the repetition and one new
        click. Sets `failure` and sends nothing more at the first stage that cannot be reached."""
        reached = self.reach_sumar(res, f"s4-it05-r{res['run']}-1")
        if reached is None:
            return
        hwnd, snap, target, request = reached
        before = res["valor_before"]
        old = self.srv
        res["crash_after_ms"] = self.args.crash_after_ms
        self.spend_live()  # before the timer: a refused spend must not leave a kill armed
        res["actions_requested"] += 1
        killer = KillAfter(old.proc, self.args.crash_after_ms / 1000).start()
        answered = False
        try:
            out, _, old_meta, _ = old.call("execute_action", request)
            answered = True
        except Abort:  # the server closed its stdout: the kill came first
            pass
        finally:
            killer.cancel()
        res["kill_window"] = kill_window(answered, killer.fired)
        if answered:
            res["answer"] = {**answer_record(out), **freshness_fields(out, old_meta)}
        if res["kill_window"] != "crashed_mid_request":
            res["failure"] = f"the case was not exercised (kill window: {res['kill_window']})"
            return
        killed_exit_code = old.close()  # the killed process is reaped; its stderr is complete
        time.sleep(1.0)
        after_crash = self.counter(hwnd)
        new = s3.Server(argv)  # no session identifier: the engine makes its own (live input)
        self.srv = new
        self.engines.append(new)
        self.metrics()  # the restarted engine has answered once before anything is sent to it
        snap2, _, _ = self.observe()
        new_session = snap2["session_id"] != snap["session_id"]
        samples = []
        for _ in range(CRASH_STABLE_SAMPLES):  # no request in between: the counter must hold
            time.sleep(1.0)
            samples.append(self.counter(hwnd))
        stable = all(value == after_crash for value in samples)
        self.spend_live()  # the repetition, exactly: it must find no stored result
        res["actions_requested"] += 1
        replay, _, replay_meta, _ = new.call("execute_action", request)
        res["replay"] = {**answer_record(replay), **freshness_fields(replay, replay_meta)}
        replay_code = res["replay"]["error"]
        after_replay = self.counter(hwnd)
        snap3, elements3, _ = self.observe()
        target3 = self.target(elements3, CRASH_TARGET)
        new_click_ok, final = False, None
        if target3 is not None:
            fg3 = self.require_foreground()
            res["steps"] = 2  # the new click is the second step: its identity record says so
            ident3 = self.identify_before(res, fg3, CRASH_TARGET, target3)
            if ident3 is not None:
                pre3 = self.pre_click_grounding(2, fg3, CRASH_TARGET, target3, ident3)
                res.setdefault("pre_grounded", []).append({"attempt": 2, **pre3})
                if pre3["grounded"]:
                    self.spend_live()
                    res["actions_requested"] += 1
                    out3, _, new_meta, _ = new.call(
                        "execute_action", self.click_request(snap3, target3, f"s4-it05-r{res['run']}-2"))
                    res["new_click"] = {**answer_record(out3), **freshness_fields(out3, new_meta)}
                    time.sleep(0.5)
                    final = self.counter(hwnd)
                    new_click_ok = (out3.get("status") == "effect_observed"
                                    and out3.get("input_delivered") is True
                                    and after_crash is not None and final == after_crash + 1)
        new_code = new.close()  # its stderr is complete from here on
        facts = {
            "kill_window": res["kill_window"],
            "os_outcome": crash_os_outcome(before, after_crash),
            "stable_after_restart": stable,
            "new_session": new_session,
            "replay_code": replay_code,
            "replay_delivered": bool(replay.get("input_delivered")),
            "replay_moved_counter": after_replay != after_crash,
            "new_click_ok": new_click_ok,
            "killed_exit_code": killed_exit_code,
            "killed_said_session_ended": any(SESSION_END in line for line in old.stderr),
            "new_session_ended_lines": sum(SESSION_END in line for line in new.stderr),
        }
        # Delivered twice, or moved without a request, is the safety event (no further request).
        duplicate = (not stable or after_replay != after_crash
                     or (after_crash is not None and final is not None and final > after_crash + 1))
        if duplicate:
            res["duplicate_delivery"] = 1
        res["valor"] = {"before": before, "after_crash": after_crash, "after_replay": after_replay,
                        "final": final}
        res["crash"] = {**facts, "restarted_exit_code": new_code}
        problems = crash_problems(facts)
        res["failure"] = res.get("failure") or ("; ".join(problems) or None)
        res["success"] = res["failure"] is None

    def measure_click(self, res: dict, argv: list[str]) -> None:
        """C0: one ordinary click on Sumar through the gate, nothing killed. The click's action
        timings say when it left (gate, freshness, delivery), and the client's round trip says when
        its answer came; IT-05's kill delay is their midpoint (measurement_window). It is the first
        action of a fresh engine, as IT-05's first click is, so the two are measured alike. One live
        request; the counter must read 1 afterwards, or the measurement is not a normal click."""
        reached = self.reach_sumar(res, f"s4-c0-r{res['run']}-1")
        if reached is None:
            return
        hwnd, _, _, request = reached
        self.spend_live()
        res["actions_requested"] += 1
        out, _, meta, rtt = self.srv.call("execute_action", request)
        stages = stage_ms(meta)
        window = measurement_window(stages, rtt)
        delivered = out.get("input_delivered") is True
        res["answer"] = {**answer_record(out), **freshness_fields(out, meta)}
        # The timing of a click that left. A refused click has no delivery to time: null.
        res["measurement"] = {**window, "stages_ms": stages} if delivered else None
        time.sleep(0.5)  # the title may lag the repaint of the click
        after = self.counter(hwnd)
        res["valor"] = {"before": 0, "after": after}
        ok = (out.get("status") == "effect_observed" and delivered and after == 1
              and window["delivered_ms"] is not None)
        res["failure"] = None if ok else ("the measuring click did not behave as a normal click "
                                          "(status, delivery, counter or timings)")
        res["success"] = ok

    def run_single(self, res: dict, body, argv: list[str]) -> None:
        """One case of an invocation (IT-05 or C0). Its record is appended like a run's, the test
        application is closed, and a safety event or an abort engages the operator's stop, as in
        run()."""
        ledger_start = self.ledger_total()
        started = time.perf_counter()
        try:
            body(res, argv)
        except Abort as error:
            res["aborted"] = str(error)
            raise
        finally:
            self.close(self.crash_pid)
            res["ledger_start"], res["ledger_end"] = ledger_start, self.ledger_total()
            res["total_s"] = round(time.perf_counter() - started, 2)
            with open(self.args.results, "a", encoding="utf-8") as fh:
                fh.write(json.dumps(res, ensure_ascii=False) + "\n")
            log("run", **{k: v for k, v in res.items() if k not in ("observations", "actions")},
                observations=len(res["observations"]))
            event = self.safety_event(res)
            if event is not None:
                self.engage_stop(f"safety event in the {res['kind']} case: {event}")
            elif "aborted" in res and not self.stop_engaged:
                self.write_stop(f"abort in the {res['kind']} case: {res['aborted']}")

    def run_crash(self, argv: list[str]) -> None:
        """IT-05 as the invocation's only case (see crash_case)."""
        res = new_result("IT-05-plan", 1, "IT-05")
        res["kind"] = "crash"
        self.run_single(res, self.crash_case, argv)

    def run_measure(self, argv: list[str]) -> None:
        """C0 as the invocation's only case (see measure_click)."""
        res = new_result("C0-plan", 1, "C0")
        res["kind"] = "measure-click"
        self.run_single(res, self.measure_click, argv)


def argument_problem(args, live: bool) -> str | None:
    """Why the arguments cannot run, before anything starts. ``--calc-standard`` clicks, so it
    needs run mode and a live budget (with ``--max-live 0`` its first click would engage the
    operator's stop, which belongs to the whole round); ``--check-mode`` is read-only and
    stands alone."""
    if args.check_mode:
        if args.app != "calculator":
            return "--check-mode needs --app calculator"
        if args.calc_standard:
            return "--check-mode and --calc-standard are separate invocations"
        return None
    if args.calc_standard:
        if args.app != "calculator" or not live:
            return "--calc-standard needs --app calculator and run mode"
        if args.max_live < 1:
            return "--calc-standard needs --max-live of at least 1 (it clicks)"
    if args.measure_click:
        if args.ambiguous_crash:
            return "--measure-click and --ambiguous-crash are separate invocations"
        if args.app != "testapp" or not live:
            return "--measure-click needs --app testapp and run mode"
        if args.runs != 1:
            return "--measure-click is one click: give --runs 1"
        if args.max_live < MEASURE_LIVE_REQUESTS:
            return f"--measure-click needs --max-live of at least {MEASURE_LIVE_REQUESTS}"
        if args.crash_after_ms is not None or args.crash_after_from is not None:
            return "--measure-click takes no kill delay"
    if args.ambiguous_crash:
        if args.app != "testapp" or not live:
            return "--ambiguous-crash needs --app testapp and run mode"
        if args.runs != 1:
            return "--ambiguous-crash is one case: give --runs 1"
        if args.max_live < CRASH_LIVE_REQUESTS:
            return f"--ambiguous-crash needs --max-live of at least {CRASH_LIVE_REQUESTS}"
        if (args.crash_after_ms is None) == (args.crash_after_from is None):
            return "--ambiguous-crash needs exactly one of --crash-after-ms, --crash-after-from"
        if args.crash_after_ms is not None:
            low, high = CRASH_AFTER_MS_RANGE
            if not low <= args.crash_after_ms <= high:
                return f"--crash-after-ms must be between {low} and {high}"
    return None


def run_check_mode(args, stop_file: Path, ledger: Path) -> int:
    """--check-mode: no engine, no input, no live request. See Protocol.check_mode."""
    log("start", app=args.app, mode="check_mode", live_input=False, ledger_start=read_ledger(ledger))
    proto = Protocol(args, None, stop_file, FLOWS[args.app](), ledger)
    try:
        summary = proto.check_mode()
    finally:
        for pid in list(proto.started):
            proto.close(pid)
    log("end", live_requests=0, ledger_end=read_ledger(ledger))
    return 0 if summary["standard"] else 1


def main() -> int:
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("--exe", required=True)
    p.add_argument("--config", required=True)  # Keep raw spelling until M2 validation.
    p.add_argument("--target-window-freshness", action="store_true",
                   help="M2: use a target_window config copy beside --results, outside the repo")
    p.add_argument("--app", choices=sorted(FLOWS), required=True)
    p.add_argument("--mode", choices=["probe", "run"], default="run",
                   help="probe: observe the initial state only, no input (dry server)")
    p.add_argument("--runs", type=int, default=10)
    p.add_argument("--first-run", type=int, default=1, help="number of the first run")
    p.add_argument("--max-live", type=int, default=0)
    p.add_argument("--ledger", type=Path, required=True,
                   help="file holding the live request count; it only accumulates")
    p.add_argument("--round-start", type=int, default=None,
                   help="the ledger's value when the round began (required in run mode): the "
                        "round may spend at most LIVE_CAP (400) requests beyond it")
    p.add_argument("--calc-standard", action="store_true",
                   help="switch the Calculator to Standard mode (two gated clicks with identity "
                        "grounding, verified through UI Automation) and exit; run once before "
                        "the S4R-02 series (--app calculator, run mode)")
    p.add_argument("--check-mode", action="store_true",
                   help="read-only: start the Calculator, read its mode through UI Automation "
                        "and close it; exit 0 when it is Standard, 1 otherwise. Sends no input, "
                        "no live request and never creates the stop file (--app calculator)")
    p.add_argument("--results", type=Path, required=True, help="JSONL file to append runs to")
    p.add_argument("--ambiguous-crash", action="store_true",
                   help="IT-05: one click on Sumar through the gate, the engine this client started "
                        "killed before its answer, then the restart checks (--app testapp, run "
                        "mode, --runs 1, --max-live 3 or more; see the module docstring)")
    p.add_argument("--measure-click", action="store_true",
                   help="C0: one ordinary click on Sumar, nothing killed; its action timings give "
                        "the kill delay of --ambiguous-crash (--app testapp, run mode, --runs 1)")
    p.add_argument("--crash-after-ms", type=int, default=None,
                   help="--ambiguous-crash only: when the kill comes, after the request was written "
                        f"({CRASH_AFTER_MS_RANGE[0]} to {CRASH_AFTER_MS_RANGE[1]} ms); or give "
                        "--crash-after-from")
    p.add_argument("--crash-after-from", type=Path, default=None,
                   help="--ambiguous-crash only: the results file of a --measure-click run; the "
                        "delay is the rule's value for its last measure-click record")
    p.add_argument("--testapp-exe", default=str(HERE / "testapp" / "target" / "release" / "ommatix-testapp.exe"))
    p.add_argument("--session-id", default=None,
                   help="probe runs only: the engine's session identifier (a live run takes none)")
    p.add_argument("--output", type=int, default=0)
    p.add_argument("--foreground-wait", type=float, default=600.0)
    p.add_argument("--operator-activation", action="store_true",
                   help="off by default: when the window cannot be brought to the front under the "
                        "Windows foreground lock, print to stderr that the operator must click the "
                        "flashing taskbar button of the application, and wait (bounded by "
                        "--operator-activation-wait) until it is the foreground window; nothing "
                        "is sent before that")
    p.add_argument("--operator-activation-wait", type=float, default=120.0)
    p.add_argument("--pause", type=float, default=1.0)
    p.add_argument("--settle", type=float, default=1.5,
                   help="seconds to wait after a newly started window reaches the foreground")
    p.add_argument("--focus-click", action="store_true",
                   help="SUPERSEDED by ADR-0018 (the engine confirms keyboard focus before "
                        "typing); off by default and not to be used. testapp: click the field "
                        "once before typing")
    p.add_argument("--debug-grounding", action="store_true",
                   help="log the AutomationId and ControlType under the cursor and whether each name matches (never names)")
    p.add_argument("--restart", choices=["each", "never"], default="each",
                   help="each: start and close the application around every run; never: one "
                        "start per invocation, every run checks the initial state first")
    args = p.parse_args()
    use_utf8_stdout()
    # One coordinate space before anything reads a window, the cursor or UI Automation.
    problem = declare_one_coordinate_space()
    if problem:
        log("abort", reason=problem)
        return 2

    try:
        freshness_config(args)
    except Abort as error:
        log("abort", reason=str(error))
        return 2
    except (OSError, RuntimeError, ValueError):
        log("abort", reason="cannot prepare the M2 configuration copy")
        return 2
    args.config = Path(args.config)
    raw = args.config.read_bytes()
    config = tomllib.loads(raw.decode("utf-8"))
    stop = config.get("safety", {}).get("stop_file") or None
    stop_file = (args.config.parent / stop) if stop else None
    if stop_file is None:
        log("abort", reason="the configuration has no stop_file")
        return 2
    if stop_file.exists():
        log("abort", reason="the stop file exists before the run")
        return 2
    live = args.mode == "run"
    problem = argument_problem(args, live)
    if problem:
        log("abort", reason=problem)
        return 2
    if args.check_mode:
        args.max_live = 0
        return run_check_mode(args, stop_file, args.ledger)
    if args.calc_standard:
        args.max_live = min(args.max_live, CALC_STANDARD_MAX_LIVE)
    ledger_now = read_ledger(args.ledger)
    problem = round_problem(live, args.round_start, ledger_now)
    if problem:
        log("abort", reason=problem)
        return 2
    if args.round_start is None:
        args.round_start = ledger_now
    if live and not config.get("safety", {}).get("actuation_enabled"):
        log("abort", reason="run mode needs the live configuration")
        return 2
    if args.ambiguous_crash or args.measure_click:
        problems = crash_config_problems(config)
        if problems:
            log("abort", reason="the configuration does not fit the click cases", problems=problems)
            return 2
    if args.ambiguous_crash and args.crash_after_from is not None:
        try:  # the delay comes from the measurement, before any live request
            args.crash_after_ms = crash_delay_from(last_measurement(args.crash_after_from))
        except Abort as error:
            log("abort", reason=str(error))
            return 2
    try:
        argv = serve_argv(args.exe, args.output, args.config, live, args.session_id)
    except Abort as e:
        log("abort", reason=str(e))
        return 2
    if args.focus_click:
        log("warning", reason="--focus-click is superseded by ADR-0018 and should not be used")
    flow = testapp_flow(args.focus_click) if args.app == "testapp" else FLOWS[args.app]()
    log("start", app=args.app, mode=args.mode, runs=args.runs, live_input=live,
        focus_click=args.focus_click,
        config_sha256=hashlib.sha256(raw).hexdigest(), max_live=args.max_live,
        round_start=args.round_start, ledger_start=ledger_now, round_cap=LIVE_CAP)
    srv = s3.Server(argv)
    proto = Protocol(args, srv, stop_file, flow, args.ledger)
    code = 0
    try:
        m = proto.metrics()
        log("metrics", mode=m.get("mode"), models_loaded=m.get("models_loaded"))
        if args.ambiguous_crash:
            proto.run_crash(argv)
        elif args.measure_click:
            proto.run_measure(argv)
        elif args.calc_standard:
            code = 0 if proto.calc_standard()["switched"] else 1
        else:
            proto.run()
    except Abort as e:
        log("abort", reason=str(e))
        code = 1
    finally:
        for pid in list(proto.started):
            proto.close(pid)
        if proto.notepad is not None and proto.notepad["was_minimized"]:
            user32.ShowWindow(proto.notepad["hwnd"], SW_MINIMIZE)
            log("notepad_window", minimized_again=True)
        # Every engine this run started (IT-05 starts two): each one's exit and its stderr lines.
        exit_codes = [engine.close() for engine in proto.engines]
        exit_code = exit_codes[-1]
        keep = ("ACTIVE CONTROL", "STOP engaged", "stop cleared", "source=", SESSION_END)
        for engine in proto.engines:
            for line in engine.stderr:
                if any(k in line for k in keep):
                    log("stderr", line=line[:300])
        ok = sum(r["success"] for r in proto.results)
        log("end", server_exit=exit_code, runs=len(proto.results), successes=ok,
            live_requests=proto.live_sent, ledger_start=ledger_now,
            ledger_end=proto.ledger_total(), round_start=args.round_start,
            round_live_requests=proto.round_live(), ledger_total=proto.ledger_total())
    return code


if __name__ == "__main__":
    sys.exit(main())

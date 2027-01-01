"""Optional Linux AT-SPI helper. Only act on the verified IDE's own panel."""
import fcntl
import signal
import sys
import time
from pathlib import Path

signal.alarm(7)
import gi
gi.require_version("Atspi", "2.0")
from gi.repository import Atspi, GLib

owner, port, marker, job, lock = sys.argv[1:]
label = "antigravity, antigravity — signed in as " + sys.stdin.read().casefold()
origin = "http://127.0.0.1:" + port
state = Atspi.StateType


def descendants(root):
    for child in root:
        if child is not None:
            yield child
            yield from descendants(child)


def current():
    try:
        return Path(marker).read_text() == job
    except FileNotFoundError:
        return False


def complete(dialog):
    nodes = list(descendants(dialog))
    if not any(n.get_role() == Atspi.Role.HEADING and n.get_name() == "Before you get started"
               for n in nodes):
        return
    buttons = [n for n in nodes if n.get_role() == Atspi.Role.PUSH_BUTTON]
    boxes = [n for n in nodes if n.get_role() == Atspi.Role.CHECK_BOX]
    if len(buttons) != 1 or len(boxes) != 2:
        return
    button = buttons[0]
    if (button.get_name() != "Continue" or not button.get_state_set().contains(state.ENABLED)
            or button.get_action_name(0) != "press"):
        return
    # Serialize the final check with switches and rollback.
    with open(lock, "rb") as guard:
        fcntl.flock(guard, fcntl.LOCK_SH | fcntl.LOCK_NB)
        if not current():
            return
        for box, prefix in zip(boxes, ("Help us improve Antigravity.", "Stay up to date.")):
            flags = box.get_state_set()
            if (not box.get_name().startswith(prefix) or not flags.contains(state.CHECKABLE)
                    or flags.contains(state.CHECKED) or flags.contains(state.INDETERMINATE)):
                return
        button.do_action(0)


def inspect_window(window):
    nodes = list(descendants(window))
    if not any(n.get_role() == Atspi.Role.PUSH_BUTTON and n.get_name().casefold() == label
               for bar in nodes if bar.get_role() == Atspi.Role.STATUS_BAR
               for n in descendants(bar)):
        return False
    loaded = False
    for doc in nodes:
        if doc.get_role() != Atspi.Role.DOCUMENT_WEB or doc.get_name() != "Antigravity":
            continue
        uri = doc.get_document_attributes().get("URI", "").partition("?")[0]
        if uri not in (origin + "/", origin + "/settings-standalone"):
            continue
        loaded = True
        for dialog in descendants(doc):
            if (dialog.get_role() == Atspi.Role.DIALOG
                    and dialog.get_attributes().get("class", "").split()[:1] == ["agy-dialog"]):
                complete(dialog)
    return loaded


app = next((a for a in Atspi.get_desktop(0) if a.get_process_id() == int(owner)), None)
if app is not None:
    ready = None
    while current():
        try:
            loaded = [inspect_window(window) for window in app]
            if any(loaded):
                ready = ready or time.monotonic()
                if time.monotonic() - ready > 1:
                    break
            else:
                ready = None
        except (GLib.Error, BlockingIOError):
            pass
        time.sleep(0.15)


# Avoid removing a replacement job if another switch has started.
with open(lock, "rb") as guard:
    fcntl.flock(guard, fcntl.LOCK_SH)
    if current():
        Path(marker).unlink()

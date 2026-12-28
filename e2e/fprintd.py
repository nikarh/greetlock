"""Stands in for fprintd, with two readers and no hardware. What the readers see is said through /run/finger:

    signal DEVICE RESULT    a scan has this result, whoever started it, even if nobody did
    busy, free              another program holds the first reader

Calls are written to /tmp/fprintd.log.
"""

import os
import threading

import dbus
import dbus.mainloop.glib
import dbus.service
from gi.repository import GLib

NAME = "net.reactivated.Fprint"
ROOT = "/net/reactivated/Fprint"
FIFO = "/run/finger"


def log(text):
    with open("/tmp/fprintd.log", "a") as file:
        file.write(text + "\n")


class InUse(dbus.DBusException):
    _dbus_error_name = f"{NAME}.Error.AlreadyInUse"


class Manager(dbus.service.Object):
    @dbus.service.method(f"{NAME}.Manager", out_signature="o")
    def GetDefaultDevice(self):
        return dbus.ObjectPath(f"{ROOT}/Device/0")

    # From here on what only pam_fprintd asks for

    @dbus.service.method(f"{NAME}.Manager", out_signature="ao")
    def GetDevices(self):
        return [dbus.ObjectPath(f"{ROOT}/Device/{i}") for i in range(2)]


class Device(dbus.service.Object):
    owner = None
    # Of the user's fingers, only the first reader knows any
    fingers = ()

    @dbus.service.method(f"{NAME}.Device", in_signature="s", out_signature="as")
    def ListEnrolledFingers(self, user):
        return dbus.Array(self.fingers, signature="s")

    @dbus.service.method("org.freedesktop.DBus.Properties", in_signature="ss", out_signature="v")
    def Get(self, interface, name):
        return {"scan-type": "press", "name": "Test reader"}[name]

    @dbus.service.method(f"{NAME}.Device", in_signature="s", sender_keyword="sender")
    def Claim(self, user, sender):
        log(f"Claim {user!r}" + (" refused" if self.owner else ""))
        if self.owner:
            raise InUse("the reader is in use")
        self.owner = sender

    @dbus.service.method(f"{NAME}.Device")
    def Release(self):
        log("Release")
        self.owner = None

    @dbus.service.method(f"{NAME}.Device", in_signature="s")
    def VerifyStart(self, finger):
        log(f"VerifyStart {finger}")

    @dbus.service.method(f"{NAME}.Device")
    def VerifyStop(self):
        log("VerifyStop")

    @dbus.service.signal(f"{NAME}.Device", signature="sb")
    def VerifyStatus(self, result, done):
        log(f"VerifyStatus {result}")


def gone(name, _old, new):
    if not new:
        for device in devices:
            if device.owner == name:
                device.owner = None


def command(line):
    match line.split():
        case ["signal", device, result]:
            devices[int(device)].VerifyStatus(result, result in ("verify-match", "verify-no-match"))
        case ["busy"]:
            devices[0].owner = "somebody"
        case ["free"]:
            devices[0].owner = None


def commands():
    while True:
        with open(FIFO) as fifo:
            for line in fifo:
                GLib.idle_add(command, line)


dbus.mainloop.glib.DBusGMainLoop(set_as_default=True)
bus = dbus.SystemBus()
manager = Manager(bus, f"{ROOT}/Manager")
devices = [Device(bus, f"{ROOT}/Device/{i}") for i in range(2)]
devices[0].fingers = ("right-index-finger",)
bus.add_signal_receiver(gone, "NameOwnerChanged", "org.freedesktop.DBus")
if not os.path.exists(FIFO):
    os.mkfifo(FIFO)
threading.Thread(target=commands, daemon=True).start()
name = dbus.service.BusName(NAME, bus, do_not_queue=True)
log("ready")
GLib.MainLoop().run()

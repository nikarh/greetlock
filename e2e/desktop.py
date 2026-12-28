"""A desktop in a VM: greetd starts a compositor for a user, with a magenta background that no lock screen may let
through, and the agent that runs commands in the session."""

import contextlib
import json
import shlex
import subprocess
import time
from pathlib import Path

from vm import USERS, VM, Failed, Screen

HERE = Path(__file__).parent
ROOT = HERE.parent
MAGENTA = (255, 0, 255)
# The desktop of each user
COLORS = {"alice": MAGENTA, "bob": (0, 255, 255), "carol": (255, 255, 0)}
# From dist/themes/default.toml: the border of the field after a wrong password
FAILED = (0xFF, 0x55, 0x55)
BACKGROUND = (0x1E, 0x1F, 0x29)

# The tests know where things are. With this the config's sizes are pixels, instead of fifths of a millimeter
SCALE = '\n[general.scale]\n"Virtual-1" = 1.0\n"Virtual-2" = 1.0\n'


def config(theme=None):
    """The one that greetlock comes with. Without a theme the default one is written out in it, so that tests can change
    what it says."""
    text = (ROOT / "dist/config.toml").read_text()
    if theme:
        text = text.replace('theme = "default"', f'theme = "{theme}"')
    else:
        text = text.replace('theme = "default"\n', "") + (ROOT / "dist/themes/default.toml").read_text()
    return text + SCALE


ENVIRONMENT = "env WLR_RENDERER_ALLOW_SOFTWARE=1 LIBGL_ALWAYS_SOFTWARE=1 RUST_LOG=debug"
START = "/opt/e2e/start.sh"
START_SCRIPT = """#!/bin/sh
python3 -I /opt/e2e/agent.py &
case $USER in alice) color=ff00ff;; bob) color=00ffff;; *) color=ffff00;; esac
exec swaybg -c "#$color"
"""

# For each: the command, where its config goes, and the config. Super+L locks, as people would have it
COMPOSITORS = {
    "sway": ("sway", ".config/sway/config", f"""
default_border none
bindsym Mod4+l exec greetlock
exec {START}
"""),
    "hyprland": ("Hyprland", ".config/hypr/hyprland.lua", f"""
hl.config({{
    misc = {{
        disable_hyprland_logo = true,
        disable_splash_rendering = true,
        disable_watchdog_warning = true,
        allow_session_lock_restore = true,
    }},
    ecosystem = {{ no_update_news = true, no_donation_nag = true }},
    animations = {{ enabled = false }},
}})
hl.bind("SUPER + L", hl.dsp.exec_cmd("greetlock"))
hl.on("hyprland.start", function() hl.exec_cmd("{START}") end)
"""),
    # On a screen of its own it wants a real GPU. As a window it doesn't, and everything about locking is the same
    "niri": ("sway --config /opt/e2e/niri-in-sway.conf", ".config/niri/config.kdl", f"""
hotkey-overlay {{
    skip-at-startup
}}
binds {{
    Mod+L {{ spawn "greetlock"; }}
}}
spawn-at-startup "{START}"
"""),
    "labwc": ("labwc", ".config/labwc/rc.xml", """<?xml version="1.0"?>
<labwc_config><keyboard><keybind key="W-l"><action name="Execute" command="greetlock"/></keybind></keyboard></labwc_config>
"""),
}
NIRI_IN_SWAY = """
default_border none
for_window [app_id=".*"] fullscreen enable
exec niri
"""
AUTOSTART = {"labwc": (".config/labwc/autostart", f"{START} &\n")}

# The login screen: without a compositor, or how to start one for it, with the configs of dist/greeter
GREETERS = {
    "direct": "greetlock greeter",
    "sway": "sway --config /usr/share/greetlock/greeter/sway.conf",
    "hyprland": "Hyprland --config /usr/share/greetlock/greeter/hyprland.lua",
    "labwc": "labwc --config-dir /usr/share/greetlock/greeter/labwc",
    "cage": "cage -s -- greetlock greeter",
}


# QEMU's monitor has 75 pictures a second, and each is drawn without a GPU: most of what a machine computes. This makes it
# the same one with 30, by a slower clock of the pixels. The driver only looks at that when it starts
SLOWER = """import os
from pathlib import Path
edid = bytearray(Path("/sys/class/drm/card0-Virtual-1/edid").read_bytes())
edid[54:56] = (int.from_bytes(edid[54:56], "little") * 30 // 75).to_bytes(2, "little")
edid[127] = -sum(edid[:127]) % 256
os.makedirs("/usr/lib/firmware/edid", exist_ok=True)
Path("/usr/lib/firmware/edid/slower.bin").write_bytes(edid)
Path("/sys/module/drm/parameters/edid_firmware").write_text("edid/slower.bin")
driver = Path("/sys/bus/virtio/drivers/virtio_gpu")
for card in [path.name for path in driver.glob("virtio*")]:
    (driver / "unbind").write_text(card)
    (driver / "bind").write_text(card)
"""


def install(vm, binary):
    """greetlock as its package would install it."""
    vm.put(binary, "/usr/bin/greetlock")
    for name, path in {
        "greetlock.pam": "/etc/pam.d/greetlock",
        "greetlock-greeter@.service": "/usr/lib/systemd/system/greetlock-greeter@.service",
        "greetlock-handover.socket": "/usr/lib/systemd/system/greetlock-handover.socket",
        "greetlock-handover@.service": "/usr/lib/systemd/system/greetlock-handover@.service",
        "greetlock.rules": "/usr/share/polkit-1/rules.d/50-greetlock.rules",
        "greetlock.tmpfiles": "/usr/lib/tmpfiles.d/greetlock.conf",
        "greetlock-standby.service": "/usr/lib/systemd/user/greetlock-standby.service",
    }.items():
        vm.put(ROOT / "dist" / name, path, "644")
    for name in ["sway.conf", "hyprland.lua", "labwc/rc.xml", "labwc/autostart"]:
        vm.put(ROOT / "dist/greeter" / name, f"/usr/share/greetlock/greeter/{name}", "644")
    vm.write("/etc/greetlock/config.toml", config())
    vm.put(HERE / "agent.py", "/opt/e2e/agent.py", "644")
    vm.write(START, START_SCRIPT, "755")
    vm.write("/opt/e2e/niri-in-sway.conf", NIRI_IN_SWAY)
    # Otherwise three wrong passwords lock the account for ten minutes, and there are two seconds after each
    vm.write("/etc/security/faillock.conf", "deny = 0\nnodelay\n")
    vm.root("sed -i '/^auth.*pam_unix.so/ s/$/ nodelay/' /etc/pam.d/system-auth && grep -q 'pam_unix.so.* nodelay' /etc/pam.d/system-auth")
    vm.root("faillock --user alice --reset; faillock --user bob --reset")
    vm.root("systemd-tmpfiles --create greetlock.conf; systemctl daemon-reload; systemctl restart polkit; "
            "systemctl enable --now greetlock-handover.socket")
    vm.write("/opt/e2e/slower.py", SLOWER)
    vm.root("python3 -I /opt/e2e/slower.py")
    # For half a minute it would ask for the rules of a wireless network that isn't there, and everybody hears each time
    vm.root("modprobe -r cfg80211")


def install_module(vm):
    """The PAM module of pam_question.c"""
    module = vm.dir / "pam_question.so"
    subprocess.run(["cc", "-shared", "-fPIC", "-o", module, HERE / "pam_question.c", "-lpam"], check=True)
    vm.put(module, "/usr/lib/security/pam_question.so")


FPRINT_POLICY = """<!DOCTYPE busconfig PUBLIC "-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN"
 "http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd">
<busconfig>
  <policy user="root"><allow own="net.reactivated.Fprint"/></policy>
  <policy context="default"><allow send_destination="net.reactivated.Fprint"/></policy>
</busconfig>
"""


class Reader:
    """The fingerprint reader of fprintd.py."""

    def __init__(self, vm):
        self.vm = vm

    def __enter__(self):
        self.vm.put(HERE / "fprintd.py", "/opt/e2e/fprintd.py", "644")
        self.vm.write("/usr/share/dbus-1/system.d/net.reactivated.Fprint.conf", FPRINT_POLICY)
        self.vm.root("busctl call org.freedesktop.DBus / org.freedesktop.DBus ReloadConfig; "
                     "systemctl reset-failed fake-fprintd 2> /dev/null; rm -f /tmp/fprintd.log; "
                     "systemd-run -q --unit fake-fprintd python3 -I /opt/e2e/fprintd.py")
        self.wait_for("ready")
        return self

    def __exit__(self, *_):
        self.vm.root("systemctl stop fake-fprintd", check=False)

    def say(self, command):
        self.vm.root(f"echo {command} > /run/finger")

    def wait_for(self, line, times=1):
        self.vm.wait_for(f"test $(grep -c '^{line}' /tmp/fprintd.log) -ge {times}")


class Desktop:
    def __init__(self, vm, compositor, user="alice"):
        self.vm, self.compositor, self.user = vm, compositor, user
        # More variables for the compositor
        self.environment = ""
        self.config = config()

    def configure(self, user=None):
        user = user or self.user
        _, path, config = COMPOSITORS[self.compositor]
        files = [(path, config)] + ([AUTOSTART[self.compositor]] if self.compositor in AUTOSTART else [])
        for path, text in files:
            self.vm.write(f"/home/{user}/{path}", text)
        self.vm.root(f"chown -R {user}: /home/{user}")

    def command(self):
        return f"{ENVIRONMENT} {self.environment} {COMPOSITORS[self.compositor][0]}"

    def greeter(self, compositor="direct"):
        """The command of a login screen, which offers this desktop to everybody."""
        for user in USERS:
            self.configure(user)
        self.vm.write("/opt/e2e/sessions/e2e.desktop", f"""[Desktop Entry]
Name=Test desktop
Exec=/opt/e2e/session.sh
DesktopNames=e2e
""")
        self.vm.write("/opt/e2e/session.sh", f"""#!/bin/sh
exec {self.command()} > /tmp/{self.compositor}-$USER.log 2>&1
""", "755")
        # The user the tests connect as isn't one of them
        text = self.config.replace("[general]", '[general]\nhidden_users = ["arch"]')
        self.vm.write("/etc/greetlock/config.toml", '[greeter]\nsessions = ["/opt/e2e/sessions"]\n\n' + text)
        return f"{ENVIRONMENT} {GREETERS[compositor]} > /tmp/greeter.log 2>&1"

    def start(self, login=True):
        """Logs the user in at boot, without a password, or shows the login screen."""
        self.configure()
        greeter = self.greeter()
        log = f"/tmp/{self.compositor}-{self.user}.log"
        self.vm.write("/etc/greetd/config.toml", f"""
[terminal]
vt = 1
[default_session]
command = "{greeter}"
user = "greeter"
""" + (f"""[initial_session]
command = "{self.command()} > {log} 2>&1"
user = "{self.user}"
""" if login else ""))
        self.vm.root("systemctl stop greetd 'greetlock-greeter@*'; "
                     + "".join(f"loginctl kill-user -s KILL {user}; " for user in [*USERS, "greeter"])
                     + "rm -f /tmp/agent-*.sock /tmp/*.log /run/greetd.run; chvt 1", check=False)
        self.vm.root("systemctl start greetd")
        if login:
            self.wait_for_agent()
            self.wait_for_desktop()
        else:
            self.wait_for_color(BACKGROUND)

    def wait_for_agent(self, user=None):
        self.vm.wait_for(f"test -S /tmp/agent-{user or self.user}.sock", 30)

    def run(self, command, check=True, timeout=30, user=None):
        """In the session. Returns what it printed."""
        request = json.dumps({"command": command, "timeout": timeout})
        client = ("import socket,sys; s=socket.socket(socket.AF_UNIX); s.connect(sys.argv[1]); "
                  "s.sendall(sys.stdin.read().encode()+b'\\n'); print(s.makefile().read())")
        user = user or self.user
        answer = self.vm.root(f"python3 -I -c {shlex.quote(client)} /tmp/agent-{user}.sock", input=request,
                              timeout=timeout + 10)
        code, out, err = json.loads(answer)
        if check and code != 0:
            raise Failed(f"`{command}` exited with {code}: {out}{err}")
        return (out + err).strip()

    # The lock screen

    def lock(self, command="greetlock"):
        self.run(command)
        self.assert_locked()

    def assert_locked(self, user=None):
        """Not one pixel of the desktop, not even mixed with something else."""
        screen = self.vm.screen()
        for name in [user] if user else USERS:
            seen = screen.count(COLORS[name], 40)
            if seen:
                self.vm.png(self.vm.dir / "failed.png")
                raise Failed(f"{seen} pixels of the desktop of {name} are visible, see {self.vm.dir}/failed.png")

    def output(self, name):
        """What the compositor draws for one of several outputs."""
        self.run(f"grim -t ppm -o {name} /tmp/{name}.ppm")
        path = self.vm.dir / f"{name}.ppm"
        self.vm.get(f"/tmp/{name}.ppm", path)
        return Screen(path)

    def enter(self, text):
        self.vm.type(text)
        self.vm.press("ret")

    def wait_for_failure(self):
        self.wait(lambda screen: screen.count(FAILED) > 100, 10, "no failure is shown")
        self.assert_locked()

    def unlock(self, user=None):
        user = user or self.user
        self.enter(f"{user}-pass")
        self.wait_for_desktop(user)

    def wait_for_desktop(self, user=None):
        self.wait_for_color(COLORS[user or self.user])

    def processes(self, name="greetlock"):
        """The processes of a user's greetlock: [supervisor, lock screen, PAM]"""
        return [int(pid) for pid in self.vm.root(f"pgrep -u {self.user} -x {name}", check=False).split()]

    @contextlib.contextmanager
    def relocked(self):
        """Waits until another lock screen has the keyboard: it looks like the one before, but what is typed too early is
        lost."""
        locked = "$(journalctl -b -t greetlock -o cat | grep -c ' locked$')"
        before = int(self.vm.root(f"echo {locked}"))
        yield
        self.vm.wait_for(f"test {locked} -gt {before}", 15)

    def crash(self, signal="KILL"):
        with self.relocked():
            self.vm.root(f"kill -{signal} {self.processes()[1]}")

    # The screen

    def wait_for_color(self, color, share=0.5, seconds=20):
        self.wait(lambda screen: screen.count(color) > share * screen.width * screen.height, seconds,
                  f"the screen didn't become {color}")

    def wait(self, condition, seconds, otherwise):
        deadline = time.monotonic() + seconds
        while not condition(self.vm.screen()):
            if time.monotonic() > deadline:
                self.vm.png(self.vm.dir / "failed.png")
                raise Failed(f"{otherwise}, see {self.vm.dir}/failed.png")
            time.sleep(0.03)


__all__ = ["SCALE", "BACKGROUND", "COLORS", "COMPOSITORS", "FAILED", "GREETERS", "MAGENTA", "ROOT", "Reader", "USERS", "VM", "Desktop", "Failed", "install", "install_module"]

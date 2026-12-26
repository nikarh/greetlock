"""A desktop in a VM: greetd starts a compositor for a user, with a magenta background that no lock screen may let
through, and the agent that runs commands in the session."""

import json
import shlex
import time
from pathlib import Path

from vm import USERS, VM, Failed

HERE = Path(__file__).parent
ROOT = HERE.parent
MAGENTA = (255, 0, 255)

ENVIRONMENT = "env WLR_RENDERER_ALLOW_SOFTWARE=1 LIBGL_ALWAYS_SOFTWARE=1 RUST_LOG=debug"
START = "/opt/e2e/start.sh"
START_SCRIPT = """#!/bin/sh
python3 -I /opt/e2e/agent.py &
exec swaybg -c '#ff00ff'
"""

# For each: the command, where its config goes, and the config. Super+L locks, as people would have it
COMPOSITORS = {
    "sway": ("sway", ".config/sway/config", f"""
default_border none
bindsym Mod4+l exec greetlock
exec {START}
"""),
    "hyprland": ("Hyprland", ".config/hypr/hyprland.conf", f"""
misc {{
    disable_hyprland_logo = true
    disable_splash_rendering = true
    allow_session_lock_restore = true
}}
ecosystem {{
    no_update_news = true
    no_donation_nag = true
}}
animations {{
    enabled = false
}}
bind = SUPER, L, exec, greetlock
exec-once = {START}
"""),
    "niri": ("niri --session", ".config/niri/config.kdl", f"""
hotkey-overlay {{ skip-at-startup; }}
binds {{ Mod+L {{ spawn "greetlock"; }} }}
spawn-at-startup "{START}"
"""),
    "labwc": ("labwc", ".config/labwc/rc.xml", """<?xml version="1.0"?>
<labwc_config><keyboard><keybind key="W-l"><action name="Execute" command="greetlock"/></keybind></keyboard></labwc_config>
"""),
}
AUTOSTART = {"labwc": (".config/labwc/autostart", f"{START} &\n")}


def install(vm, binary):
    """greetlock as its package would install it."""
    vm.put(binary, "/usr/bin/greetlock")
    for name, path in {
        "greetlock.pam": "/etc/pam.d/greetlock",
        "greetlock-greeter@.service": "/usr/lib/systemd/system/greetlock-greeter@.service",
        "greetlock.rules": "/usr/share/polkit-1/rules.d/50-greetlock.rules",
        "greetlock.tmpfiles": "/usr/lib/tmpfiles.d/greetlock.conf",
        "greetlock-standby.service": "/usr/lib/systemd/user/greetlock-standby.service",
        "config.toml": "/etc/greetlock/config.toml",
    }.items():
        vm.put(ROOT / "dist" / name, path, "644")
    vm.put(HERE / "agent.py", "/opt/e2e/agent.py", "644")
    vm.write(START, START_SCRIPT, "755")
    vm.root("systemd-tmpfiles --create greetlock.conf; systemctl daemon-reload; systemctl restart polkit")


class Desktop:
    def __init__(self, vm, compositor, user="alice"):
        self.vm, self.compositor, self.user = vm, compositor, user

    def configure(self, user=None):
        user = user or self.user
        _, path, config = COMPOSITORS[self.compositor]
        files = [(path, config)] + ([AUTOSTART[self.compositor]] if self.compositor in AUTOSTART else [])
        for path, text in files:
            self.vm.write(f"/home/{user}/{path}", text)
        self.vm.root(f"chown -R {user}: /home/{user}")

    def command(self):
        return f"{ENVIRONMENT} {COMPOSITORS[self.compositor][0]}"

    def start(self):
        """Logs the user in at boot, without a password."""
        self.configure()
        log = f"/tmp/{self.compositor}-{self.user}.log"
        self.vm.write("/etc/greetd/config.toml", f"""
[terminal]
vt = 1
[default_session]
command = "sleep infinity"
user = "greeter"
[initial_session]
command = "{self.command()} > {log} 2>&1"
user = "{self.user}"
""")
        self.vm.root("rm -f /run/greetd.run; systemctl restart greetd")
        self.wait_for_agent()
        self.wait_for_color(MAGENTA)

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
            time.sleep(0.1)


__all__ = ["COMPOSITORS", "MAGENTA", "ROOT", "USERS", "VM", "Desktop", "Failed", "install"]

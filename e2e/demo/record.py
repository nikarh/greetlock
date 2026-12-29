"""Films the scenes of the README in the virtual machines of the end-to-end tests: real programs, real passwords, the
screen as the graphics card shows it.

    python3 -B e2e/demo/record.py [lock] [switch] [boot] [stills] [themes]

What it filmed goes to ~/.cache/greetlock-e2e/demo, and compose.py makes the animations of it. Environment:
GREETLOCK_TARGET (default: target/release)
"""

import json
import os
import shutil
import subprocess
import sys
import threading
import time
import zlib
from pathlib import Path
from queue import Queue

HERE = Path(__file__).parent
sys.path.insert(0, str(HERE.parent))

import boot  # noqa: E402
import desktop  # noqa: E402
from vm import KEYS, SHIFTED, STATE, VM, Failed, Screen  # noqa: E402

WORK = STATE / "demo"
FILMING = Path("/dev/shm") / f"greetlock-demo-{os.getpid()}"
# The lowest hill of each wallpaper of art.py: the desktop of that user is there
HILLS = {"alice": (0x1B, 0x18, 0x2F), "bob": (0x12, 0x28, 0x2A), "carol": (0x2F, 0x18, 0x22)}
# With a virtio-gpu, or several threads, the software renderer of Mesa crashes as the fork draws the inherited picture
CARDS = ("bochs-display",)
# Where things are in both themes, in parts of the screen
PICTURE = (0.5, 0.75)
FACES = [(0.392, 0.75), (0.5, 0.75), (0.608, 0.75)]

# A sway that fades from the picture of the login screen to the desktop. The one of the distribution starts with a black
# picture of its own. The README says so
FORK = """
grep -q nikarh /etc/pacman.conf || {
    printf '[nikarh]\\nServer = https://github.com/nikarh/arch-repo/releases/download/repo-$arch\\n' >> /etc/pacman.conf
    curl -fsSL https://raw.githubusercontent.com/nikarh/arch-repo/main/repo-signing.pub.asc | pacman-key --add -
    pacman-key --lsign-key BA62FFDA500B760F
}
pacman -Sy
pacman -Rdd --noconfirm sway
pacman -S --noconfirm sway-nikarh-git
"""
SWAY = """
inherited_frame_fade 600
inherited_frame_timeout 2000
default_border normal 0
default_floating_border normal 0
font pango:Inter Medium 10
title_align center
titlebar_padding 12 7
client.focused #1e1f29 #1e1f29 #a9adc1 #1e1f29 #1e1f29
client.unfocused #1e1f29 #1e1f29 #6f748c #1e1f29 #1e1f29
for_window [app_id="foot"] floating enable, resize set 760 440, move position 90 130
bindsym Mod4+l exec greetlock
seat * hide_cursor 3000
seat seat0 cursor set 1279 799
bar {
    position top
    font pango:Inter Medium 10
    tray_output none
    status_command while date +'%a %-d %b   %H:%M  '; do sleep 5; done
    colors {
        background #16161f
        statusline #c9ccda
        focused_workspace #2f2f42 #2f2f42 #f2f3f7
    }
}
exec /opt/demo/start.sh
"""
START = """#!/bin/sh
python3 -I /opt/e2e/agent.py &
swaybg -i /opt/demo/wallpaper-$USER.png &
exec foot
"""
FOOT = """
font=JetBrains Mono:size=11
pad=20x16
[colors-dark]
background=1e1f29
foreground=f2f3f7
regular2=8fd6a3
regular4=bd93f9
regular6=8be9fd
"""
NOTES = {
    "alice": ("tea-party.md", "Tea party\n\n  [x] invite the Hatter\n  [x] invite the March Hare\n  [ ] six more cups\n"
                              "  [ ] find out why a raven is like a writing desk\n"),
    "bob": ("site.md", "Building site\n\n  [x] foundation\n  [x] walls\n  [ ] can we fix it?\n  [ ] yes, we can\n"),
    "carol": ("flights.md", "Flights\n\n  [x] check the engines\n  [ ] higher, further, faster\n"),
}
BASHRC = r"""PS1='\[\e[32m\]\u\[\e[0m\] \[\e[34m\]\w\[\e[0m\] $ '
PROMPT_COMMAND='printf "\e]0;%s\a" "$USER: notes"'
cd ~/notes
"""


class Film:
    """Every picture of the screen that differs from the one before, and what was done at which time."""

    def __init__(self, vm, name):
        self.vm, self.folder = vm, WORK / name
        shutil.rmtree(self.folder, ignore_errors=True)
        self.folder.mkdir(parents=True)
        self.times, self.events, self.last = [], [], None
        self.pointer = (0.62, 0.42)
        self.started = time.monotonic()
        # Packed on the side, the raw pictures would be gigabytes
        self.queue = Queue()
        self.packer = threading.Thread(target=self.pack)
        self.packer.start()

    def pack(self):
        while (item := self.queue.get()) is not None:
            number, data = item
            (self.folder / f"{number:05}.ppm.z").write_bytes(zlib.compress(data, 1))

    def shoot(self):
        """At most 50 a second: the animations have 25."""
        begun = time.monotonic()
        path = FILMING / "film.ppm"
        self.vm.command("screendump", filename=str(path))
        at, data = time.monotonic() - self.started, path.read_bytes()
        # Not left out: somebody at the display would see it, too
        if not data.startswith(b"P6\n1280 800\n"):
            raise Failed(f"another size after {at:.2f} s: {data[:15]}")
        if data != self.last:
            self.queue.put((len(self.times), data))
            self.times.append(at)
            self.last = data
        time.sleep(max(0.02 - (time.monotonic() - begun), 0))
        return Screen(path)

    def during(self, seconds):
        end = time.monotonic() + seconds
        while time.monotonic() < end:
            self.shoot()

    def until(self, condition, seconds, what):
        end = time.monotonic() + seconds
        while not condition(self.shoot()):
            if time.monotonic() > end:
                self.vm.png(self.folder / "failed.png")
                raise Failed(f"{what} didn't come, see {self.folder}/failed.png")

    def event(self, what, text=""):
        self.events.append({"t": time.monotonic() - self.started, "what": what, "text": text})

    def says(self, text, badge=""):
        self.event("caption", f"{badge}|{text}")

    def does(self, text):
        self.event("command", text)

    def press(self, *keys, wait=0.1):
        self.vm.command("send-key", keys=[{"type": "qcode", "data": k} for k in keys], **{"hold-time": 30})
        self.during(wait)

    def type(self, text):
        for c in text:
            shift = c.isupper() or c in SHIFTED
            c = SHIFTED.get(c, c.lower())
            self.press(*(["shift"] if shift else []), KEYS.get(c, c))

    def move(self, to, seconds=0.6):
        """The pointer, as a hand would: it starts and stops slowly."""
        start, begun = self.pointer, time.monotonic()
        while (part := (time.monotonic() - begun) / seconds) < 1:
            part = part * part * (3 - 2 * part)
            self.point(*(a + (b - a) * part for a, b in zip(start, to)))
            self.shoot()
        self.point(*to)
        self.pointer = to

    def point(self, x, y):
        self.vm.command("input-send-event", events=[
            {"type": "abs", "data": {"axis": axis, "value": int(v * 0x7FFF)}} for axis, v in (("x", x), ("y", y))])

    def click(self, to, what, seconds=0.6):
        self.move(to, seconds)
        self.during(0.15)
        self.does(f"click: {what}")
        for down in (True, False):
            self.vm.command("input-send-event", events=[{"type": "btn", "data": {"button": "left", "down": down}}])
            self.during(0.06)

    def save(self):
        self.queue.put(None)
        self.packer.join()
        end = time.monotonic() - self.started
        (self.folder / "film.json").write_text(json.dumps({"times": self.times, "events": self.events, "end": end}))
        print(f"{self.folder.name}: {len(self.times)} pictures in {end:.1f} s", flush=True)

    def __enter__(self):
        return self

    def __exit__(self, *_):
        self.save()


def dress(vm):
    """Fonts, wallpapers, pictures and windows, so that it looks like somebody's computer."""
    vm.root(f"set -e; exec > /tmp/fork.log 2>&1; {FORK}", timeout=300)
    vm.root("pacman -Sy --noconfirm --needed inter-font otf-montserrat ttf-cormorant ttf-jetbrains-mono > /dev/null 2>&1 && fc-cache", timeout=300)
    art = FILMING
    subprocess.run([sys.executable, HERE / "art.py", art], check=True)
    vm.put(HERE.parent / "agent.py", "/opt/e2e/agent.py", "644")
    vm.write("/opt/demo/start.sh", START, "755")
    vm.write("/opt/demo/session.sh", f"#!/bin/sh\ncd\nexec {desktop.ENVIRONMENT} LP_NUM_THREADS=0 WLR_NO_HARDWARE_CURSORS=1 sway > /tmp/sway-$USER.log 2>&1\n", "755")
    vm.write("/opt/demo/sessions/sway.desktop", "[Desktop Entry]\nName=Sway\nExec=/opt/demo/session.sh\nDesktopNames=sway\n")
    for name, (file, text) in NOTES.items():
        vm.put(art / f"wallpaper-{name}.png", f"/opt/demo/wallpaper-{name}.png", "644")
        vm.put(art / f"face-{name}.png", f"/var/lib/AccountsService/icons/{name}", "644")
        home = f"/home/{name}"
        vm.write(f"{home}/.config/sway/config", SWAY)
        vm.write(f"{home}/.config/foot/foot.ini", FOOT)
        vm.write(f"{home}/.bashrc", BASHRC + f"cat {file}; echo\n")
        vm.write(f"{home}/notes/{file}", text)
        vm.root(f"chown -R {name}: {home}")


def config(theme):
    # "arch" is the user the tests connect as
    text = desktop.config(theme).replace("[general]", '[general]\nhidden_users = ["arch"]', 1)
    return '[greeter]\nsessions = ["/opt/demo/sessions"]\n\n' + text


def start(vm, user=None):
    """The desktop of a user, or without one the login screen."""
    session = f'[initial_session]\ncommand = "/opt/demo/session.sh"\nuser = "{user}"\n' if user else ""
    vm.write("/etc/greetd/config.toml", f"""
[terminal]
vt = 1
[default_session]
command = "{desktop.ENVIRONMENT} greetlock greeter > /tmp/greeter.log 2>&1"
user = "greeter"
{session}""")
    users = "".join(f"loginctl kill-user -s KILL {name}; " for name in [*HILLS, "greeter"])
    vm.root(f"systemctl stop greetd 'greetlock-greeter@*'; {users} rm -f /tmp/agent-*.sock /run/greetd.run; chvt 1",
            check=False)
    vm.root("systemctl start greetd")


def is_desktop(user):
    return lambda screen: screen.at(0.3, 0.99) == HILLS[user] and screen.at(0.3, 0.4) == (0x1E, 0x1F, 0x29)


def is_row(screen):
    """Bob's yellow helmet is in the middle, and the lilac of Carol's picture next to him."""
    (r, g, b), (r2, _, b2) = screen.at(0.5, 0.7375), screen.at(0.5875, 0.765)
    return r > 220 and g > 200 and b < 120 and r2 > 150 and b2 > 200


def is_field(screen):
    return all(sum(screen.at(a, 0.89)) > 1.15 * sum(screen.at(b, 0.89)) for a, b in [(0.42, 0.40), (0.57, 0.60)])


def machine(name):
    return VM(f"demo-{name}", cpus=4, cards=CARDS)


def desktop_of_alice(vm, theme="aurora"):
    desktop.install(vm, boot.TARGET / "greetlock")
    dress(vm)
    vm.write("/etc/greetlock/config.toml", config(theme))
    start(vm, "alice")
    vm.wait_for("test -S /tmp/agent-alice.sock", 30)
    # As the README recommends it
    desktop.Desktop(vm, "sway").run("systemctl --user import-environment WAYLAND_DISPLAY; "
                                    "systemctl --user start greetlock-standby")
    time.sleep(4)


def lock(vm):
    desktop_of_alice(vm)
    with Film(vm, "lock") as film:
        film.during(0.8)
        film.does("Super+L")
        film.says("The screen locks")
        film.press("meta_l", "l")
        film.during(2)
        film.says("The first key already counts")
        film.does('type: "wrong", Enter')
        film.type("wrong")
        film.press("ret")
        film.until(lambda screen: says_why(screen), 8, "the reason")
        film.says("A wrong password")
        film.during(1.8)
        film.says("And the right one")
        film.does("type: the password, Enter")
        film.type("alice-pass")
        film.press("ret")
        film.until(is_desktop("alice"), 8, "the desktop")
        film.during(0.6)


def says_why(screen):
    places = ((x / 200, y / 100) for x in range(70, 130) for y in (92.8, 93.2, 93.6, 94, 94.4))
    return sum(sum(screen.at(x, y)) > 500 for x, y in places) > 5


def switch(vm):
    desktop_of_alice(vm)
    with Film(vm, "switch") as film:
        film.during(0.4)
        film.does("Super+L")
        film.says("Alice locks the screen")
        film.press("meta_l", "l")
        film.during(1.3)
        film.says("Her picture shows everybody")
        film.click(PICTURE, "Alice's picture", 0.7)
        film.until(is_row, 5, "the row")
        film.during(0.9)
        film.says("Bob goes to a login screen, Alice stays locked")
        film.click(FACES[1], "Bob", 0.5)
        film.until(lambda screen: not is_row(screen), 5, "the switch")
        film.until(is_field, 20, "the field for Bob")
        film.during(0.6)
        film.does("type: Bob's password, Enter")
        film.type("bob-pass")
        film.press("ret")
        film.until(is_desktop("bob"), 15, "the desktop of Bob")
        film.says("His own desktop. Hers is still running")
        film.during(1.2)


def film_boot():
    with VM("demo-boot", start=boot.installed((("disks", 1), ("cpus", 4), ("cards", CARDS)))) as vm:
        # The splash is there already
        desktop.install(vm, boot.TARGET / "greetlock")
        dress(vm)
        vm.write("/etc/greetlock/config.toml", config("aurora"))
        start(vm)
        boot.encrypt(vm, [boot.PASSWORD])
        boot.build_image(vm)
        screens = boot.Film(vm)
        # The first ones are how the splash knows how long it takes
        for _ in range(2):
            screens.restart()
            screens.question(is_field)
            time.sleep(1.5)  # the driver of the keyboard can come after the question
            vm.type(boot.PASSWORD)
            vm.press("ret")
            vm.wait_for("pgrep -u greeter greetlock", 60)
            time.sleep(4)
        screens.restart()
        screens.question(is_field)
        with Film(vm, "boot") as film:
            film.says("The boot asks for the disk", "splash")
            film.during(1.6)
            film.does("type: the passphrase, Enter")
            film.type(boot.PASSWORD)
            film.press("ret")
            film.until(lambda screen: not is_field(screen), 10, "the bar")
            film.says("How long it still takes, from the last boots", "splash")
            film.until(is_row, 40, "the login screen")
            film.says("The same picture becomes the login screen", "login")
            film.during(1.6)
            film.click(FACES[0], "Alice", 0.8)
            film.until(is_field, 5, "the field for Alice")
            film.during(0.4)
            film.does("type: the password, Enter")
            film.type("alice-pass")
            film.press("ret")
            film.until(is_desktop("alice"), 20, "the desktop")
            film.says("And her desktop")
            film.during(0.6)


def stills(vm):
    out = WORK / "stills"
    shutil.rmtree(out, ignore_errors=True)
    out.mkdir(parents=True, exist_ok=True)
    desktop_of_alice(vm)
    vm.write("/etc/greetlock/config.toml", config("aurora"))
    # As a machine with the boot splash has it
    vm.root("greetlock splash-image /root/image")
    start(vm)
    time.sleep(4)
    vm.png(out / "login.png")
    names = {"dan": "Dan", "erin": "Erin", "frank": "Frank", "grace": "Grace", "heidi": "Heidi", "ivan": "Ivan",
             "judy": "Judy", "mallory": "Mallory", "niaj": "Niaj", "olivia": "Olivia", "peggy": "Peggy"}
    vm.write("/etc/greetlock/config.toml", config("dusk"))
    vm.root("; ".join(f"useradd -m -c {full} {name}" for name, full in names.items()))
    start(vm)
    time.sleep(4)
    vm.scroll(7)
    time.sleep(1.5)
    vm.png(out / "users.png")


def themes(vm):
    """Each of them that moves on the lock screen, long enough for LOOP and BLEND of compose.py."""
    shutil.rmtree(WORK / "themes", ignore_errors=True)
    desktop_of_alice(vm)
    alice = desktop.Desktop(vm, "sway")
    for theme in sorted(path.stem for path in (desktop.ROOT / "dist/themes").glob("*.toml")):
        if theme == "dusk":
            continue
        vm.write("/etc/greetlock/config.toml", config(theme))
        alice.run("systemctl --user restart greetlock-standby")
        time.sleep(2)
        vm.press("meta_l", "l")
        time.sleep(2)
        vm.type("alice")
        time.sleep(1.5)
        # The clock stays the same
        second = int(vm.root("date +%-S"))
        time.sleep(61 - second if second > 50 else 0)
        with Film(vm, f"themes/{theme}") as film:
            film.during(6.5)
        vm.type("-pass")
        vm.press("ret")
        alice.wait(is_desktop("alice"), 15, "the desktop")


def main(wanted):
    FILMING.mkdir()
    try:
        for name, scene in {"lock": lock, "switch": switch, "stills": stills, "themes": themes}.items():
            if not wanted or name in wanted:
                with machine(name) as vm:
                    scene(vm)
        if not wanted or "boot" in wanted:
            film_boot()
    finally:
        shutil.rmtree(FILMING)


if __name__ == "__main__":
    main(sys.argv[1:])

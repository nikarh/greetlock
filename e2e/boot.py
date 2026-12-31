"""The boot splash: every test restarts a virtual machine of its own and looks at its screen from outside.

    python3 -B e2e/boot.py            all of them, several at once
    python3 -B e2e/boot.py wrong tpm  those with this in their name

The films, small pictures of everything that was on the screen, are in ~/.cache/greetlock-e2e/films. Environment:
GREETLOCK_TARGET (default: target/release), GREETLOCK_JOBS (default: what this machine has room for),
GREETLOCK_PART (1/2 for one half of them).
"""

import concurrent.futures
import contextlib
import os
import shlex
import shutil
import subprocess
import sys
import time
import tomllib
import traceback
from pathlib import Path

from desktop import SCALE, config
from vm import STATE, VM, Failed, Once, arrived, field, jobs, log, millimeters, share

ROOT = Path(__file__).parent.parent
TARGET = Path(os.environ.get("GREETLOCK_TARGET", ROOT / "target/release"))
FILMS = STATE / "films"
PASSWORD = "kfhwqpzmtb"
PIN = "4711"
# How many seconds the long ones take. Only for sharing them out: a wrong one costs time, nothing else
SECONDS = {
    "after_wrong_pins_the_passphrase": 72,
    "a_pin_of_the_tpm": 63,
    "the_bar_knows_the_last_boot": 42,
    "only_pictures_are_copied_and_only_for_root": 4,
    "somebody_else_has_the_address": 4,
    "a_shader_has_a_still_picture": 17,
    "a_crowd_does_not_hold_up_the_login_screen": 4,
    "the_log_is_only_the_systems": 4,
    "a_shown_passphrase_is_forgotten": 9,
    "the_plymouth_command": 5,
    "only_roots_questions_are_shown": 5,
}
OTHERS = 25
CMDLINE = "quiet console=ttyS0,115200 console=tty0"


def install(vm):
    """greetlock-splash as its package would install it."""
    vm.put(TARGET / "greetlock", "/usr/bin/greetlock")
    vm.put(TARGET / "greetlock-splash", "/usr/bin/greetlock-splash")
    for file in (ROOT / "dist/splash").rglob("*"):
        if file.is_file():
            vm.put(file, f"/opt/e2e/splash/{file.relative_to(ROOT / 'dist/splash')}")
    vm.root("/opt/e2e/splash/install.sh")
    vm.write("/etc/greetlock/config.toml", config())
    vm.root(f"sed -i 's/console=tty0 console=ttyS0,115200/{CMDLINE}/' /boot/grub/grub.cfg")
    vm.write("/usr/lib/initcpio/install/e2e", """build() {
  local file
  for file in /opt/e2e/initrd/*; do
    [[ -e $file ]] || continue
    add_file "$file" "/usr/lib/systemd/system/${file##*/}"
    add_symlink "/usr/lib/systemd/system/initrd.target.wants/${file##*/}" "../${file##*/}"
  done
}
""")
    vm.root("sed -i 's/^HOOKS=.*/HOOKS=(base systemd autodetect modconf kms keyboard sd-vconsole block sd-encrypt "
            "filesystems fsck greetlock-splash e2e)/' /etc/mkinitcpio.conf; echo KEYMAP=us > /etc/vconsole.conf")


def unit(vm, name, text, initrd=False):
    """A unit of a test, in the real system or in the initramfs. Both start all that are there."""
    vm.write(f"/{'opt/e2e/initrd' if initrd else 'etc/systemd/system'}/{name}", text)


def encrypt(vm, passwords):
    """One disk for each password, that the machine opens when it starts."""
    lines = []
    for index, password in enumerate(passwords):
        disk = f"/dev/disk/by-id/virtio-disk{index}"
        vm.root(f"cryptsetup luksFormat -q --pbkdf pbkdf2 --pbkdf-force-iterations 1000 {disk} -", input=password)
        lines.append(f"secret{index} {disk} none x-initrd.attach\n")
    vm.write("/etc/crypttab", "".join(lines), "600")


def build_image(vm):
    output = vm.root("mkinitcpio -p linux 2>&1", timeout=120)
    if "ERROR" in output:
        raise Failed(output)


def greeter(vm, compositor="direct"):
    """The login screen of greetlock, started by greetd."""
    import desktop

    for name in ["sway.conf", "hyprland.lua", "labwc/rc.xml", "labwc/autostart"]:
        vm.put(ROOT / "dist/greeter" / name, f"/usr/share/greetlock/greeter/{name}", "644")
    vm.write("/etc/greetd/config.toml", f"""
[terminal]
vt = 1
[default_session]
command = "{desktop.ENVIRONMENT} {desktop.GREETERS[compositor]} > /tmp/greeter.log 2>&1"
user = "greeter"
""")
    vm.put(ROOT / "dist/greetlock.pam", "/etc/pam.d/greetlock", "644")
    vm.put(ROOT / "dist/greetlock.tmpfiles", "/usr/lib/tmpfiles.d/greetlock.conf", "644")
    vm.root("systemctl enable greetd; systemctl set-default graphical.target")


BACKGROUND, FIELD_FAILED = (0x1E, 0x1F, 0x29), (0xFF, 0x55, 0x55)
DONE, CLOCK = (0xBD, 0x93, 0xF9), (0xF8, 0xF8, 0xF2)


def is_splash(screen):
    """The background of plain.toml."""
    return (screen.width, screen.height) == (1280, 800) and screen.at(0.02, 0.5) == BACKGROUND


def asks(screen):
    """The field is there, and not the bar, which is thinner and in its middle."""
    return is_splash(screen) and screen.at(420, 640) != BACKGROUND


def says_wrong(screen):
    return asks(screen) and screen.count(FIELD_FAILED) > 500


def asks_for_passphrase(screen):
    """The only text that is this long: there is some of it in the left part of the field."""
    return asks(screen) and any(min(screen.at(x, y)) > 0x90 for x in range(425, 500) for y in range(650, 680))


def is_checking(screen):
    """The border of the field has the color of the bar, which isn't there then."""
    return asks(screen) and screen.count(DONE, 8) > 300


def bar(screen):
    """How many pixels of the bar are done, or None."""
    row = [screen.at(x, 661) for x in range(390, 890)]
    if not is_splash(screen) or asks(screen) or row[250] == BACKGROUND:
        return None
    return sum(color == DONE for color in row)


def writes(screen, y):
    """There is a line of text at this height, in the middle."""
    return any(screen.at(x, int(y * screen.height) + line) != BACKGROUND for x in range(560, 720) for line in range(12))


def dots(screen):
    """How many typed characters are in the field: what is bright and at least as wide as no letter is. Also in the field
    of a panel on its side, where nothing else is that bright on the other line."""
    lines = [[screen.at(x, 663) for x in range(400, 880)], [screen.at(1084, y) for y in range(160, 640)]]
    runs = "".join("#" if min(color) > 0xC0 else " " for line in lines for color in [*line, BACKGROUND]).split()
    return sum(len(run) >= 12 for run in runs)


def is_login(screen):
    """The login screen has a session in the corner below on the left, which the splash doesn't have."""
    corner = {screen.at(x, y) for x in range(20, 120) for y in range(745, 785)}
    return asks(screen) and len(corner) > 3


def is_console(screen):
    """Something is written on black."""
    text = screen.count((0xAA, 0xAA, 0xAA)) + screen.count((0xFF, 0xFF, 0xFF))
    return screen.at(0.98, 0.98) == (0, 0, 0) and text > 200 and screen.count((0, 0, 0)) > 0.8 * len(screen.pixels) / 3


def is_black(screen):
    """Also QEMU's "Display output is not active", which it shows when the graphics card is off."""
    return screen.count((0, 0, 0)) > 0.97 * screen.width * screen.height


def is_desktop(screen):
    return screen.count((0xFF, 0, 0xFF)) > 0.5 * screen.width * screen.height


class Film:
    """Every picture of the screen that differs from the one before, with its time."""

    def __init__(self, vm):
        self.vm, self.pictures, self.started = vm, [], time.monotonic()
        self.asked_before = 0

    def shoot(self):
        # Each picture stops the machine for a moment, and with one after the other the boot loader takes three times as
        # long. Until the kernel is there, the screen is black or in a text mode, and what follows is soon enough
        if self.pictures and (self.pictures[-1][1].height <= 480 or is_black(self.pictures[-1][1])):
            time.sleep(0.05)
        # While the graphics card starts over there is none
        with contextlib.suppress(Failed, FileNotFoundError, AssertionError, ValueError):
            screen = self.vm.screen("film")
            if not self.pictures or screen.pixels != self.pictures[-1][1].pixels:
                self.pictures.append((time.monotonic() - self.started, screen))
        return self.pictures[-1][1]

    def until(self, condition, seconds, what):
        """`seconds` is ample here. GitHub's runners need three times as long, GRUB alone 13 s."""
        seconds *= 3
        deadline = time.monotonic() + seconds
        while not condition(self.shoot()):
            if time.monotonic() > deadline:
                raise Failed(f"{what} didn't come within {seconds} s")
        return self.pictures[-1][1]

    def during(self, seconds):
        deadline = time.monotonic() + seconds
        while time.monotonic() < deadline:
            self.shoot()

    def restart(self):
        """Films from the moment on that the old system is gone."""
        self.asked_before = self.asked()
        self.vm.events.clear()
        self.vm.root("systemctl reboot", check=False)
        self.until(lambda _: "RESET" in self.vm.events, 40, "the restart")
        self.pictures.clear()
        self.started = time.monotonic()

    def asked(self):
        """How often systemd asked on the serial console."""
        return (self.vm.dir / "console.log").read_bytes().count(b"Please enter")

    def question(self, shows=asks):
        """After a restart. The boot loader and the kernel may take their time, GitHub's runners need more than a minute
        for them on a bad day. The console doesn't ask meanwhile."""
        self.until(shows, 110, "the question in the splash")
        log(f"{self.vm.name}: the question was on the screen {time.monotonic() - self.started:.1f} s after the restart")

    def still(self):
        """Waits until nothing moves."""
        before = self.shoot()
        while (now := self.shoot()) is not before:
            before = now
            time.sleep(0.1)
        return now

    def enter(self, text):
        self.begin(text)
        self.vm.press("ret")

    def begin(self, text, dots=dots):
        """Into an empty field. Every key has to be there as a dot."""
        # The question can be there before the driver of the keyboard, and then the first keys go nowhere
        for _ in range(5):
            self.vm.type(text[0])
            with contextlib.suppress(Failed):
                self.until(dots, 2, "the first key")
                break
            log(f"{self.vm.name}: the first key didn't show, typed it again")
        self.vm.type(text[1:])
        self.until(lambda screen: dots(screen) == len(text), 5, f"a dot for each of {len(text)} keys")

    def after(self, condition):
        """The pictures from the first one on for which this is true."""
        for index, (_, screen) in enumerate(self.pictures):
            if condition(screen):
                return [screen for _, screen in self.pictures[index:]]
        return []

    def acts(self):
        """What was on the screen, one after the other: ["desktop", "splash", "black"]."""
        kinds = {"login": is_login, "splash": is_splash, "desktop": is_desktop, "black": is_black}
        found = []
        for _, screen in self.pictures:
            kind = next((name for name, matches in kinds.items() if matches(screen)), "other")
            if found[-1:] != [kind]:
                found.append(kind)
        return found

    def sheet(self, path, columns=6):
        """All of them, small, in one picture to look at. Needs ImageMagick."""
        directory = self.vm.dir / "film"
        shutil.rmtree(directory, ignore_errors=True)
        directory.mkdir()
        arguments = []
        # Not every step of an animation
        chosen = [p for i, p in enumerate(self.pictures) if i in (0, len(self.pictures) - 1)
                  or p[0] - self.pictures[i - 1][0] > 0.15 or i % 4 == 0]
        for at, screen in chosen:
            file = directory / f"{at:08.2f}.ppm"
            file.write_bytes(b"P6\n%d %d\n255\n" % (screen.width, screen.height) + screen.pixels)
            arguments += ["-label", f"{at:.2f}", str(file)]
        montage = ["magick", "montage"] if shutil.which("magick") else ["montage"]
        # Only to look at: without it a test is as good
        if not shutil.which(montage[0]):
            return
        subprocess.run([*montage, *arguments, "-tile", f"{columns}x", "-geometry", "384x240+3+3", path], check=False)


TESTS = []


def test(**hardware):
    def add(function):
        # Two disks don't disturb who needs none, and so one machine is enough for most
        TESTS.append((function, {"disks": 2} | hardware))
        return function

    return add


@test()
def wrong_and_right_password(vm, film):
    encrypt(vm, [PASSWORD])
    build_image(vm)
    film.restart()
    film.question()
    film.enter("wrong")
    film.until(says_wrong, 15, "the failure")
    # The next key ends the message, and counts
    film.enter(PASSWORD)
    film.until(is_login, 30, "the login screen")
    seen = film.after(is_splash)
    assert not any(is_console(s) for s in seen), "the console showed"
    assert film.asked() == film.asked_before, "the console asked as well"
    vm.wait_for("test -b /dev/mapper/secret0")
    vm.wait_for("! pgrep -x greetlock-splas")
    assert "wrong" not in vm.root("journalctl -b -o cat -u greetlock-splash")


@test()
def nothing_flickers_until_the_login_screen(vm, film):
    """From the first picture on there is only the splash and then the login screen, and the card is set up once."""
    encrypt(vm, [PASSWORD])
    # What is done to the screen (DRM_UT_KMS and DRM_UT_ATOMIC)
    kernel_options(vm, "drm.debug=0x14 log_buf_len=32M")
    build_image(vm)
    film.restart()
    film.question()
    film.enter(PASSWORD)
    film.until(is_login, 30, "the login screen")
    film.during(2)
    seen = film.after(is_splash)
    assert all(is_splash(screen) for screen in seen), film.acts()
    kernel = vm.root("dmesg")
    assert kernel.count("enabling [CRTC") == 1, "the screen was set up again"
    assert "disabling [CRTC" not in kernel, "the screen was turned off"


@test()
def a_shader_has_a_still_picture(vm, film):
    """Drawn when the image is built, for the splash and for the login screen, which both draw without a GPU."""
    vm.write("/etc/greetlock/config.toml", config("aurora"))
    encrypt(vm, [PASSWORD])
    build_image(vm)
    stills = "/var/lib/greetlock-splash/stills"
    assert vm.root(f"stat -c %a:%U {stills} {stills}/*.png").split() == ["755:root", "644:root"]
    first = vm.root(f"stat -c %i:%Y {stills}/*.png")
    # It stays if nothing can draw, and what crashes there doesn't take the image with it
    vm.root("mv /dev/dri /dev/dri-away; greetlock splash-image /root/image; mv /dev/dri-away /dev/dri")
    assert vm.root(f"stat -c %i:%Y {stills}/*.png") == first, "it was drawn again"
    assert vm.root(f"cmp {stills}/*.png /root/image{stills}/*.png && echo same") == "same"
    # Not by the output, where any display can be plugged in
    assert vm.root("greetlock displays").startswith("RHT QEMU Monitor"), vm.root("greetlock displays")

    def places(screen):
        return [screen.at(x / 100, y / 100) for x in (3, 20, 97) for y in range(20, 85, 3)]

    def is_aurora(screen):
        """The lights are at the top on the right, where the colors of the theme are violet. The hills are darker."""
        light, hill = screen.at(0.98, 0.45), screen.at(0.75, 0.77)
        return light[1] > 1.3 * light[0] and light[1] > 2 * hill[1]

    film.restart()
    film.question(lambda s: is_aurora(s) and s.at(0.45, 0.89) != s.at(0.40, 0.89))
    vm.png(vm.dir / "aurora-splash.png")
    film.during(1)
    vm.type(PASSWORD)
    vm.press("ret")
    handed_over(vm)
    film.during(2)
    vm.png(vm.dir / "aurora-login.png")
    pictures = film.after(is_aurora)
    seen = {tuple(places(screen)) for screen in pictures}
    assert len(pictures) > 1 and len(seen) == 1, f"{len(seen)} backgrounds in {len(pictures)} pictures"


@test(cards=("virtio-gpu-pci", "virtio-gpu-pci,xres=1720,yres=720"))
def displays_of_other_shapes(vm, film):
    """Each shows what the shader draws for it. One picture is enough where the wider display only shows more."""
    def files(config_text):
        vm.write("/etc/greetlock/config.toml", config_text)
        vm.root("greetlock splash-image /root/image")
        index = tomllib.loads(vm.root("cat /var/lib/greetlock-splash/stills/index.toml"))
        assert sorted(index["seen"]) == [[1280, 800], [1720, 720]], index
        there = vm.root("ls /var/lib/greetlock-splash/stills/*.png").split()
        used = {still["file"] for still in index["still"]}
        assert {Path(path).name for path in there} == used, (there, index)
        return used

    # Its lights are at a part of the width
    assert len(files('[[background]]\nshader = "glow"\n')) == 2
    assert len(files(config("aurora"))) == 1
    encrypt(vm, [PASSWORD])
    build_image(vm)
    film.restart()
    film.question(lambda s: s.at(0.45, 0.89) != s.at(0.40, 0.89))
    film.during(1)
    first, second = film.still(), vm.screen("second", card=1)
    film.pictures.append((99, second))
    vm.png(vm.dir / "shapes-first.png")
    assert (second.width, second.height) == (1720, 720)
    assert_same(first, second, [(x, y) for x in range(40, 480, 20) for y in range(200, 500, 20)])


def assert_same(first, second, places):
    """Around the middle of 1720x720 is what 1280x800 shows, at the same part of the height."""
    def far(aside):
        both = [(first.at(x, y), second.at(860 + (x - 640) * 9 // 10 + aside, y * 9 // 10)) for x, y in places]
        return sum(max(abs(a - b) for a, b in zip(*pair)) for pair in both) / len(both)

    assert far(0) < 12 and far(0) < 0.6 * min(far(60), far(-60)), [far(aside) for aside in (-60, 0, 60)]


@test(cards=("virtio-gpu-pci", "virtio-gpu-pci,xres=1720,yres=720"))
def one_picture_for_all_displays(vm, film):
    """With sizes that are parts of the display everything is at the same place in the picture, also in a larger one."""
    text = config("aurora").removesuffix(SCALE)
    whole = "[general]\nsizes = \"screen\"\nzoom = 1.5"
    vm.write("/etc/greetlock/config.toml", text.replace("[general]", whole + '\nscene = "zoom"', 1))
    encrypt(vm, [PASSWORD])
    build_image(vm)
    film.restart()
    film.question(lambda s: s.at(0.45, 0.89) != s.at(0.40, 0.89))
    film.during(1)
    first, second = film.still(), vm.screen("second", card=1)
    film.pictures.append((99, second))
    # The background, and the row with the field
    assert_same(first, second, [(x, y) for x in range(40, 480, 20) for y in range(200, 500, 20)])
    assert_same(first, second, [(x, y) for x in range(300, 980, 10) for y in range(640, 760, 8)])


@test()
def the_theme_dusk(vm, film):
    """Its background is the same from the splash to the login screen, pixel by pixel."""
    vm.write("/etc/greetlock/config.toml", config("dusk"))
    encrypt(vm, [PASSWORD])
    build_image(vm)

    def background(screen):
        return [screen.at(x / 100, y / 100) for x in (2, 20, 98) for y in range(20, 60, 5)]

    def is_dusk(screen):
        """Blue in one corner, orange in the other."""
        first, last = screen.at(0.01, 0.01), screen.at(0.99, 0.99)
        return first[2] > 2 * first[0] and last[0] > 1.5 * last[2]

    def is_field(screen):
        """Both ends are brighter than what is next to them, where the field of the login screen ends too."""
        return all(sum(screen.at(inside, 0.89)) > 1.15 * sum(screen.at(beside, 0.89)) for inside, beside in [(0.42, 0.40), (0.57, 0.60)])

    def dusk_dots(screen):
        """Smaller than those of the other theme, and the button isn't one."""
        line = "".join("#" if min(screen.at(x, 0.89)) > 0xC0 else " " for x in range(530, 690))
        return sum(len(run) >= 5 for run in line.split())

    film.restart()
    film.question(lambda s: is_dusk(s) and is_field(s))
    vm.png(vm.dir / "dusk-splash.png")
    film.begin(PASSWORD, dusk_dots)
    film.still()
    vm.png(vm.dir / "dusk-splash-typed.png")
    vm.press("ret")
    handed_over(vm)
    film.during(2)
    vm.png(vm.dir / "dusk-login.png")
    pictures = film.after(is_dusk)
    seen = {tuple(background(screen)) for screen in pictures}
    assert len(pictures) > 2 and len(seen) == 1, f"{len(seen)} backgrounds in {len(pictures)} pictures"


@test()
def an_image_of_dracut(vm, film):
    encrypt(vm, [PASSWORD])
    vm.root("dracut --force --quiet --add crypt /boot/initramfs-linux.img $(uname -r)", timeout=120)
    film.restart()
    film.question()
    film.enter(PASSWORD)
    film.until(is_login, 40, "the login screen")
    vm.wait_for("test -b /dev/mapper/secret0")


@test()
def the_bar_knows_the_last_boot(vm, film):
    encrypt(vm, [PASSWORD])
    slow = "[Unit]\nDescription=Something slow\nBefore=greetd.service\n"
    unit(vm, "slow.service", slow + "[Service]\nType=oneshot\nExecStart=sleep 3\n[Install]\nWantedBy=graphical.target\n")
    vm.root("systemctl enable slow")
    build_image(vm)
    for boot in ["first", "second"]:
        film.restart()
        film.question()
        film.enter(PASSWORD)
        film.until(is_login, 30, "the login screen")
        lengths = [b for b in (bar(screen) for _, screen in film.pictures) if b is not None]
        if boot == "first":
            assert not lengths, "it made something up"
            vm.wait_for("test -s /var/lib/greetlock-splash/boots")
            # The image has a copy for as long as the disk is locked
            build_image(vm)
        else:
            assert len(lengths) > 20, lengths
            assert lengths == sorted(lengths), "it went back"
            assert max(lengths) > 350, lengths


def seal(vm):
    """The disk opens with a PIN and the TPM as well."""
    # It takes from 10 to more than 60 seconds with the emulated TPM
    vm.root("PASSWORD=%s NEWPIN=%s systemd-cryptenroll --tpm2-device=auto --tpm2-with-pin=yes --tpm2-pcrs= "
            "/dev/disk/by-id/virtio-disk0" % (PASSWORD, PIN), timeout=240)
    vm.root("sed -i 's/x-initrd.attach/tpm2-device=auto,x-initrd.attach/' /etc/crypttab")


@test(tpm=True)
def a_pin_of_the_tpm(vm, film):
    encrypt(vm, [PASSWORD])
    seal(vm)
    build_image(vm)
    film.restart()
    film.question()
    film.enter("0000")
    film.until(says_wrong, 15, "the failure")
    film.enter(PIN)
    film.until(is_login, 40, "the login screen")
    vm.wait_for("test -b /dev/mapper/secret0")
    log_of_unit = vm.root("journalctl -b -o cat -u systemd-cryptsetup@secret0")
    assert "falling back" not in log_of_unit, log_of_unit


@test(tpm=True)
def after_wrong_pins_the_passphrase(vm, film):
    encrypt(vm, [PASSWORD])
    seal(vm)
    build_image(vm)
    film.restart()
    film.question()
    for _ in range(12):
        film.enter("0000")
        film.until(is_checking, 5, "the check")
        # Only the same question again is a wrong answer
        if asks_for_passphrase(film.until(lambda s: says_wrong(s) or asks_for_passphrase(s), 20, "its end")):
            break
    else:
        raise Failed("it never asked for the passphrase")
    film.enter(PASSWORD)
    film.until(is_login, 40, "the login screen")
    vm.wait_for("test -b /dev/mapper/secret0")


@test()
def two_disks(vm, film):
    encrypt(vm, [PASSWORD, PASSWORD + "2"])
    build_image(vm)
    film.restart()
    film.question()
    time.sleep(0.5)
    # Which one comes first isn't said. Each takes its own, and the other one is wrong
    for password in [PASSWORD, PASSWORD + "2", PASSWORD, PASSWORD + "2"]:
        film.enter(password)
        film.during(4)
        if not asks(film.shoot()) or is_login(film.shoot()):
            break
    film.until(is_login, 30, "the login screen")
    vm.wait_for("test -b /dev/mapper/secret0 && test -b /dev/mapper/secret1")


@test()
def a_crash_leaves_the_console(vm, film):
    encrypt(vm, [PASSWORD])
    unit(vm, "crash.service", "[Unit]\nDefaultDependencies=no\nAfter=greetlock-splash.service\n"
         "[Service]\nExecStart=sh -c 'sleep 4; systemctl kill -s KILL greetlock-splash'\n", initrd=True)
    build_image(vm)
    film.restart()
    film.question()
    film.until(is_console, 15, "the console")
    film.until(lambda _: film.asked() > film.asked_before, 15, "the console's question")
    film.during(1)
    vm.type(PASSWORD)
    vm.press("ret")
    film.until(is_login, 40, "the login screen")
    vm.wait_for("test -b /dev/mapper/secret0")


@test()
def a_hang_leaves_the_console(vm, film):
    """The watchdog of systemd ends a splash that doesn't answer."""
    encrypt(vm, [PASSWORD])
    unit(vm, "hang.service", "[Unit]\nDefaultDependencies=no\nAfter=greetlock-splash.service\n"
         "[Service]\nExecStart=sh -c 'sleep 4; systemctl kill -s STOP greetlock-splash'\n", initrd=True)
    build_image(vm)
    film.restart()
    film.question()
    film.until(lambda _: film.asked() > film.asked_before, 60, "the console's question")
    film.during(1)
    vm.type(PASSWORD)
    vm.press("ret")
    film.until(is_login, 40, "the login screen")


@test(cards=())
def without_a_display_the_console_asks(vm, film):
    """Nobody would see the question of the splash."""
    encrypt(vm, [PASSWORD])
    build_image(vm)
    # There is nothing to film
    before = film.asked()
    vm.root("systemctl reboot", check=False)
    deadline = time.monotonic() + 300
    while film.asked() == before:
        if time.monotonic() > deadline:
            raise Failed("the console never asked")
        time.sleep(0.5)


@test()
def the_console_can_ask_as_well(vm, film):
    vm.write("/etc/greetlock/config.toml", config() + '\n[splash]\nconsole_prompt = "always"\n')
    encrypt(vm, [PASSWORD])
    build_image(vm)
    film.restart()
    film.question()
    film.until(lambda _: film.asked() > film.asked_before, 15, "the console's question")
    film.enter(PASSWORD)
    film.until(is_login, 40, "the login screen")


@test()
def without_a_splash(vm, film):
    encrypt(vm, [PASSWORD])
    build_image(vm)
    vm.root("sed -i 's/quiet console=ttyS0/quiet greetlock.splash=0 console=ttyS0/' /boot/grub/grub.cfg")
    film.restart()
    film.until(lambda _: film.asked() > film.asked_before, 100, "the question on the serial console")
    film.during(3)
    assert not film.after(is_splash)
    vm.type(PASSWORD)
    vm.press("ret")
    film.until(is_login, 40, "the login screen")


def shut_down(vm, film, before):
    """Nothing comes between what was on the screen and the splash, which stays until the card is off."""
    unit(vm, "slow.service", "[Unit]\nDescription=Something slow\n[Service]\nType=oneshot\nRemainAfterExit=yes\n"
         "ExecStart=true\nExecStop=sleep 7\n")
    vm.root("systemctl daemon-reload; systemctl start slow")
    vm.events.clear()
    film.pictures.clear()
    vm.root("systemctl reboot", check=False)
    film.until(lambda _: "RESET" in vm.events, 60, "the restart")
    # For its journal
    vm.wait_for("true", 60)
    assert film.acts() in ([before, "splash"], [before, "splash", "black"]), film.acts()
    seen = [screen for _, screen in film.pictures if is_splash(screen) and not asks(screen)]
    assert any(writes(screen, 0.89) and writes(screen, 0.93) for screen in seen), "it didn't say what it does"


# Its red goes up as time passes
MOVING = """
void mainImage(out vec4 color, in vec2 pixel) {
    color = vec4(mod(iTime * 60.0, 200.0) / 255.0, 100.0 / 255.0, 200.0 / 255.0, 1.0);
}
"""


@test()
def shutting_down_the_background_moves(vm, film):
    """Drawn by the GPU, where the boot shows a still color."""
    vm.write("/etc/greetlock/test.frag", MOVING)
    vm.write("/etc/greetlock/config.toml",
             config() + '\n[[background]]\ncolor = "#1e1f29"\nshader = "/etc/greetlock/test.frag"\n')
    vm.root("systemctl isolate graphical.target")
    film.until(is_login, 30, "the login screen")
    unit(vm, "slow.service", "[Unit]\nDescription=Something slow\n[Service]\nType=oneshot\nRemainAfterExit=yes\n"
         "ExecStart=true\nExecStop=sleep 7\n")
    vm.root("systemctl daemon-reload; systemctl start slow")
    vm.events.clear()
    film.pictures.clear()
    vm.root("systemctl reboot", check=False)
    film.until(lambda _: "RESET" in vm.events, 60, "the restart")
    vm.wait_for("true", 60)
    log = vm.root("journalctl -b -1 -o cat -u greetlock-splash-shutdown")
    assert "drawing with" in log and "the backgrounds move after" in log and "can't" not in log, log
    print(*(line for line in log.splitlines() if "move after" in line))
    # Where only the shader is, on the splash: it says what is being stopped
    splash = [screen for screen in film.after(lambda s: not is_login(s)) if screen.at(0.02, 0.5)[2] in range(190, 210)]
    reds = {screen.at(0.02, 0.5)[0] for screen in splash}
    assert len(reds) > 3, f"{len(reds)} colors in {len(splash)} pictures of the splash"
    console = (vm.dir / "console.log").read_text(errors="replace")
    assert "Failed to remount '/'" not in console, "the root file system stayed busy"
    kernel = vm.root("journalctl -b -k -o cat")
    assert "recovering journal" not in kernel and "orphan cleanup" not in kernel, "it wasn't unmounted cleanly"


@test()
def shutting_down_from_the_login_screen(vm, film):
    vm.root("systemctl isolate graphical.target")
    film.until(is_login, 30, "the login screen")
    shut_down(vm, film, "login")


def shut_down_desktop(vm, film, compositor):
    import desktop

    command, config, text = desktop.COMPOSITORS[compositor]
    vm.write("/opt/e2e/background", "#!/bin/sh\nexec swaybg -c '#ff00ff'\n", "755")
    vm.write(f"/home/alice/{config}", text.replace(desktop.START, "/opt/e2e/background"))
    vm.root("rm /usr/share/wayland-sessions/*; chown -R alice: /home/alice")
    vm.write("/usr/share/wayland-sessions/e2e.desktop",
             f"[Desktop Entry]\nName=e2e\nExec={desktop.ENVIRONMENT} {command}\n")
    # Selected as who was there last
    vm.write("/var/lib/greetlock/state.toml", 'user = "alice"\n[sessions]\n')
    # It is there already, with what there was before
    vm.root("chown -R greeter: /var/lib/greetlock; systemctl isolate graphical.target; systemctl restart greetd")
    film.until(is_login, 30, "the login screen")
    film.enter("alice-pass")
    film.until(is_desktop, 30, "the desktop")
    film.during(1)
    shut_down(vm, film, "desktop")


@test()
def shutting_down_from_sway(vm, film):
    shut_down_desktop(vm, film, "sway")


@test()
def shutting_down_from_hyprland(vm, film):
    shut_down_desktop(vm, film, "hyprland")


@test()
def the_plymouth_command(vm, film):
    """What others do with it: PackageKit's updates, scripts that ask for something."""
    shutdown_splash(vm, film)
    vm.root("plymouth --ping; plymouth change-mode --updates; plymouth system-update --progress=50")
    film.until(lambda screen: 246 <= (bar(screen) or 0) <= 250, 5, "the bar")
    vm.root("plymouth system-update --progress=80")
    film.until(lambda screen: 396 <= (bar(screen) or 0) <= 400, 5, "the bar")
    # Only for root
    refused = vm.sh("plymouth --ping && plymouth display-message --text=hello; echo $?")
    assert refused != "0", "anybody can write on it"
    time.sleep(1)
    # Not as a unit: a job of systemd's would make the splash look at everything again
    vm.root("setsid -f sh -c 'exec plymouth ask-for-password --prompt=Secret > /run/answer 2>/dev/null < /dev/null'")
    film.until(asks, 5, "the question")
    film.enter(PASSWORD)
    # The field takes the place of the bar, which would be in its middle
    both = [s for _, s in film.pictures if asks(s) and s.at(780, 664) != s.at(780, 650)]
    assert not both, "the bar shows through the field"
    vm.wait_for("test -s /run/answer")
    assert vm.root("cat /run/answer") == PASSWORD
    film.until(lambda screen: 396 <= (bar(screen) or 0) <= 400, 5, "the bar again")
    vm.root("plymouth quit")
    vm.wait_for("! systemctl is-active greetlock-splash-shutdown")


# Says of each keyboard whether somebody has it, as whoever wants it for themselves finds out: "free" or "taken"
GRAB = """import fcntl, glob, os
EVIOCGRAB, EVIOCGBIT_KEY = 0x40044590, 0x80604521
ENTER = 28
for name in sorted(glob.glob("/dev/input/event*")):
    device = os.open(name, os.O_RDWR | os.O_NONBLOCK)
    keys = bytearray(96)
    try:
        fcntl.ioctl(device, EVIOCGBIT_KEY, keys)
    except OSError:
        continue
    if keys[ENTER // 8] & 1 << ENTER % 8:
        try:
            fcntl.ioctl(device, EVIOCGRAB, 1)
            print("free")
        except OSError:
            print("taken")
    os.close(device)
"""


def keyboards(vm):
    found = set(vm.root("python3 -I /opt/e2e/grab.py").split())
    assert len(found) == 1, found
    return found.pop()


@test()
def others_can_have_the_keyboards_while_it_boots(vm, film):
    """keyd and others that give keys another meaning start before the login screen is there, and they try it once."""
    vm.write("/opt/e2e/grab.py", GRAB)
    encrypt(vm, [PASSWORD])
    unit(vm, "grab.service", "[Unit]\nBefore=greetd.service\n[Service]\nType=oneshot\n"
         "ExecStart=systemctl is-active greetlock-splash\nExecStart=python3 -I /opt/e2e/grab.py\n"
         "[Install]\nWantedBy=multi-user.target\n")
    vm.root("systemctl enable grab")
    build_image(vm)
    film.restart()
    film.question()
    film.enter(PASSWORD)
    film.until(is_login, 40, "the login screen")
    said = vm.root("journalctl -b -o cat -u grab").splitlines()
    assert "active" in said, f"the splash was gone already: {said}"
    assert "free" in said and "taken" not in said, said


@test()
def nobody_else_hears_a_password(vm, film):
    """Also in the real system, where the keyboards are free without a question."""
    vm.write("/opt/e2e/grab.py", GRAB)
    shutdown_splash(vm, film)
    assert keyboards(vm) == "free"
    vm.root("setsid -f sh -c 'exec plymouth ask-for-password --prompt=Secret > /run/answer 2>/dev/null < /dev/null'")
    film.until(asks, 5, "the question")
    assert keyboards(vm) == "taken"
    film.enter(PASSWORD)
    vm.wait_for("test -s /run/answer")
    assert vm.root("cat /run/answer") == PASSWORD
    vm.wait_for("python3 -I /opt/e2e/grab.py | grep -q free", 5)


@test()
def a_shown_passphrase_is_forgotten(vm, film):
    """Shown with Tab it is a text and a picture, which only that needs."""
    # Memory that was given back loses its beginning
    beginning = "qzjxkvbpwmdycnfg"
    shutdown_splash(vm, film)
    pid = vm.root("systemctl show greetlock-splash-shutdown -P MainPID")

    def ask():
        vm.root("setsid -f sh -c 'exec plymouth ask-for-password --prompt=Secret > /run/answer 2>/dev/null < /dev/null'")
        film.until(asks, 5, "the question")

    def toggle():
        vm.press("tab")
        film.during(0.7)
        return vm.copies(PASSWORD, [pid])

    ask()
    film.begin(beginning)
    vm.type(PASSWORD)
    film.during(0.5)
    assert vm.copies(PASSWORD, [pid]) == 1, "it should be in memory once, or this finds nothing"
    shown, hidden, _ = toggle(), toggle(), toggle()
    vm.press("ret")
    vm.wait_for("test -s /run/answer")
    film.during(0.7)
    sent = vm.copies(PASSWORD, [pid])
    # The same below the messages
    ask()
    vm.press("esc")
    film.until(is_console, 5, "the messages")
    vm.type(beginning + PASSWORD)
    below, after = toggle(), toggle()
    log(f"copies: {shown} shown, {hidden} hidden again, {sent} sent, {below} shown below the messages, {after} hidden again")
    assert min(shown, below) > 1, "nothing to forget"
    assert (hidden, sent, after) == (1, 0, 1), "copies stay"


def kernel_options(vm, options):
    vm.root(f"sed -i 's/{CMDLINE}/{options} {CMDLINE}/' /boot/grub/grub.cfg")


def handed_over(vm):
    """The login screen says when it is there, and that ends the splash."""
    vm.wait_for("test -b /dev/mapper/secret0", 60)
    vm.wait_for("test $(systemctl show greetlock-splash -P SubState) = dead", 90)
    log_of_unit = vm.root("journalctl -b -o cat -u greetlock-splash")
    assert "the login screen can come" in log_of_unit and "no login screen said" not in log_of_unit, log_of_unit


def late_driver(vm):
    encrypt(vm, [PASSWORD])
    vm.write("/etc/modprobe.d/late.conf", "blacklist bochs\n")
    unit(vm, "late.service", "[Unit]\nDefaultDependencies=no\nAfter=greetlock-splash.service\n"
         "[Service]\nExecStart=sh -c 'sleep 5; modprobe bochs'\n", initrd=True)
    build_image(vm)


@test(cards=("VGA",))
def the_driver_replaces_the_firmware(vm, film):
    """In the middle of the password. What was typed stays."""
    vm.root("sed -i 's/gfxpayload=keep/gfxpayload=1280x800x32/' /boot/grub/grub.cfg")
    late_driver(vm)
    film.restart()
    film.question()
    film.begin(PASSWORD[:5])
    film.during(7)
    film.still()
    vm.type(PASSWORD[5:])
    film.until(lambda screen: dots(screen) == len(PASSWORD), 5, "all of the password")
    vm.press("ret")
    handed_over(vm)
    displays = vm.root("journalctl -b -o cat -u greetlock-splash | grep ' is '")
    assert displays.count("1280x800") == 2, displays


@test(cards=("VGA",))
def nothing_changes_its_size_with_the_driver(vm, film):
    """The firmware's picture says nothing about the size of the display, but the image knows it. The field of 500 is 10 cm
    wide from the first picture to the login screen."""
    vm.root("sed -i 's/gfxpayload=keep/gfxpayload=1280x800x32/' /boot/grub/grub.cfg")
    # And a zoom counts everywhere
    vm.write("/etc/greetlock/config.toml", config().removesuffix(SCALE).replace("[general]", "[general]\nzoom = 1.2", 1))
    expected = 1.2 * 100 / millimeters(vm) * 1280
    late_driver(vm)
    film.restart()
    film.question(lambda screen: is_splash(screen) and field(screen) > 300)
    first = field(film.still())
    film.during(7)
    second = field(film.still())
    vm.type(PASSWORD)
    vm.press("ret")
    handed_over(vm)
    third = field(film.still())
    displays = vm.root("journalctl -b -o cat -u greetlock-splash | grep ' is '")
    assert displays.count("1280x800") == 2, displays
    # Its round ends are a bit narrower where it is measured
    assert first == second == third and abs(first - expected) <= 8, (first, second, third, expected, displays)


@test(cards=("VGA",))
def it_waits_for_the_driver(vm, film):
    """The firmware's framebuffer is there, and the splash leaves it alone until the card's driver has come. What is typed
    meanwhile counts."""
    vm.root("sed -i 's/gfxpayload=keep/gfxpayload=1280x800x32/' /boot/grub/grub.cfg")
    vm.write("/etc/greetlock/config.toml", config() + "\n[splash]\nwait_for_driver = 20\n")
    late_driver(vm)
    film.restart()
    film.question()
    film.enter(PASSWORD)
    handed_over(vm)
    log_of_unit = vm.root("journalctl -b -o cat -u greetlock-splash")
    assert log_of_unit.count("1280x800") == 1, log_of_unit
    assert "Unknown-1" not in log_of_unit, "it was on the firmware's framebuffer"


@test(cards=("VGA",))
def a_driver_that_does_not_come(vm, film):
    """The firmware's framebuffer is better than nothing."""
    vm.root("sed -i 's/gfxpayload=keep/gfxpayload=1280x800x32/' /boot/grub/grub.cfg")
    vm.write("/etc/greetlock/config.toml", config() + "\n[splash]\nwait_for_driver = 7\n")
    encrypt(vm, [PASSWORD])
    vm.write("/etc/modprobe.d/late.conf", "blacklist bochs\ninstall bochs /bin/false\n")
    build_image(vm)
    film.restart()
    film.question()
    film.enter(PASSWORD)
    vm.wait_for("test -b /dev/mapper/secret0", 60)
    log_of_unit = vm.root("journalctl -b -o cat -u greetlock-splash")
    assert "Unknown-1 is 1280x800" in log_of_unit and "no display shows" not in log_of_unit, log_of_unit


@test()
def the_splash_has_a_theme_of_its_own(vm, film):
    """And the wrong password isn't on the screen any more once the boot goes on."""
    vm.write("/etc/greetlock/config.toml", config() + '\n[splash]\ntheme = "terminal"\n')
    vm.root("greetlock check | grep 'is fine'")
    encrypt(vm, [PASSWORD])
    unit(vm, "slow.service", "[Unit]\nDescription=Something slow\nBefore=greetd.service\n[Service]\n"
         "Type=oneshot\nExecStart=sleep 6\n[Install]\nRequiredBy=greetd.service\n")
    vm.root("systemctl enable slow")
    build_image(vm)

    def is_terminal(screen):
        return (screen.width, screen.height) == (1280, 800) and screen.count((0x8D, 0xFF, 0xB8), 24) > 300

    def warns(screen):
        """Something is amber, which only errors, news and failures are. The rest is green."""
        pixels = zip(screen.pixels[::3], screen.pixels[1::3], screen.pixels[2::3])
        return sum(red > 120 and red > green and blue < 0.6 * red for red, green, blue in pixels) > 60

    film.restart()
    film.question(is_terminal)
    vm.type("wrong")
    film.during(1)
    vm.press("ret")
    film.until(lambda s: is_terminal(s) and warns(s), 15, "the failure")
    vm.type(PASSWORD)
    film.during(1)
    vm.press("ret")
    film.during(4)
    vm.png(vm.dir / "terminal-boot.png")
    assert is_terminal(film.shoot()) and not warns(film.shoot()), "the failure is still there"
    film.until(is_login, 60, "the login screen, with its own theme")


@test(cards=("VGA",))
def the_displays_come_after_their_card(vm, film):
    """The kernel says that a card is there before what is plugged in can be asked for, and may say nothing more. The first
    question fails here as it does then. The splash must not wait for the end of its patience."""
    vm.root("sed -i 's/gfxpayload=keep/gfxpayload=1280x800x32/' /boot/grub/grub.cfg")
    vm.write("/etc/greetlock/config.toml", config() + "\n[splash]\nwait_for_driver = 25\n")
    vm.root("sed -i 's/^BINARIES=.*/BINARIES=(strace)/' /etc/mkinitcpio.conf")
    service = "/usr/lib/systemd/system/greetlock-splash.service"
    vm.root(f"sed -i 's/^Type=notify/&\\nNotifyAccess=all/' {service}")

    def boot(inject):
        vm.root(f"sed -i 's#^ExecStart=.*#ExecStart=/usr/bin/strace -o /run/ioctls -P /dev/dri/card0 "
                f"-P /dev/dri/card1 -e trace=ioctl {inject} /usr/bin/greetlock-splash#' {service}")
        build_image(vm)
        film.restart()
        film.question()
        film.enter(PASSWORD)
        handed_over(vm)
        return vm.root("cat /run/ioctls").splitlines()

    late_driver(vm)
    first = next(i for i, line in enumerate(boot(""), 1) if "MODE_GETCONNECTOR" in line)
    asked = boot(f"-e inject=ioctl:error=ENOENT:when={first}..{first + 8}")
    assert "GETCONNECTOR" in asked[first - 1] and "INJECTED" in asked[first - 1], asked[first - 1]
    journal = vm.root("journalctl -b -o short-monotonic")
    at = {what: float(next(line for line in journal.splitlines() if what in line).split("]")[0].strip("[ "))
          for what in ("Initialized bochs-drm", "Virtual-1 is")}
    late = at["Virtual-1 is"] - at["Initialized bochs-drm"]
    assert late < 1, f"it came {late:.1f} s after the driver"
    assert "Unknown-1" not in vm.root("journalctl -b -o cat -u greetlock-splash"), "it was on the firmware's framebuffer"


@test(cards=("VGA",))
def there_is_no_display_at_first(vm, film):
    late_driver(vm)
    film.restart()
    film.question()
    film.enter(PASSWORD)
    handed_over(vm)


@test(cards=("virtio-gpu-pci", "virtio-gpu-pci"))
def two_cards(vm, film):
    encrypt(vm, [PASSWORD])
    build_image(vm)
    film.restart()
    film.question()
    vm.type("abc")
    film.during(1)
    first, second = film.still(), vm.screen("second", card=1)
    assert first.pixels == second.pixels
    film.pictures.append((99, second))


@test()
def a_panel_on_its_side(vm, film):
    encrypt(vm, [PASSWORD])
    kernel_options(vm, "video=Virtual-1:panel_orientation=left_side_up")
    build_image(vm)
    film.restart()
    # The field is near the right edge, where the lower one is for who looks at it, and the clock on the left
    film.question(lambda s: s.at(0.02, 0.5) == BACKGROUND and s.at(1060, 200) != BACKGROUND)
    screen = film.still()
    clock = [screen.at(x, y) for x in range(0, 400, 2) for y in range(200, 600, 2)]
    assert sum(c != BACKGROUND for c in clock) > 1000
    film.enter(PASSWORD)
    vm.wait_for("test -b /dev/mapper/secret0", 40)


def shutdown_splash(vm, film, start=True):
    """Without a shutdown. Nothing else is on the screen, and it stays until somebody ends it. agetty does that too: when it
    starts, at about this time, it tells Plymouth to quit."""
    vm.root("systemctl stop greetd 'getty@*' 'serial-getty@*'; loginctl terminate-user greeter", check=False)
    if start:
        vm.root("systemctl start greetlock-splash-shutdown", check=False)
        film.until(is_splash, 10, "the splash")


def is_there(vm):
    """The program has another name there, as it runs from a copy of itself."""
    return vm.root("systemctl is-active greetlock-splash-shutdown", check=False) == "active"


def as_alice(vm, command, **options):
    return vm.root(f"runuser -u alice -- sh -c {shlex.quote(command)}", **options)


@test()
def only_pictures_are_copied_and_only_for_root(vm, film):
    """Whoever owns the directory of a picture can put a link to anything in its place."""
    vm.write("/root/secret", "only for root", "600")
    vm.write("/etc/greetlock/config.toml", config() + '\n[[background]]\npath = "/home/alice/wall.png"\ncolor = "#1e1f29"\n')
    vm.root("ln -s /root/secret /home/alice/wall.png")
    shutdown_splash(vm, film)
    found = as_alice(vm, "grep -rls 'only for root' /run/greetlock-splash | wc -l")
    assert found == "0", "alice can read what only root may"
    assert vm.root("grep -rl 'only for root' /run/greetlock-splash | wc -l") == "0", "it isn't a picture"
    vm.root("greetlock splash-image /root/image")
    assert vm.root("grep -rl 'only for root' /root/image | wc -l") == "0", "it would be in the initramfs"
    # What never ends doesn't keep the splash away
    vm.root("systemctl stop greetlock-splash-shutdown; rm /home/alice/wall.png; mkfifo /home/alice/wall.png")
    vm.root("systemctl start greetlock-splash-shutdown", check=False)
    assert is_there(vm), "it waits for what isn't a file"
    # And a picture is still one
    vm.root("systemctl stop greetlock-splash-shutdown; rm /home/alice/wall.png")
    vm.write("/opt/e2e/picture.py", PICTURE)
    as_alice(vm, "python3 -I /opt/e2e/picture.py > /home/alice/wall.png")
    vm.root("systemctl start greetlock-splash-shutdown")
    film.until(is_desktop, 10, "the picture")


# One in magenta
PICTURE = """import struct, sys, zlib
def chunk(kind, data):
    return struct.pack(">I", len(data)) + kind + data + struct.pack(">I", zlib.crc32(kind + data))
rows = (b"\\0" + b"\\xff\\0\\xff" * 128) * 80
sys.stdout.buffer.write(b"\\x89PNG\\r\\n\\x1a\\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", 128, 80, 8, 2, 0, 0, 0))
                        + chunk(b"IDAT", zlib.compress(rows)) + chunk(b"IEND", b""))
"""

# Takes the address of the splash and has its own answer to every question, and none to anything else
SOMEBODY_ELSE = """import socket, threading
def talk(client):
    while asked := client.recv(4096):
        if asked[:1] == b"*":
            client.sendall(b"\\2" + len(b"theirs").to_bytes(4, "little") + b"theirs")
listener = socket.socket(socket.AF_UNIX)
listener.bind("\\0/org/freedesktop/plymouthd")
listener.listen()
while True:
    threading.Thread(target=talk, args=(listener.accept()[0],)).start()
"""


@test()
def somebody_else_has_the_address(vm, film):
    """Between two splashes anybody can take it. That must not keep anything from starting, nor answer for the user."""
    vm.write("/opt/e2e/else.py", SOMEBODY_ELSE)
    as_alice(vm, "setsid -f python3 -I /opt/e2e/else.py > /dev/null 2>&1 < /dev/null")
    vm.wait_for("grep -q @/org/freedesktop/plymouthd /proc/net/unix")
    answer = vm.root("timeout 20 plymouth ask-for-password --prompt=Secret < /dev/null 2> /dev/null", check=False)
    assert "theirs" not in answer, "alice answered instead of who sits there"
    code = vm.root("timeout 20 plymouth deactivate > /dev/null 2>&1; echo $?")
    assert code != "124", "`plymouth deactivate` never ends"
    vm.root("systemctl restart greetd", timeout=100)
    film.until(is_login, 10, "the login screen")
    film.during(1)
    vm.root("systemctl start greetlock-splash-shutdown", check=False)
    assert is_there(vm), "the shutdown splash can't start"
    shutdown_splash(vm, film, start=False)
    film.until(lambda screen: is_splash(screen) and not is_login(screen), 10, "the shutdown splash")


@test()
def nobody_waits_for_a_splash_that_hangs(vm, film):
    shutdown_splash(vm, film)
    vm.root("systemctl kill -s STOP greetlock-splash-shutdown")
    code = vm.root("timeout 30 plymouth --ping > /dev/null 2>&1; echo $?")
    assert code != "124", "`plymouth --ping` waits for ever"
    vm.root("systemctl kill -s CONT greetlock-splash-shutdown")
    # Who has to type something may think about it
    vm.root("setsid -f sh -c 'exec plymouth ask-for-password --prompt=Secret > /run/answer 2>/dev/null < /dev/null'")
    film.until(asks, 5, "the question")
    film.during(15)
    film.enter(PASSWORD)
    vm.wait_for("test -s /run/answer")
    assert vm.root("cat /run/answer") == PASSWORD


@test()
def a_crowd_does_not_hold_up_the_login_screen(vm, film):
    """Only the login screen's word ends the splash early. Without it that takes 20 s."""
    shutdown_splash(vm, film)
    vm.root("plymouth deactivate")
    vm.write("/opt/e2e/crowd.py", """import socket, time
crowd = [socket.socket(socket.AF_UNIX) for _ in range(64)]
for one in crowd:
    one.connect("\\0/org/freedesktop/plymouthd")
print("there", flush=True)
time.sleep(60)
""")
    as_alice(vm, "setsid -f python3 -I /opt/e2e/crowd.py > /tmp/crowd 2>&1 < /dev/null")
    vm.wait_for("grep -q there /tmp/crowd", 5)
    assert is_there(vm), "it is gone already"
    vm.root("runuser -u greeter -- timeout 5 plymouth quit --retain-splash", check=False)
    vm.wait_for("! systemctl is-active greetlock-splash-shutdown", 3)


@test()
def the_log_is_only_the_systems(vm, film):
    """Anybody in front of the machine can read it."""
    shutdown_splash(vm, film)
    vm.root("for i in $(seq 200); do echo .; done | systemd-cat -t system")
    as_alice(vm, "for i in $(seq 200); do echo MMMMMMMMMMMMMMMMMMMMMMMMMMMMMMMMMMMMMMMM; done | systemd-cat -t alice")
    vm.root("journalctl --sync")
    vm.press("esc")
    film.until(lambda screen: not is_splash(screen), 5, "the log")
    film.during(1)
    screen = film.still()
    vm.png(vm.dir / "log.png")
    # Each line begins with the time and who says it
    left, right = (sum(max(screen.at(x, y)) > 0x60 for x in range(*part) for y in range(100, 700))
                   for part in [(0, 240), (300, 500)])
    assert left > 1000, "there is no log"
    assert right < left, "what alice's programs say is in it"


@test()
def only_roots_questions_are_shown(vm, film):
    """And only in a directory of root's: in one of their own, others could put back an old one."""
    directory, question = "/run/systemd/ask-password", "[Ask]\\nPID=1\\nSocket=/run/sck\\nMessage=Password\\nNotAfter=0\\n"
    vm.root(f"mkdir -p {directory}; chown alice {directory}; printf '{question}' > {directory}/ask.root")
    as_alice(vm, f"printf '{question}' > {directory}/ask.alice")
    shutdown_splash(vm, film)
    film.during(3)
    assert not film.after(asks), "the splash asks in the directory of alice"
    # The times of a boot as well
    vm.root("mkdir -p /var/lib/greetlock-splash; echo old > /var/lib/greetlock-splash/boots; "
            "chown alice /var/lib/greetlock-splash/boots; greetlock splash-image /root/image")
    copied = vm.root("test -e /root/image/var/lib/greetlock-splash/boots; echo $?", check=False)
    assert copied == "1", "it took alice's record of the boots"


@test()
def ctrl_alt_del_does_what_systemd_is_told(vm, film):
    """Who turns it off with `systemctl mask ctrl-alt-del.target` has it off here too."""
    shutdown_splash(vm, film)
    # The image of the VM has a link there, and that is in the way of `mask`
    vm.root("rm -f /etc/systemd/system/ctrl-alt-del.target; systemctl mask ctrl-alt-del.target")
    vm.events.clear()
    vm.press("ctrl", "alt", "delete")
    film.during(8)
    assert "RESET" not in vm.events, "it restarted"
    assert vm.root("systemctl is-system-running", check=False) != "stopping", "it restarts"
    vm.root("systemctl unmask ctrl-alt-del.target")
    vm.press("ctrl", "alt", "delete")
    film.until(lambda _: "RESET" in vm.events, 40, "the restart")


@test()
def ctrl_alt_del_restarts_at_the_question(vm, film):
    encrypt(vm, [PASSWORD])
    build_image(vm)
    film.restart()
    film.question()
    film.during(1)
    vm.events.clear()
    vm.press("ctrl", "alt", "delete")
    film.until(lambda _: "RESET" in vm.events, 30, "the restart")


@test()
def a_login_screen_that_cannot_start(vm, film):
    unit(vm, "broken.service", "[Unit]\nDescription=Something important\nBefore=greetd.service\n[Service]\n"
         "Type=oneshot\nExecStart=sh -c 'echo the reason why; sleep 2; exit 3'\n[Install]\nRequiredBy=greetd.service\n")
    vm.root("systemctl enable broken")
    build_image(vm)
    film.restart()
    film.until(lambda screen: is_splash(screen) and screen.count(FIELD_FAILED, 8) > 300, 100, "the failure")
    film.during(1)
    vm.press("esc")
    film.until(lambda screen: not is_splash(screen), 5, "the log")
    film.during(1)
    vm.press("esc")
    film.until(is_splash, 5, "the splash")
    vm.press("ret")
    film.until(is_console, 10, "the console")


@test()
def a_broken_initramfs_leads_to_the_shell(vm, film):
    unit(vm, "broken.service", "[Unit]\nDescription=Something important\nDefaultDependencies=no\nBefore=initrd.target\n"
         "OnFailure=emergency.target\nOnFailureJobMode=replace-irreversibly\n"
         "After=systemd-udevd.service greetlock-splash.service\n[Service]\nType=oneshot\nExecStart=sh -c 'sleep 3; exit 3'\n",
         initrd=True)
    build_image(vm)
    film.restart()
    film.until(is_splash, 100, "the splash")
    film.until(is_console, 30, "the console")
    film.during(3)


@Once
def installed(hardware):
    """What all tests with this hardware start from: a machine that runs."""
    name = "".join(c if c.isalnum() else "-" for c in str(hardware))
    with VM(f"boot-base{name}", saves=True, **dict(hardware)) as vm:
        arrived(TARGET / "greetlock")
        install(vm)
        greeter(vm)
        return vm.save()


def run_test(function, options):
    name = function.__name__
    started = time.monotonic()
    film = None
    try:
        start = installed(tuple(options.items()))
        started = time.monotonic()
        with VM(f"boot-{name}", start=start) as vm:
            film = Film(vm)
            try:
                function(vm, film)
            finally:
                with contextlib.suppress(Exception):
                    journal = vm.root("journalctl --no-pager -o short-monotonic; systemctl show greetlock-splash -p CPUUsageNSec; cat /var/lib/greetlock-splash/*", check=False, timeout=10)
                    (FILMS / f"{name}.log").write_text(journal)
                if film.pictures:
                    film.sheet(FILMS / f"{name}.png")
        error = None
        print(f"ok    {name} ({time.monotonic() - started:.0f} s)", flush=True)
    except Exception as failure:  # noqa: BLE001 - whatever it is, the others still run
        error = failure
        line = next((f.lineno for f in reversed(traceback.extract_tb(failure.__traceback__)) if f.name == name), "?")
        print(f"FAIL  {name} ({time.monotonic() - started:.0f} s) boot.py:{line}: {failure!r}", flush=True)
    return error


def main(wanted):
    chosen = [t for t in TESTS if not wanted or any(w in t[0].__name__ for w in wanted)]
    chosen = share(chosen, lambda test: SECONDS.get(test[0].__name__, OTHERS))
    FILMS.mkdir(parents=True, exist_ok=True)
    with concurrent.futures.ThreadPoolExecutor(jobs()) as pool:
        failed = [e for e in pool.map(lambda t: run_test(*t), chosen) if e]
    if failed or not chosen:
        sys.exit(f"{len(failed)} of {len(chosen)} failed")


if __name__ == "__main__":
    main(sys.argv[1:])

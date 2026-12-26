"""A machine that starts with the boot splash and has encrypted disks."""

import contextlib
import shutil
import subprocess
import time
from pathlib import Path

from vm import VM, Failed

ROOT = Path(__file__).parent.parent
SPLASH = ROOT / "target/release/greetlock-splash"
PASSWORD = "kfhwqpzmtb"
CMDLINE = "quiet console=ttyS0,115200 console=tty0"


def install(vm, binary=ROOT / "target/release/greetlock", splash=SPLASH):
    """greetlock-splash as its package would install it."""
    vm.put(binary, "/usr/bin/greetlock")
    vm.put(splash, "/usr/bin/greetlock-splash")
    vm.put(ROOT / "dist/splash/mkinitcpio", "/usr/lib/initcpio/install/greetlock-splash", "644")
    for unit in (ROOT / "dist/splash").glob("*.service"):
        vm.put(unit, f"/usr/lib/systemd/system/{unit.name}", "644")
    vm.root("cd /usr/lib/systemd/system; for name in quit quit-wait; do "
            "ln -sf greetlock-splash-quit.service plymouth-$name.service; done; "
            "ln -sf greetlock-splash.service plymouth-start.service; ln -sf greetlock-splash /usr/bin/plymouth; "
            "ln -sf ../greetlock-splash-quit.service multi-user.target.wants/")
    vm.put(ROOT / "dist/config.toml", "/etc/greetlock/config.toml", "644")
    vm.root(f"sed -i 's/console=tty0 console=ttyS0,115200/{CMDLINE}/' /boot/grub/grub.cfg")
    vm.root("sed -i 's/^HOOKS=.*/HOOKS=(base systemd autodetect modconf kms keyboard sd-vconsole block sd-encrypt "
            "filesystems fsck greetlock-splash)/' /etc/mkinitcpio.conf; echo KEYMAP=us > /etc/vconsole.conf")


def encrypt(vm, passwords):
    """One disk for each password, that the machine opens when it starts."""
    lines = []
    for index, password in enumerate(passwords):
        disk = f"/dev/disk/by-id/virtio-disk{index}"
        vm.root(f"cryptsetup luksFormat -q --pbkdf pbkdf2 --pbkdf-force-iterations 1000 {disk} -", input=password)
        lines.append(f"secret{index} {disk} none x-initrd.attach\n")
    vm.write("/etc/crypttab", "".join(lines), "600")


def build_image(vm):
    return vm.root("mkinitcpio -p linux 2>&1", timeout=120)


def restart(vm):
    """Until the firmware runs. What comes next shows on the screen."""
    vm.root("systemctl reboot", check=False)


def greeter(vm, compositor="sway"):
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


class Film:
    """Every picture of the screen that differs from the one before, with its time."""

    def __init__(self, vm):
        self.vm, self.pictures, self.started = vm, [], time.monotonic()

    def shoot(self):
        with contextlib.suppress(Failed, FileNotFoundError):
            screen = self.vm.screen("film")
            if not self.pictures or screen.pixels != self.pictures[-1][1].pixels:
                self.pictures.append((time.monotonic() - self.started, screen))
        return self.pictures[-1][1]

    def until(self, condition, seconds, what):
        deadline = time.monotonic() + seconds
        while not condition(self.shoot()):
            if time.monotonic() > deadline:
                raise Failed(f"{what} didn't come within {seconds} s")

    def sheet(self, path, columns=5):
        """All of them, small, in one picture to look at. Needs ImageMagick."""
        directory = self.vm.dir / "film"
        shutil.rmtree(directory, ignore_errors=True)
        directory.mkdir()
        arguments = []
        for at, screen in self.pictures:
            file = directory / f"{at:08.2f}.ppm"
            file.write_bytes(b"P6\n%d %d\n255\n" % (screen.width, screen.height) + screen.pixels)
            arguments += ["-label", f"{at:.2f}", str(file)]
        subprocess.run(["magick", "montage", *arguments, "-tile", f"{columns}x", "-geometry", "384x240+3+3", str(path)],
                       check=True)

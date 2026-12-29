"""Disposable virtual machines for the end-to-end tests.

Everything that needs root, a seat or a real login (greetd, PAM, logind, polkit, the compositors) only ever runs in
these, never on the machine that runs the tests. QEMU runs as the current user and reaches the host only through
user-mode networking, for SSH.

Keys are pressed on the virtual keyboard and the screen is read from the virtual graphics card, both from outside of
the VM: a test sees and does what a person in front of the machine would, whatever the compositor says about itself.

A machine takes a quarter of a minute to boot, so only the first one does. `VM.save` keeps it as it is then, running, and
others start from that in less than half a second, each with disks and memory of its own.

    python3 e2e/vm.py provision      make the image (once, a few minutes)
    python3 e2e/vm.py version        of the image, for a cache
    python3 e2e/vm.py shell NAME     boot a VM and open a shell in it
    python3 e2e/vm.py up NAME        keep one running, for VM.attach
"""

import collections
import concurrent.futures
import contextlib
import fcntl
import functools
import hashlib
import json
import mmap
import os
import shlex
import shutil
import socket
import subprocess
import sys
import threading
import time
from pathlib import Path

IMAGE_URL = "https://geo.mirror.pkgbuild.com/images/latest/Arch-Linux-x86_64-cloudimg.qcow2"
STATE = Path(os.environ.get("GREETLOCK_VM_DIR", Path.home() / ".cache/greetlock-e2e"))
KEY = STATE / "id_ed25519"
# Two checkouts can run their tests at the same time
CHECKOUT = hashlib.sha256(str(Path(__file__).resolve()).encode()).hexdigest()[:4]

# swaybg shows the "desktop" whose color must never be seen while locked. python-dbus is for the fake fprintd. The real one
# is only there for its PAM module, and never starts.
PACKAGES = """
sway hyprland niri labwc cage swaybg swaylock foot grim wlr-randr greetd polkit pam mesa ttf-dejavu cantarell-fonts
fontconfig python-dbus python-gobject fprintd strace gdb jq wayland-utils tpm2-tss dracut
""".split()

# Of each machine, in megabytes
MEMORY = 2048

USERS = {"alice": "Alice Liddell", "bob": "Bob Builder", "carol": "Carol Danvers"}

# US layout: what to press for a character
SHIFTED = dict(zip('!@#$%^&*()_+{}|:"<>?~', "1234567890-=[]\\;',./`"))
KEYS = {
    " ": "spc", "\n": "ret", "-": "minus", "=": "equal", "[": "bracket_left", "]": "bracket_right", ";": "semicolon",
    "'": "apostrophe", ",": "comma", ".": "dot", "/": "slash", "\\": "backslash", "`": "grave_accent", "\t": "tab",
}


# How often a text is in the memory of processes. It comes over stdin, since command lines are written to the journal
READ_MEMORY = r"""
import re, sys
found = 0
text = sys.stdin.read().strip().encode()
for pid in sys.argv[1:]:
    with open(f"/proc/{pid}/maps") as maps, open(f"/proc/{pid}/mem", "rb", 0) as memory:
        for line in maps:
            start, end, mode = re.match(r"(\w+)-(\w+) (\S+)", line).groups()
            if "r" not in mode or "[v" in line:
                continue
            try:
                memory.seek(int(start, 16))
                found += memory.read(int(end, 16) - int(start, 16)).count(text)
            except OSError:
                pass
print(found)
"""


def jobs():
    """How many virtual machines at once: each has two processors, which are idle most of the time, and up to 3 GB."""
    if wanted := os.environ.get("GREETLOCK_JOBS"):
        return int(wanted)
    memory = next(int(line.split()[1]) for line in open("/proc/meminfo") if line.startswith("MemAvailable"))
    return max(1, min(os.cpu_count() // 3, memory // (4 << 20)))


def share(tests, seconds, together=lambda test: None):
    """Those for this machine, of the parts that GREETLOCK_PART says. The long ones first: one that starts last is what
    everything else waits for. Tests with the same `together` are in the same part, because they need something that takes
    time and memory to prepare."""
    part, parts = map(int, (os.environ.get("GREETLOCK_PART") or "1/1").split("/"))
    lumps = {}
    for test in tests:
        lumps.setdefault(together(test) or id(test), []).append(test)
    found = [[] for _ in range(parts)]
    for lump in sorted(lumps.values(), key=lambda lump: -sum(map(seconds, lump))):
        min(found, key=lambda some: sum(map(seconds, some))).extend(lump)
    return sorted(found[part - 1], key=lambda test: -seconds(test))


def arrived(program):
    """In CI the machines boot while the package is still being built. It is there GREETLOCK_WAIT seconds later at most, or
    a file `failed` next to it."""
    deadline = time.monotonic() + float(os.environ.get("GREETLOCK_WAIT", 0))
    while not Path(program).exists():
        if Path(program).with_name("failed").exists() or time.monotonic() > deadline:
            raise Failed(f"there is no {program}")
        time.sleep(0.2)


def log(text):
    print(f"[vm] {text}", file=sys.stderr, flush=True)


def run(*args, **kwargs):
    return subprocess.run([str(a) for a in args], check=True, **kwargs)


def user_data(key):
    users = "\n".join(
        f"  - {{name: {name}, gecos: {gecos}, shell: /bin/bash, lock_passwd: true}}" for name, gecos in USERS.items()
    )
    logins = "\n".join(f"  - echo '{name}:{name}-pass' | chpasswd" for name in USERS)
    packages = "\n".join(f"  - {p}" for p in PACKAGES)
    return f"""#cloud-config
users:
  - name: arch
    sudo: ALL=(ALL) NOPASSWD:ALL
    shell: /bin/bash
    ssh_authorized_keys: [{key}]
{users}
package_update: true
package_upgrade: true
packages:
{packages}
runcmd:
{logins}
  - systemctl set-default multi-user.target
  - rm /usr/share/dbus-1/system-services/net.reactivated.Fprint.service
  # sshd waits for the time from the internet otherwise, more than a minute if no server answers
  - systemctl mask systemd-time-wait-sync.service systemd-timesyncd.service
  # Neither a menu nor what systemd does after an update, each time
  - sed -i 's/set timeout=1/set timeout=0/' /boot/grub/grub.cfg
  - /usr/lib/systemd/systemd-update-done
  # Provisioned once: later boots of the image don't run cloud-init again
  - touch /etc/cloud/cloud-init.disabled
  - touch /var/lib/greetlock-e2e-ready
"""


def public_key():
    return KEY.with_suffix(".pub").read_text().strip()


def image_version():
    """Changes with what is in the cache of CI: the image, apart from the key, and what runner.sh installs."""
    runner = Path(__file__).with_name("runner.sh").read_text()
    return hashlib.sha256((user_data("") + IMAGE_URL + runner).encode()).hexdigest()[:16]


def image_path():
    if not KEY.exists():
        STATE.mkdir(parents=True, exist_ok=True)
        run("ssh-keygen", "-q", "-t", "ed25519", "-N", "", "-f", KEY)
    digest = hashlib.sha256((user_data(public_key()) + IMAGE_URL).encode()).hexdigest()[:16]
    return STATE / f"arch-{digest}.qcow2"


def provision():
    """The image all VMs start from. Made again when what goes into it changes."""
    image = image_path()
    with open(STATE / "provision.lock", "w") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        if image.exists():
            return image
        base = STATE / "arch-cloud.qcow2"
        if not base.exists():
            log(f"downloading {IMAGE_URL}")
            run("curl", "-fL", "--no-progress-meter", "-o", f"{base}.part", IMAGE_URL)
            os.rename(f"{base}.part", base)
        log(f"provisioning {image.name}, a few minutes, once")
        with VM("provision", backing=base, seed=True) as vm:
            vm.wait_for("test -f /var/lib/greetlock-e2e-ready", 1500, 5)
            vm.root("cloud-init clean --logs >/dev/null 2>&1; fstrim -a; systemctl poweroff", check=False)
            vm.process.wait(120)
            run("qemu-img", "convert", "-O", "qcow2", vm.disk, f"{image}.part")
        os.rename(f"{image}.part", image)
        log("provisioned")
    return image


def new_memory():
    """Of this process, so that nothing of it stays when that ends, however it does. In pages of 2 MB if the system lets
    everybody have some: a machine takes a fault for each page it touches, which is what most of its time goes to where it is
    in a virtual machine itself, as on GitHub."""
    pages = sum(int(Path(f"/proc/sys/vm/nr_{kind}").read_text()) for kind in ["hugepages", "overcommit_hugepages"])
    huge = pages >= MEMORY // 2
    memory = os.memfd_create("greetlock-e2e", os.MFD_CLOEXEC | (os.MFD_HUGETLB if huge else 0))
    os.truncate(memory, MEMORY << 20)
    return memory


def copy_memory(source, target):
    """Only what isn't empty."""
    size, empty = 2 << 20, bytes(2 << 20)
    with mmap.mmap(target, MEMORY << 20) as new:
        for at in range(0, MEMORY << 20, size):
            if (page := os.pread(source, size, at)) != empty:
                new[at : at + size] = page


class Failed(Exception):
    pass


def field(screen):
    """How many pixels the field for the password is wide, whatever its size: from edge to edge, below its middle."""
    # Not up to the edges: a compositor leaves some pixels free if its scale doesn't divide the display's
    row = [screen.at(x, int(screen.height * 0.88) - 25) for x in range(10, screen.width - 10)]
    inside = [x for x, color in enumerate(row) if color != row[0]]
    return inside[-1] - inside[0] + 1 if inside else 0


def millimeters(vm):
    """How wide the display is for the kernel, which takes the whole centimeters of its EDID."""
    return int(vm.root("od -An -tu1 -j21 -N1 /sys/class/drm/card*-Virtual-1/edid")) * 10


class Screen:
    """What the virtual graphics card shows."""

    def __init__(self, path):
        self.path = path
        data = path.read_bytes()
        magic, size, _, self.pixels = data.split(b"\n", 3)
        assert magic == b"P6", magic
        self.width, self.height = map(int, size.split())
        # Not while the graphics card changes the size
        assert len(self.pixels) == self.width * self.height * 3, "a picture that isn't whole"

    def at(self, x, y):
        """The color at a place given in parts of the screen, or in pixels."""
        x = int(x * self.width) if isinstance(x, float) else x
        y = int(y * self.height) if isinstance(y, float) else y
        i = (y * self.width + x) * 3
        return tuple(self.pixels[i : i + 3])

    @functools.cached_property
    def colors(self):
        """How many pixels there are of each color."""
        size, found = self.width * 3, collections.Counter()
        # Python is slow for a million pixels, but most lines are the same as others, and many have only one color
        for line, times in collections.Counter(self.pixels[i : i + size] for i in range(0, len(self.pixels), size)).items():
            if line == line[:3] * self.width:
                found[tuple(line[:3])] += self.width * times
            else:
                for color, count in collections.Counter(zip(line[0::3], line[1::3], line[2::3])).items():
                    found[color] += count * times
        return found

    def count(self, color, tolerance=0):
        """How many pixels have this color."""
        if tolerance == 0:
            return self.colors[tuple(color)]
        return sum(n for c, n in self.colors.items() if all(abs(a - b) <= tolerance for a, b in zip(c, color)))


class Once:
    """What several threads need, made by the first one that asks for it."""

    def __init__(self, make):
        self.make, self.lock, self.made = make, threading.Lock(), {}

    def __call__(self, *key):
        with self.lock:
            future = self.made.get(key)
            if mine := future is None:
                future = self.made[key] = concurrent.futures.Future()
        if mine:
            try:
                future.set_result(self.make(*key))
            except BaseException as error:  # noqa: BLE001 - for everybody who waits for it
                future.set_exception(error)
        return future.result()


class Saved:
    """A running machine as it was at one moment. As many as needed can start from it, also at the same time."""

    def __init__(self, vm):
        self.hardware, self.dir, self.memory = vm.hardware, vm.dir, vm.memory_file


class VM:
    def __init__(self, name, backing=None, seed=False, start=None, saves=False, **hardware):
        """`start` is what `save` returned, with all of its hardware. `saves` says that this one is going to be saved."""
        self.name, self.backing, self.seed, self.start = name, backing, seed, start
        self.hardware = start.hardware if start else hardware
        self.set_hardware(**self.hardware)
        self.memory_file = new_memory() if saves else None
        self.dir = STATE / f"vm-{name}-{CHECKOUT}"
        self.disk = self.dir / "disk.qcow2"
        self.process = None
        self.chip = None
        self.qmp = None
        # What QEMU said, such as "RESET"
        self.events = []

    def set_hardware(self, cpus=2, disks=0, tpm=False, cards=("virtio-gpu-pci",)):
        """`disks` more of them, of 64 MB. `tpm` is one in software, from e2e/qemu-modules.sh if it isn't installed."""
        self.cpus, self.disks, self.tpm, self.cards = cpus, disks, tpm, cards

    def __enter__(self):
        try:
            self.boot()
        except BaseException:
            self.stop()
            raise
        return self

    def __exit__(self, *_):
        self.stop()

    def boot(self):
        backing = self.start.dir / "saved.qcow2" if self.start else self.backing or provision()
        shutil.rmtree(self.dir, ignore_errors=True)
        self.dir.mkdir(parents=True)
        run("qemu-img", "create", "-q", "-f", "qcow2", "-F", "qcow2", "-b", backing, self.disk, "20G")
        with contextlib.closing(socket.socket()) as s:
            s.bind(("127.0.0.1", 0))
            self.port = s.getsockname()[1]
        (self.dir / "port").write_text(str(self.port))
        args = [
            "qemu-system-x86_64", "-name", f"greetlock-{self.name}", "-machine", "q35,accel=kvm", "-cpu", "host",
            "-smp", self.cpus, "-m", MEMORY,
            # Nothing in here has to survive the VM
            "-drive", f"file={self.disk},if=none,id=system,discard=unmap,cache=unsafe",
            "-device", "virtio-blk-pci,drive=system,bootindex=1",
            "-netdev", f"user,id=net,hostfwd=tcp:127.0.0.1:{self.port}-:22", "-device", "virtio-net-pci,netdev=net",
            "-vga", "none", "-device", "virtio-keyboard-pci",
            "-device", "virtio-tablet-pci",
            "-display", "none", "-serial", f"file:{self.dir}/console.log",
            "-qmp", f"unix:{self.socket('qmp')},server=on,wait=off",
        ]
        if self.start and self.memory_file:
            # What it writes has to stay for others, but not in the memory that it starts from
            copy_memory(self.start.memory, self.memory_file)
        if file := self.memory_file or (self.start and self.start.memory):
            # Not shared: what the machine writes is only its own, and all of them read the rest from the same memory
            shared = "on" if self.memory_file else "off"
            # Nor does each need as much as it could take
            args += ["-object", f"memory-backend-file,id=ram,size={MEMORY}M,share={shared},reserve=off,"
                                f"mem-path=/proc/{os.getpid()}/fd/{file}",
                     "-machine", "memory-backend=ram"]
        if self.start:
            args += ["-incoming", "defer"]
        for index, card in enumerate(self.cards):
            size = "" if "xres=" in card else ",xres=1280,yres=800"
            args += ["-device", f"{card},id=card{index}{size}"]
            # The guest loses some of it each time a display is turned off and on, whoever does that
            args[-1] += ",max_hostmem=1G" if card.startswith("virtio-gpu") else ""
        if self.seed:
            seed = self.dir / "seed"
            seed.mkdir()
            (seed / "meta-data").write_text("instance-id: greetlock-e2e\nlocal-hostname: greetlock-e2e\n")
            (seed / "user-data").write_text(user_data(public_key()))
            iso = shutil.which("genisoimage") or shutil.which("mkisofs")
            run(iso, "-quiet", "-output", self.dir / "seed.iso", "-volid", "cidata", "-joliet", "-rock",
                seed / "user-data", seed / "meta-data")
            args += ["-drive", f"file={self.dir}/seed.iso,if=virtio,media=cdrom"]
        for index in range(self.disks):
            path = self.dir / f"disk{index}.img"
            if self.start:
                run("cp", "--reflink=auto", self.start.dir / path.name, path)
            else:
                run("truncate", "-s", "64M", path)
            args += ["-drive", f"file={path},if=none,id=disk{index},format=raw,cache=unsafe",
                     "-device", f"virtio-blk-pci,drive=disk{index},serial=disk{index}"]
        if self.tpm:
            args += self.start_tpm()
        # From e2e/qemu-modules.sh, where QEMU's graphics card isn't installed
        modules = {"QEMU_MODULE_DIR": str(STATE / "modules")} if (STATE / "modules").is_dir() else {}
        self.process = subprocess.Popen([str(a) for a in args], stdin=subprocess.DEVNULL, env=os.environ | modules)
        self.connect_qmp()
        if self.start:
            # The memory is there already, this is only the rest of the machine
            self.migrate("migrate-incoming", f"exec:cat {shlex.quote(str(self.start.dir / 'state'))}")
        self.wait_for("true", 180, 0.1)

    def migrate(self, command, uri):
        self.command("migrate-set-capabilities", capabilities=[{"capability": "x-ignore-shared", "state": True}])
        self.command(command, uri=uri)
        deadline = time.monotonic() + 30
        while (state := self.command("query-migrate")).get("status") != "completed":
            if state.get("status") == "failed" or time.monotonic() > deadline:
                raise Failed(f"{command}: {state}")
            time.sleep(0.01)

    def save(self):
        """Ends this machine. Others go on from here."""
        self.root("sync")
        self.disconnect()
        self.migrate("migrate", f"exec:cat > {shlex.quote(str(self.dir / 'state'))}")
        self.command("quit")
        self.process.wait(20)
        os.rename(self.disk, self.dir / "saved.qcow2")
        self.stop()
        return Saved(self)

    def start_tpm(self):
        state, control, own = self.dir / "tpm", self.socket("tpm"), STATE / "swtpm"
        state.mkdir()
        installed = shutil.which("swtpm")
        environment = {} if installed else {"LD_LIBRARY_PATH": f"{own}/lib:{own}/lib/swtpm"}
        self.chip = subprocess.Popen(
            [installed or own / "bin/swtpm", "socket", "--tpm2", "--tpmstate", f"dir={state}", "--ctrl",
             f"type=unixio,path={control}", "--flags", "startup-clear", "--log", f"file={self.dir}/tpm.log"],
            stdin=subprocess.DEVNULL, env=os.environ | environment)
        deadline = time.monotonic() + 5
        while not control.exists():
            if self.chip.poll() is not None or time.monotonic() > deadline:
                raise Failed("swtpm didn't start")
            time.sleep(0.02)
        return ["-chardev", f"socket,id=tpm,path={control}", "-tpmdev", "emulator,id=tpm0,chardev=tpm",
                "-device", "tpm-crb,tpmdev=tpm0"]

    @classmethod
    def attach(cls, name):
        """A VM that another process keeps running, see `up`."""
        vm = cls(name)
        vm.port = int((vm.dir / "port").read_text())
        vm.connect_qmp()
        return vm

    def detach(self):
        """QEMU talks to one at a time."""
        self.qmp.close()
        self.qmp_socket.close()

    def worked(self):
        """How long it has had a processor, in seconds."""
        fields = Path(f"/proc/{self.process.pid}/stat").read_text().rsplit(")", 1)[1].split() if self.process else [0] * 13
        return (int(fields[11]) + int(fields[12])) / os.sysconf("SC_CLK_TCK")

    def stop(self):
        if self.process and self.process.poll() is None:
            self.process.kill()
            self.process.wait()
        if self.chip:
            self.chip.kill()
            self.chip.wait()
        if self.process:
            self.disconnect()
            for kind in ["qmp", "tpm"]:
                self.socket(kind).unlink(missing_ok=True)
        self.disk.unlink(missing_ok=True)
        # Each is some megabytes, and what has to be looked at is a PNG
        for picture in self.dir.glob("*.ppm"):
            picture.unlink()

    def disconnect(self):
        subprocess.run([*self.ssh_command(), "-O", "exit", "arch@127.0.0.1"], capture_output=True)

    def is_over(self):
        return self.process is not None and self.process.poll() is not None

    def socket(self, kind):
        """Not in its own directory: a path to a socket has at most 107 characters."""
        return STATE / f"{self.port}.{kind}"

    # Commands

    def ssh_command(self):
        return [
            "ssh", "-i", str(KEY), "-p", str(self.port), "-o", "StrictHostKeyChecking=no",
            "-o", "UserKnownHostsFile=/dev/null", "-o", "LogLevel=ERROR", "-o", "IdentitiesOnly=yes",
            "-o", "ConnectTimeout=5", "-o", "ControlMaster=auto", "-o", f"ControlPath={self.socket('ssh')}",
            "-o", "ControlPersist=60",
        ]

    def sh(self, command, check=True, timeout=60, input=None):
        """Runs a command as the user of the image, who can use sudo. Returns what it printed."""
        result = subprocess.run([*self.ssh_command(), "arch@127.0.0.1", command], capture_output=True, text=True,
                                timeout=timeout, input=input)
        if check and result.returncode != 0:
            raise Failed(f"`{command}` exited with {result.returncode}: {result.stdout}{result.stderr}")
        return result.stdout.strip()

    def root(self, command, **kwargs):
        return self.sh(f"sudo bash -c {shlex.quote(command)}", **kwargs)

    def write(self, path, text, mode="644"):
        self.root(f"mkdir -p {shlex.quote(os.path.dirname(path))} && cat > {path} && chmod {mode} {path}", input=text)

    def put(self, local, remote, mode="755"):
        data = Path(local).read_bytes()
        command = f"mkdir -p {os.path.dirname(remote)}; rm -f {remote}; cat > {remote} && chmod {mode} {remote}"
        subprocess.run([*self.ssh_command(), "arch@127.0.0.1", f"sudo bash -c {shlex.quote(command)}"], check=True,
                       input=data)

    def put_library(self, name, source):
        """Compiles C to /opt/e2e/NAME.so."""
        library = self.dir / f"{name}.so"
        run("cc", "-shared", "-fPIC", "-x", "c", "-o", library, "-", input=source.encode())
        self.put(library, f"/opt/e2e/{name}.so")

    def get(self, remote, local):
        result = subprocess.run([*self.ssh_command(), "arch@127.0.0.1", f"sudo cat {shlex.quote(remote)}"], check=True,
                                capture_output=True)
        Path(local).write_bytes(result.stdout)

    def copies(self, text, pids):
        """How often root finds it in the memory of these processes."""
        self.write("/opt/e2e/read_memory.py", READ_MEMORY)
        return int(self.root(f"python3 -I /opt/e2e/read_memory.py {' '.join(map(str, pids))}", input=text))

    def wait_for(self, command, seconds=20, every=0.2):
        """Until the command succeeds."""
        deadline = time.monotonic() + seconds
        while True:
            with contextlib.suppress(subprocess.TimeoutExpired):
                if subprocess.run([*self.ssh_command(), "arch@127.0.0.1", f"sudo bash -c {shlex.quote(command)}"],
                                  capture_output=True, timeout=20).returncode == 0:
                    return
            if self.is_over():
                raise Failed(f"the VM exited, see {self.dir}/console.log")
            if time.monotonic() > deadline:
                raise Failed(f"`{command}` didn't succeed within {seconds} s")
            time.sleep(every)

    # Keyboard and screen

    def connect_qmp(self):
        deadline = time.monotonic() + 10
        while True:
            try:
                self.qmp_socket = socket.socket(socket.AF_UNIX)
                self.qmp_socket.connect(str(self.socket("qmp")))
                break
            except (FileNotFoundError, ConnectionRefusedError):
                if time.monotonic() > deadline or self.is_over():
                    raise Failed("QEMU didn't start") from None
                time.sleep(0.05)
        self.qmp = self.qmp_socket.makefile("rw")
        self.qmp.readline()
        self.command("qmp_capabilities")

    def command(self, name, **arguments):
        self.qmp.write(json.dumps({"execute": name, "arguments": arguments}) + "\n")
        self.qmp.flush()
        while True:
            answer = json.loads(self.qmp.readline())
            if "return" in answer:
                return answer["return"]
            if "error" in answer:
                raise Failed(f"{name}: {answer['error']['desc']}")
            self.events.append(answer.get("event"))

    def press(self, *keys):
        """Presses keys together, by QEMU's names for them."""
        events = [{"type": "key", "data": {"down": down, "key": {"type": "qcode", "data": key}}}
                  for down, some in [(True, keys), (False, keys[::-1])] for key in some]
        self.command("input-send-event", events=events)
        # The virtual keyboard drops what the machine hasn't taken when there are 64 of them
        time.sleep(0.015)

    def hold(self, key, seconds):
        """Holds a key down."""
        for down in [True, False]:
            data = {"down": down, "key": {"type": "qcode", "data": key}}
            self.command("input-send-event", events=[{"type": "key", "data": data}])
            time.sleep(seconds if down else 0.03)

    def type(self, text):
        for c in text:
            shift = c.isupper() or c in SHIFTED
            c = SHIFTED.get(c, c.lower())
            self.press(*(["shift"] if shift else []), KEYS.get(c, c))

    def click(self, x, y, button="left"):
        """At a place given in parts of the screen."""
        # The kernel says nothing about a place it is at already, and what has just started wouldn't know it
        for aside in [40, 0]:
            where = [("x", int(x * 0x7FFF) - aside), ("y", int(y * 0x7FFF))]
            events = [{"type": "abs", "data": {"axis": axis, "value": value}} for axis, value in where]
            self.command("input-send-event", events=events)
        for down in [True, False]:
            time.sleep(0.05)
            self.command("input-send-event", events=[{"type": "btn", "data": {"button": button, "down": down}}])

    def scroll(self, notches):
        """Turns the wheel: down, or up if it is negative."""
        button = "wheel-down" if notches > 0 else "wheel-up"
        for _ in range(abs(notches)):
            for down in [True, False]:
                self.command("input-send-event", events=[{"type": "btn", "data": {"button": button, "down": down}}])
            time.sleep(0.03)

    def screen(self, name="screen", card=0):
        path = self.dir / f"{name}.ppm"
        self.command("screendump", filename=str(path), device=f"card{card}")
        return Screen(path)

    def png(self, path):
        """A picture of the screen to look at."""
        self.command("screendump", filename=str(path), format="png")


if __name__ == "__main__":
    match sys.argv[1:]:
        case ["provision"]:
            provision()
        case ["version"]:
            print(image_version())
        case ["shell", name]:
            with VM(name) as machine:
                subprocess.run([*machine.ssh_command(), "arch@127.0.0.1"], check=False)
        case ["up", name]:
            with VM(name) as machine:
                # QEMU talks to one client at a time
                machine.detach()
                log("up")
                machine.process.wait()
        case _:
            sys.exit(__doc__)

"""What has to hold. Each test gets a desktop with nothing locked."""

import contextlib
import re
import shlex
import struct
import time
import zlib

import boot
from desktop import (
    BACKGROUND, COLORS, COMPOSITORS, FAILED, GREETERS, ROOT, SCALE, Failed, Reader, config, install_module,
)
from vm import READ_MEMORY, field, millimeters

ALL = []


def test(group, compositors=("sway",), prepare=None, idle=False):
    """Each has a machine of its own, with the desktop of alice on the screen. Or `prepare` gets one without. An `idle` one
    is there to see for a long time that nothing happens, and that needs no processor: it runs besides the others."""
    def register(function):
        function.group, function.compositors = group, compositors
        function.prepare, function.idle = prepare, idle
        ALL.append(function)
        return function

    return register


def nothing(_):
    pass


def expect(condition, otherwise):
    if not condition:
        raise Failed(otherwise)


# Every compositor


@test("lock", COMPOSITORS)
def locks_and_unlocks(d):
    started = time.monotonic()
    d.run("greetlock")
    expect(time.monotonic() - started < 4, "it took too long")
    for _ in range(10):
        d.assert_locked()
    d.vm.press("ret")
    d.vm.press("esc")
    time.sleep(0.5)
    d.assert_locked()
    d.unlock()
    d.vm.wait_for("! pgrep -x greetlock", 5)


@test("lock", COMPOSITORS)
def wrong_passwords_do_not_unlock(d):
    d.lock()
    for wrong in ["wrong", "alice-pas", "alice-passs", "bob-pass", "x" * 300]:
        d.enter(wrong)
        d.wait_for_failure()
    d.unlock()


@test("lock", COMPOSITORS)
def editing(d):
    d.lock()
    d.vm.type("xalice-pas")
    for key in ["backspace"] * 10:
        d.vm.press(key)
    d.vm.type("rubbish")
    d.vm.press("ctrl", "u")
    d.vm.type("more")
    d.vm.press("esc")
    d.vm.type("alice-passx")
    d.vm.press("backspace")
    d.vm.press("ret")
    d.wait_for_desktop()


@test("lock", COMPOSITORS)
def another_one_takes_over_after_a_crash(d):
    d.lock()
    for signal in ["KILL", "ABRT", "KILL"]:
        _, screen, _ = d.processes()
        d.vm.root(f"kill -{signal} {screen}")
        for _ in range(8):
            d.assert_locked()
        d.vm.wait_for(f"test $(pgrep -u alice -x greetlock | wc -l) = 3 && ! kill -0 {screen}", 10)
        d.wait_for_color(BACKGROUND)
    d.unlock()


@test("lock", COMPOSITORS)
def killing_everything_keeps_it_locked(d):
    d.lock()
    d.vm.root("pkill -KILL -x greetlock")
    time.sleep(0.5)
    for _ in range(5):
        d.assert_locked()
    d.vm.type("alice-pass\n")
    time.sleep(0.5)
    d.assert_locked()
    d.lock()
    d.wait_for_color(BACKGROUND)
    d.unlock()


@test("lock", COMPOSITORS)
def standby_locks_fast_and_again(d):
    d.run("setsid greetlock standby > /tmp/lock.log 2>&1 &")
    d.vm.wait_for("ls /run/user/1001/greetlock-*.sock")
    d.vm.wait_for("grep -q waiting /tmp/lock.log", 5)
    time.sleep(1.5)
    for _ in range(3):
        before = set(d.processes())
        d.lock()
        expect(before <= set(d.processes()), "it wasn't the waiting one that locked")
        d.unlock()
        d.vm.wait_for("test $(pgrep -u alice -x greetlock | wc -l) = 4", 10)
        time.sleep(1)
    d.vm.root("pkill -x greetlock")
    d.vm.wait_for("! pgrep -x greetlock", 5)


# Whatever happens to the processes, a locked screen can be unlocked again


def start_service(d):
    """The unit of dist/, as a desktop with systemd has it."""
    d.run("systemctl --user import-environment WAYLAND_DISPLAY XDG_CURRENT_DESKTOP LIBGL_ALWAYS_SOFTWARE; "
          "systemctl --user start greetlock-standby")
    d.vm.wait_for("ls /run/user/1001/greetlock-*.sock")
    time.sleep(1.5)


def lock_by_logind(d):
    d.run("loginctl lock-session")
    d.wait_for_color(BACKGROUND)
    d.assert_locked()


@test("service")
def a_restarted_service_goes_on_locking(d):
    config = d.vm.root("cat /etc/greetlock/config.toml")
    d.vm.write("/etc/greetlock/config.toml", config.replace("fade_out = { ms = 200 }", "fade_out = { ms = 1500 }"))
    start_service(d)
    lock_by_logind(d)
    d.run("systemctl --user restart greetlock-standby")
    # For longer than systemd starts one again that gives up at once
    time.sleep(8)
    d.assert_locked()
    d.unlock()
    lock_by_logind(d)
    # The same without anybody asking for it
    supervisor = d.run("systemctl --user show greetlock-standby -P MainPID")
    d.vm.root(f"kill -KILL {supervisor}")
    time.sleep(8)
    d.assert_locked()
    # While the old lock screen fades out nobody has the socket of the new one yet
    said = "journalctl -b -t greetlock -o cat | grep -c ' unlocked$'"
    before = int(d.vm.root(said))
    d.enter("alice-pass")
    d.vm.wait_for(f"test $({said}) -gt {before}", 10, 0.05)
    d.run("loginctl lock-session")
    time.sleep(3)
    d.assert_locked()
    d.wait_for_color(BACKGROUND)
    d.unlock()


@test("service")
def a_restarted_service_takes_over(d):
    """What the old one left on the screen dies, and only the new one can put something there that takes the password."""
    start_service(d)
    lock_by_logind(d)
    old = d.processes()
    d.run("systemctl --user restart greetlock-standby")
    time.sleep(3)
    left = [pid for pid in d.processes() if pid in old]
    d.vm.root(f"kill -KILL {' '.join(map(str, left))}")
    time.sleep(2)
    d.assert_locked()
    d.wait_for_color(BACKGROUND)
    d.unlock()


@test("service")
def the_service_takes_over_after_all_of_it_was_killed(d):
    """Nobody has the lock of the file any more, and only logind knows that the screen is locked."""
    start_service(d)
    expect(d.vm.screen().count(COLORS["alice"]), "it locked an unlocked screen when it started")
    lock_by_logind(d)
    old = d.processes()
    d.run("systemctl --user kill -s KILL greetlock-standby")
    d.vm.wait_for(f"! kill -0 {' '.join(map(str, old))} 2> /dev/null && pgrep -u alice -x greetlock", 15)
    d.assert_locked()
    d.wait_for_color(BACKGROUND)
    d.unlock()
    lock_by_logind(d)
    d.unlock()


@test("service")
def a_service_leaves_another_lock_screen_alone(d):
    """logind says that the screen is locked, and the compositor that somebody else did it."""
    d.lock()
    start_service(d)
    time.sleep(3)
    d.assert_locked()
    d.enter("alice-pass")
    time.sleep(3)
    # The service can't know that this wasn't a lock screen that died, so it may lock once more
    if not d.vm.screen().count(COLORS["alice"]):
        d.unlock()
    lock_by_logind(d)
    d.unlock()


@test("process")
def an_unreachable_compositor_is_tried_again(d):
    """The screen stays locked meanwhile, so somebody has to be there afterwards who can unlock it."""
    d.lock()
    d.vm.root("mv /run/user/1001/wayland-1 /run/user/1001/away")
    d.vm.root(f"kill -KILL {d.processes()[1]}")
    time.sleep(5)
    with d.relocked():
        d.vm.root("mv /run/user/1001/away /run/user/1001/wayland-1")
    expect(d.processes(), "nobody is left who could unlock it")
    d.assert_locked()
    d.unlock()


@test("process")
def nothing_stays_when_the_compositor_dies(d):
    for command in ["greetlock", "setsid greetlock standby > /tmp/lock.log 2>&1 & sleep 2; greetlock"]:
        d.start()
        d.lock(command)
        d.vm.root("pkill -KILL -u alice -x sway")
        d.vm.wait_for("! pgrep -u alice -x greetlock", 10)


# Ends the lock screen as if all was well, before it locked. Only it asks who it is for, not who started it
ENDS_EARLY = r"""
#include <fcntl.h>
#include <stdlib.h>
#include <pwd.h>
#include <unistd.h>
int getpwuid_r(uid_t uid, struct passwd *entry, char *buffer, size_t length, struct passwd **found) {
    int (*list)(struct passwd *, char *, size_t, struct passwd **) = getpwent_r;
    const char *once = getenv("E2E_ONCE");
    if (!once || open(once, O_CREAT | O_EXCL, 0600) >= 0) exit(0);
    setpwent();
    int error;
    while ((error = list(entry, buffer, length, found)) == 0 && entry->pw_uid != uid) {}
    endpwent();
    return error;
}
"""


@test("process")
def says_that_it_locked_only_if_it_did(d):
    """A library, such as a graphics driver, can end the process with the code that means success."""
    d.vm.put_library("ends_early", ENDS_EARLY)
    preload = "LD_PRELOAD=/opt/e2e/ends_early.so"
    for foreground in ["", " --foreground"]:
        code = d.run(f"{preload} greetlock{foreground} > /dev/null 2>&1; echo $?")
        seen = d.vm.screen().count(COLORS["alice"])
        expect(seen, "it did lock, so this shows nothing")
        expect(code != "0", f"`greetlock{foreground}` says that the screen was locked")
    # One time is no reason not to lock
    d.lock(f"E2E_ONCE=/tmp/once {preload} greetlock")
    d.unlock()


# Ends the lock screen when the compositor has locked the screen and it doesn't know yet, as a broken driver can when it
# prepares the surfaces. Seven times, which is more often than something that never worked is tried
ENDS_WHILE_ASKING = r"""
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <unistd.h>
struct wl_interface { const char *name; };
void *wl_proxy_marshal_array_flags(void *, unsigned, const struct wl_interface *, unsigned, unsigned, void *);
void *wl_proxy_get_display(void *);
int wl_display_flush(void *);
void *wl_proxy_marshal_array_constructor_versioned(void *proxy, unsigned opcode, void *args,
                                                   const struct wl_interface *interface, unsigned version) {
    if (interface && !strcmp(interface->name, "ext_session_lock_surface_v1")) {
        for (int i = 0; i < 7; i++) {
            char path[32];
            snprintf(path, sizeof path, "/tmp/ended-%d", i);
            if (open(path, O_CREAT | O_EXCL, 0600) < 0) continue;
            wl_display_flush(wl_proxy_get_display(proxy));
            usleep(300000);
            _exit(1);
        }
    }
    return wl_proxy_marshal_array_flags(proxy, opcode, interface, version, 0, args);
}
"""


@test("process")
def crashes_before_the_compositor_answers_are_not_the_end(d):
    """It may have locked the screen, and then somebody has to be there who can unlock it."""
    d.vm.put_library("ends_while_asking", ENDS_WHILE_ASKING)
    d.run("LD_PRELOAD=/opt/e2e/ends_while_asking.so greetlock > /dev/null 2>&1", check=False)
    expect(d.vm.root("ls /tmp/ended-* | wc -l", check=False) != "0", "it never crashed, so this shows nothing")
    d.assert_locked()
    expect(d.processes(), "the screen is locked, and nobody is left who could unlock it")
    d.unlock()


@test("process")
def locks_the_compositor_it_was_started_in(d):
    """Another one can have a socket of the same name somewhere else."""
    d.run("mkdir -m 700 /tmp/other; setsid env -u WAYLAND_DISPLAY -u DISPLAY -u SWAYSOCK XDG_RUNTIME_DIR=/tmp/other "
          "WLR_BACKENDS=headless WLR_LIBINPUT_NO_DEVICES=1 sway --config /dev/null > /tmp/other.log 2>&1 &")
    d.vm.wait_for("test -S /tmp/other/wayland-1")
    d.run("setsid greetlock standby > /tmp/lock.log 2>&1 &")
    d.vm.wait_for("ls /run/user/1001/greetlock-*.sock")
    time.sleep(1.5)
    d.run("WAYLAND_DISPLAY=/tmp/other/wayland-1 greetlock")
    seen = d.vm.screen()
    expect(seen.count(COLORS["alice"]) > seen.width * seen.height / 2, "it locked the other compositor")
    # That one lets nobody else lock it now
    code = d.run("WAYLAND_DISPLAY=/tmp/other/wayland-1 greetlock > /dev/null 2>&1; echo $?")
    expect(code != "0", "it isn't locked")
    d.vm.root("pkill -KILL -u alice -x greetlock")


# Security


# The displays go off when nobody is there. niri and cage have no way to do that
KEEPS_THEM_ON = ("niri", "cage")


def goes_off(d, ac=2, battery=2, more=""):
    """With so many seconds until then."""
    text = config().replace("[general]", f"[general]\ndisplay_off = {{ ac = {ac}, battery = {battery} }}")
    d.vm.write("/etc/greetlock/config.toml", text + more)


def is_lit(d):
    """What the kernel says."""
    return "On" in d.vm.root("cat /sys/class/drm/card*-Virtual-1/dpms")


def wait_until_lit(d, lit=True, seconds=8):
    """Returns how long it took."""
    started = time.monotonic()
    while is_lit(d) != lit:
        expect(time.monotonic() < started + seconds, f"the display is {'off' if lit else 'on'}")
        time.sleep(0.05)
    return time.monotonic() - started


def stays(d, lit, seconds):
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        expect(is_lit(d) == lit, f"the display went {'off' if lit else 'on'}")
        time.sleep(0.2)


@test("lock", COMPOSITORS)
def the_display_goes_off(d):
    goes_off(d)
    since = d.vm.root("date '+%F %T.%N'")
    d.lock()
    if d.compositor in KEEPS_THEM_ON:
        stays(d, True, 3.5)
        said = d.vm.root(f"journalctl -t greetlock -o cat --since '{since}' | grep -c wlr-output-power-management")
        expect(said == "1", f"it says {said} times that it can't")
        return d.unlock()
    # As long as somebody types or moves the mouse it stays on
    for step in range(5):
        d.vm.press("a")
        time.sleep(0.5)
        expect(is_lit(d), "it goes off while somebody types")
    for step in range(5):
        d.vm.click(0.1 + step / 20, 0.1, "right")
        time.sleep(0.5)
        expect(is_lit(d), "it goes off while somebody uses the mouse")
    d.vm.press("ctrl", "u")
    # Nothing turns it on by itself. What does that is not a part of the password
    for wake in [lambda: d.vm.press("x"), lambda: d.vm.press("ret"), lambda: d.vm.click(0.3, 0.3)]:
        wait_until_lit(d, False)
        stays(d, False, 1.2)
        wake()
        wait_until_lit(d, seconds=3)
        d.wait_for_color(BACKGROUND)
        d.assert_locked()
    d.vm.type("alice-pas")
    wait_until_lit(d, False)
    # Held down, it doesn't type once the display is on either
    d.vm.hold("s", 1.5)
    wait_until_lit(d, seconds=3)
    d.enter("s")
    d.wait_for_desktop()
    expect(is_lit(d), "the desktop is there, and the display is off")
    stays(d, True, 3)


@test("lock", COMPOSITORS)
def a_crash_leaves_no_display_off(d):
    if d.compositor in KEEPS_THEM_ON:
        return
    goes_off(d)
    d.lock()
    for signal in ["KILL", "ABRT"]:
        wait_until_lit(d, False)
        d.vm.root(f"kill -{signal} {d.processes()[1]}")
        wait_until_lit(d, seconds=5)
        d.wait_for_color(BACKGROUND)
        d.assert_locked()
    # Nobody is left to do it. The next one does
    wait_until_lit(d, False)
    d.vm.root("pkill -KILL -x greetlock")
    d.run("greetlock standby > /tmp/lock.log 2>&1 &")
    wait_until_lit(d, seconds=5)
    d.wait_for_color(BACKGROUND)
    d.assert_locked()
    d.unlock()
    d.vm.root("pkill -x greetlock")


@test("lock", COMPOSITORS)
def a_finger_unlocks_while_the_display_is_off(d):
    """There may be no frame before it is on, and nobody presses a key."""
    if d.compositor in KEEPS_THEM_ON:
        return
    goes_off(d)
    with_fingerprint(d)
    with Reader(d.vm) as reader:
        d.lock()
        reader.wait_for("VerifyStart")
        wait_until_lit(d, False)
        reader.say("signal 0 verify-no-match")
        wait_until_lit(d, seconds=3)
        d.wait_for_failure()
        reader.wait_for("VerifyStart", 2)
        wait_until_lit(d, False)
        started = time.monotonic()
        reader.say("signal 0 verify-match")
        d.vm.wait_for("! pgrep -x greetlock", 3, 0.05)
        wait_until_lit(d, seconds=3)
        print(f"unlocked and on after {time.monotonic() - started:.1f} s")
        d.wait_for_desktop()
        stays(d, True, 4)


@test("security")
def signals_do_not_unlock(d):
    d.lock()
    for signal in ["HUP", "INT", "USR1", "USR2", "ALRM", "PIPE", "TERM"]:
        d.vm.root(f"pkill -{signal} -x greetlock", check=False)
        time.sleep(0.4)
        d.assert_locked()
        if not d.processes():
            d.lock()
    d.vm.root("loginctl unlock-sessions")
    d.run("loginctl unlock-session", check=False)
    time.sleep(0.5)
    d.assert_locked()
    d.wait_for_color(BACKGROUND)
    d.unlock()


@test("security")
def memory_is_closed_to_the_user(d):
    d.lock()
    d.vm.type("hunter2hunter2")
    for pid in d.processes():
        for command in [
            f"dd if=/proc/{pid}/mem bs=1 count=1", f"cat /proc/{pid}/maps", f"cat /proc/{pid}/environ",
            f"ls /proc/{pid}/fd", f"gdb -p {pid} -batch -ex 'info registers' 2>&1 | grep -q '^rip'",
            f"timeout 2 strace -p {pid} 2>&1 | grep -q attached",
        ]:
            code = d.run(f"{command} > /dev/null 2>&1; echo $?")
            expect(code != "0", f"`{command}` worked")
    d.vm.press("esc")
    d.unlock()


@test("security")
def a_compositor_can_look_who_connects(d):
    """From the moment of the connection on: a compositor that only lets some programs lock may look right then."""
    d.run("timeout 5 strace -f -o /tmp/connects -e trace=prctl,connect greetlock --foreground", check=False)
    d.assert_locked()
    calls = d.vm.root("grep -E 'PR_SET_DUMPABLE|/wayland-' /tmp/connects").splitlines()
    connects = [i for i, call in enumerate(calls) if "/wayland-" in call]
    # Not even strace sees the address while the memory is closed
    expect(connects, f"it was closed while it connected: {calls}")
    for i in connects:
        expect("SUID_DUMP_USER" in calls[i - 1] and "SUID_DUMP_DISABLE" in calls[i + 1], f"{calls}")


def copies(d, text):
    """How often root finds it in the memory of greetlock."""
    return d.vm.copies(text, d.processes())


def can_hibernate(d):
    return d.vm.root("busctl call org.freedesktop.login1 /org/freedesktop/login1 org.freedesktop.login1.Manager "
                     "CanHibernate") != 's "na"'


@test("security")
def typed_passwords_do_not_stay_in_memory(d):
    expect(not can_hibernate(d), "this VM should not be able to hibernate")
    d.lock()
    expect(copies(d, "alice") > 0, "the memory can't be read at all")
    expect(copies(d, "kfhwqpzmtb") == 0, "it is there before it was typed")
    d.vm.type("kfhwqpzmtb")
    expect(copies(d, "kfhwqpzmtb") == 0, "root found it while typing")
    d.vm.press("ret")
    d.wait_for_failure()
    expect(copies(d, "kfhwqpzmtb") == 0, "a copy after it was checked")
    d.vm.type("qzjxkvbpwm")
    d.vm.press("esc")
    expect(copies(d, "qzjxkvbpwm") == 0, "a copy after it was deleted")
    d.unlock()


@contextlib.contextmanager
def hibernation(d):
    """Swap for all of the memory, and a kernel that would resume from it. At the moment the picture of the memory would
    be made, a script looks for what was typed instead, and whether a password is still checked, see `slow`."""
    d.vm.write("/opt/e2e/read_memory.py", READ_MEMORY)
    d.vm.write("/run/systemd/system/systemd-hibernate.service.d/test.conf", """[Service]
ExecStart=
ExecStart=/bin/sh -c '(echo kfhwqpzmtb | python3 -I /opt/e2e/read_memory.py $(pgrep -x greetlock); pgrep -xc sleep) > /tmp/new; mv /tmp/new /tmp/hibernated'
""")
    d.vm.root("truncate -s 4G /var/swap.img && losetup /dev/loop7 /var/swap.img && mkswap -q /dev/loop7 && "
              "swapon /dev/loop7 && echo 7:7 > /sys/power/resume && systemctl daemon-reload && rm -f /tmp/hibernated")
    try:
        expect(can_hibernate(d), "this VM can't hibernate")
        yield
    finally:
        d.vm.root("swapoff /dev/loop7; losetup -d /dev/loop7; echo 0:0 > /sys/power/resume; rm -rf /var/swap.img "
                  "/run/systemd/system/systemd-hibernate.service.d; systemctl daemon-reload", check=False)


def hibernate(d):
    """The password that was typed before must not get into the picture."""
    since = d.vm.root("date '+%F %T'")
    d.vm.root("systemctl hibernate")
    d.vm.wait_for("test -s /tmp/hibernated && ! systemctl is-active -q hibernate.target", 15)
    found, checks = d.vm.root("cat /tmp/hibernated").split()
    expect(found == "0", f"{found} copies would have been written to the disk")
    expect(checks == "0", "the password would have been written to the disk with who checks it")
    logind = d.vm.root(f"journalctl -b -u systemd-logind -o cat --since '{since}'")
    expect("timeout is reached" not in logind, "the machine waited longer than it had to")


@contextlib.contextmanager
def slow(d, service):
    """A module after pam_unix needs a moment, as one that asks a server does, and has what was typed for as long."""
    path = f"/etc/pam.d/{service}"
    good = d.vm.root(f"cat {path}")
    rest = "".join(f"{kind} include system-local-login\n" for kind in ["account", "password", "session"])
    d.vm.write(path, "auth required pam_unix.so nodelay\nauth required pam_exec.so quiet /usr/bin/sleep 3\n" + rest)
    try:
        yield
    finally:
        d.vm.write(path, good + "\n")


@test("security")
def hibernating_works_and_stores_no_password(d):
    with hibernation(d):
        d.lock()
        d.vm.type("kfhwqpzmtb")
        expect(copies(d, "kfhwqpzmtb") == 1, "it should be in memory once, or this finds nothing")
        hibernate(d)
        d.assert_locked()
        d.unlock()


@test("security")
def hibernating_does_not_wait_for_a_waiting_check(d):
    with hibernation(d):
        for when in ["key", "lock"]:
            start_check(d, when)
            d.lock()
            d.vm.type("kfhwqpzmtb")
            wait_for_pam(d, True)
            before, waited = counted(d), d.processes()[3]
            hibernate(d)
            expect(counted(d) == before, f"{when}: that counts as a wrong password")
            # Whoever wakes it up finds another one
            wait_for_pam(d, when == "lock")
            expect(waited not in d.processes(), f"{when}: it is still the one from before")
            d.assert_locked()
            d.unlock()


@test("security")
def hibernating_waits_for_who_checks(d):
    with hibernation(d):
        d.lock()
        with slow(d, "greetlock"):
            d.vm.type("kfhwqpzmtb")
            d.vm.press("ret")
            time.sleep(0.5)
            hibernate(d)
        d.assert_locked()
        d.unlock()


# Shuts down the connections to the system bus, as if the bus had ended them
CUT_BUS = """
import ctypes, os, socket, sys
libc = ctypes.CDLL(None)
handle = os.pidfd_open(int(sys.argv[1]))
found = 0
for number in os.listdir(f"/proc/{sys.argv[1]}/fd"):
    copy = libc.syscall(438, handle, int(number), 0)  # pidfd_getfd
    if copy < 0:
        continue
    try:
        connection = socket.socket(fileno=copy)
        if "system_bus_socket" in str(connection.getpeername()):
            connection.shutdown(socket.SHUT_RDWR)
            found += 1
    except OSError:
        pass
print(found)
"""


@test("bus")
def without_the_bus_for_a_moment_nothing_typed_is_stored(d):
    d.vm.write("/opt/e2e/cut_bus.py", CUT_BUS)
    held = "systemd-inhibit --list | grep -q 'greetlock.*sleep'"
    with hibernation(d):
        d.lock()
        d.vm.wait_for(held, 5)
        d.vm.type("qzjxkvbpwm")
        expect(copies(d, "qzjxkvbpwm") == 1, "it should be in memory once, or this finds nothing")
        cut = d.vm.root(f"python3 -I /opt/e2e/cut_bus.py {d.processes()[1]}")
        expect(cut != "0", "it had no connection")
        time.sleep(0.5)
        expect(copies(d, "qzjxkvbpwm") == 0, "it stays, and nobody would wipe it before the machine sleeps")
        # It is told again when that happens
        d.vm.wait_for(held, 10)
        d.vm.type("kfhwqpzmtb")
        hibernate(d)
        d.assert_locked()
        d.unlock()


# Sends signals to one connection, which look like the ones of logind that ask for a lock
FORGE = """
import dbus, sys
bus = dbus.SystemBus()
for _ in range(int(sys.argv[3])):
    signal = dbus.lowlevel.SignalMessage(sys.argv[2], "org.freedesktop.login1.Session", "Lock")
    signal.set_destination(sys.argv[1])
    bus.send_message(signal)
bus.flush()
"""


@test("bus")
def forged_signals_cost_nothing(d):
    d.vm.write("/opt/e2e/forge.py", FORGE)
    d.run("setsid greetlock standby > /tmp/lock.log 2>&1 &")
    d.vm.wait_for("ls /run/user/1001/greetlock-*.sock")
    time.sleep(1.5)
    watcher = d.processes()[1]
    name = d.vm.root(f"busctl --system list --no-legend | awk '$2 == {watcher} {{print $1}}'")
    session = d.run("busctl call org.freedesktop.login1 /org/freedesktop/login1 org.freedesktop.login1.Manager "
                    "GetSession s auto").split('"')[1]
    # What it says to the bus meanwhile
    d.vm.root(f"setsid -f strace -p {watcher} -e trace=sendmsg,sendto,write,writev -o /tmp/said < /dev/null > /dev/null 2>&1")
    time.sleep(0.5)
    forge = f"python3 -I /opt/e2e/forge.py {name} {session}"
    d.vm.root(f"runuser -u bob -- {forge} 300")
    time.sleep(1.5)
    said = int(d.vm.root("grep -c '^[a-z]*(' /tmp/said || true"))
    print(f"300 forged signals: it said {said} things to the bus")
    expect(d.vm.screen().count(COLORS["alice"]), "one of them locked the screen")
    expect(said < 10, f"it asked the bus {said} times because of 300 forged signals")
    d.run("loginctl lock-session")
    d.wait_for_color(BACKGROUND)
    d.assert_locked()
    d.unlock()


DENY = """<!DOCTYPE busconfig PUBLIC "-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN"
 "http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd">
<busconfig>
  <policy context="mandatory">
    <deny send_destination="org.freedesktop.login1" send_member="%s"/>
  </policy>
</busconfig>
"""


@contextlib.contextmanager
def logind_refuses(d, call):
    path, reload = "/etc/dbus-1/system.d/e2e.conf", "busctl call org.freedesktop.DBus / org.freedesktop.DBus ReloadConfig"
    d.vm.write(path, DENY % call)
    d.vm.root(reload)
    try:
        yield
    finally:
        d.vm.root(f"rm {path}; {reload}")


@test("bus")
def without_an_inhibitor_nothing_typed_is_stored(d):
    """logind only gives out so many. Then nobody would empty the field before the machine sleeps."""
    with hibernation(d):
        with logind_refuses(d, "Inhibit"):
            d.lock()
            time.sleep(1)
            d.vm.type("kfhwq")
            expect(copies(d, "kfhwq") == 0, "it is where hibernating writes it to the disk")
            expect(not can_hibernate(d), "it isn't where the kernel can't write it to the disk")
        d.vm.wait_for("systemd-inhibit --list | grep -q 'greetlock.*sleep'", 15)
        time.sleep(0.5)
        expect(can_hibernate(d), "what was typed keeps the machine from hibernating")
        d.vm.type("pzmtb")
        expect(copies(d, "kfhwqpzmtb") == 1, "what was typed before is lost")
        hibernate(d)
        d.assert_locked()
        d.unlock()


@test("bus")
def hears_that_the_machine_sleeps_without_an_inhibitor(d):
    """Too late for some, but nothing that was typed stays for the next time."""
    with hibernation(d), logind_refuses(d, "Inhibit"):
        # So little that it has to be in memory that is written to the disk
        d.lock("ulimit -l 0; greetlock")
        time.sleep(1)
        d.vm.type("kfhwqpzmtb")
        expect(copies(d, "kfhwqpzmtb") == 1, "it should be in memory once, or this finds nothing")
        d.vm.root("systemctl hibernate")
        d.vm.wait_for("test -s /tmp/hibernated && ! systemctl is-active -q hibernate.target", 15)
        expect(copies(d, "kfhwqpzmtb") == 0, "it is still there after the machine slept")
        d.unlock()


@test("bus")
def logind_learns_it_later(d):
    """The login screen shows a session that logind calls locked without asking for a password."""
    session = d.run("echo $XDG_SESSION_ID")

    def says(locked):
        return f"loginctl show-session {session} -p LockedHint | grep -q {'yes' if locked else 'no'}"

    with logind_refuses(d, "SetLockedHint"):
        d.lock()
        time.sleep(1)
        d.vm.root(says(False))
    d.vm.wait_for(says(True), 10)
    with logind_refuses(d, "SetLockedHint"):
        d.unlock()
        time.sleep(1)
        d.vm.root(says(True))
    d.vm.wait_for(says(False), 10)
    # Only the last word counts
    d.lock()
    d.vm.wait_for(says(True), 5)
    d.unlock()
    d.vm.wait_for(says(False), 5)


@test("security")
def says_when_a_password_may_be_swapped(d):
    """Which is no reason not to take it."""
    d.lock("ulimit -l 0; greetlock")
    d.vm.type("x")
    d.vm.press("esc")
    d.unlock()
    expect("swap" in d.vm.root("journalctl -b -t greetlock -o cat"), "it says nothing about it")


@test("security")
def crashes_leave_no_core(d):
    d.vm.root("ulimit -c unlimited; echo '/tmp/core.%p' > /proc/sys/kernel/core_pattern")
    d.lock()
    d.vm.type("hunter2")
    d.crash("ABRT")
    expect(d.vm.root("ls /tmp/core.* 2>/dev/null", check=False) == "", "there is a core")
    d.unlock()


@test("security")
def without_pam_nobody_gets_in(d):
    d.lock()
    pam = d.processes()[2]
    d.vm.root(f"kill -KILL {pam}")
    d.assert_locked()
    d.vm.wait_for(f"test $(pgrep -u alice -x greetlock | wc -l) = 3 && ! kill -0 {pam}", 10)
    d.wait_for_color(BACKGROUND)
    d.enter("wrong")
    d.wait_for_failure()
    # In the middle of a check
    d.enter("alice-pas")
    d.vm.root(f"kill -KILL {d.processes()[2]}")
    time.sleep(1)
    d.assert_locked()
    d.wait_for_color(BACKGROUND)
    d.unlock()


@test("security")
def there_is_only_one(d):
    d.lock()
    first = d.processes()
    failed = d.run("greetlock; echo $?")
    expect(failed.startswith("1"), f"a second one claims to have locked: {failed}")
    expect(d.processes() == first, "the first one is gone")
    d.assert_locked()
    d.unlock()


@test("security")
def the_config_belongs_to_root(d):
    d.run("mkdir -p ~/.config/greetlock; echo '[lock]\npam_service = \"evil\"' > ~/.config/greetlock/config.toml")
    code = d.run("echo x >> /etc/greetlock/config.toml; echo $?", check=False)
    expect(code.endswith("1") or "denied" in code, code)
    d.lock()
    d.enter("wrong")
    d.wait_for_failure()
    d.unlock()


# Whatever is wrong, it locks


def with_config(d, text):
    d.vm.write("/etc/greetlock/config.toml", text)


@test("robust")
def broken_config(d):
    good = d.vm.root("cat /etc/greetlock/config.toml")
    try:
        for bad in ["[general", "", "[[input]]\nwidth = -5\nheight = 0\nfont_size = 0", "[lock]\npam_service = \"no-such\"",
                    "[[label]]\ntext = \"x\"\nsize = 1e30", "[[background]]\npath = \"/nonexistent.png\"",
                    "[[background]]\npath = \"/dev/zero\""]:
            with_config(d, bad)
            d.lock()
            d.unlock()
        d.vm.root("rm /etc/greetlock/config.toml")
        d.lock()
        d.unlock()
    finally:
        with_config(d, good)


@test("robust")
def without_a_gpu(d):
    good = d.vm.root("cat /etc/greetlock/config.toml")
    d.lock("__EGL_VENDOR_LIBRARY_FILENAMES=/dev/null greetlock")
    d.wait_for_color(BACKGROUND)
    expect("without the GPU" in d.vm.root("journalctl -b -t greetlock -o cat"), "it did find a GPU")
    d.enter("wrong")
    d.wait_for_failure()
    d.unlock()
    try:
        with_config(d, good.replace('renderer = "auto"', 'renderer = "cpu"'))
        d.lock()
        d.unlock()
    finally:
        with_config(d, good)


@test("robust")
def outputs_come_and_go(d):
    d.lock()
    for change in ["scale 1.5", "scale 2", "transform 90", "transform normal", "scale 1", "disable", "enable"]:
        d.run(f"swaymsg 'output Virtual-1 {change}'")
        if change != "disable":
            d.wait_for_color(BACKGROUND)
        for _ in range(4):
            d.assert_locked()
    d.enter("wrong")
    d.wait_for_failure()
    d.unlock()


@test("robust")
def as_large_as_in_reality(d):
    """The field of 500 is 10 cm wide, and stays so whatever scale the desktop has."""
    good = d.vm.root("cat /etc/greetlock/config.toml")
    with_config(d, good.replace(SCALE.strip(), ""))
    d.run("swaymsg 'output Virtual-1 scale 1'")
    d.lock()
    d.wait_for_color(BACKGROUND)
    expected = 100 / millimeters(d.vm) * d.vm.screen().width
    for scale in [1, 1.4, 2, 3]:
        d.run(f"swaymsg 'output Virtual-1 scale {scale}'")
        time.sleep(0.5)
        d.assert_locked()
        found = field(d.vm.screen())
        expect(abs(found - expected) <= 3, f"{found} pixels instead of {expected:.0f} at scale {scale}")
    d.unlock()


@test("robust")
def several_outputs(d):
    d.environment = "WLR_BACKENDS=drm,libinput,headless WLR_HEADLESS_OUTPUTS=1"
    try:
        d.start()
        size = d.output("HEADLESS-1")
        expect(size.count(COLORS["alice"]) > size.width * size.height / 2, "the second output isn't used")

        def is_covered(name):
            screen = d.output(name)
            seen = screen.count(COLORS["alice"], 40)
            expect(not seen, f"{seen} pixels of the desktop are visible on {name}")
            return screen.count(BACKGROUND) > screen.width * screen.height / 2

        d.lock()
        expect(is_covered("HEADLESS-1"), "there is no lock screen on the second output")
        # One more while it is locked. Before greetlock draws there the compositor has to keep it blank
        d.run("swaymsg create_output")
        deadline = time.monotonic() + 5
        while not is_covered("HEADLESS-2"):
            expect(time.monotonic() < deadline, "there is no lock screen on the new output")
        # The first ones go, and with the last one the keyboard still works
        d.run("swaymsg output HEADLESS-1 unplug")
        d.run("swaymsg output HEADLESS-2 disable")
        d.assert_locked()
        d.enter("wrong")
        d.wait_for_failure()
        d.unlock()
    finally:
        d.environment = ""


@test("robust")
def displays_change_in_standby(d):
    """What was made ready for them is for another size then, or for one that is gone."""
    d.environment = "WLR_BACKENDS=drm,libinput,headless WLR_HEADLESS_OUTPUTS=1"
    try:
        d.start()
        d.run("setsid greetlock standby > /tmp/lock.log 2>&1 &")
        d.vm.wait_for("ls /run/user/1001/greetlock-*.sock")
        time.sleep(1.5)
        waiting = set(d.processes())
        d.run("swaymsg create_output")
        d.run("swaymsg 'output HEADLESS-1 mode --custom 1000x700 scale 1.25'")
        d.run("swaymsg 'output Virtual-1 scale 1.5 transform 90'")
        time.sleep(1)

        def locks(*names):
            d.lock()
            for name in names:
                screen = d.output(name)
                expect(not screen.count(COLORS["alice"], 40), f"the desktop is visible on {name}")
                covered = screen.count(BACKGROUND) / (screen.width * screen.height)
                expect(covered > 0.5, f"{covered:.0%} of {name} is the lock screen")
            d.unlock()
            time.sleep(1.5)

        locks("Virtual-1", "HEADLESS-1", "HEADLESS-2")
        expect(waiting & set(d.processes()), "it wasn't the waiting one that locked")
        d.run("swaymsg 'output HEADLESS-1 unplug'")
        d.run("swaymsg 'output HEADLESS-2 disable'")
        time.sleep(1)
        locks("Virtual-1")
        d.vm.root("pkill -x greetlock")
    finally:
        d.environment = ""


@test("robust")
def a_monitor_that_goes_off(d):
    """In the middle of the fade, as when an idle daemon locks and turns it off at once. What it shows first when it
    wakes up is the last frame it got, which must not have the desktop in it."""
    config = d.vm.root("cat /etc/greetlock/config.toml")
    d.vm.write("/etc/greetlock/config.toml", re.sub(r"\nfade_in = .*", "\nfade_in = { ms = 2000 }", config))
    d.run("greetlock > /dev/null 2>&1 &")
    time.sleep(1)
    d.run("swaymsg 'output * power off'")
    time.sleep(3)
    # So that nothing else can come after it
    screen = d.processes()[-2]
    d.vm.root(f"kill -STOP {screen}")
    d.run("swaymsg 'output * power on'")
    for _ in range(10):
        time.sleep(0.1)
        red, _, _ = d.vm.screen().at(0.05, 0.6)
        expect(red < 40, f"the desktop is still there, {red} of its red")
    d.vm.root(f"kill -CONT {screen}")
    d.wait_for_color(BACKGROUND)
    d.unlock()


@test("robust")
def returns_once_it_is_shown(d):
    """Also when the compositor is slow: its answer to the last frame of the fade is the one that counts, whenever that
    frame was handed over. Without it there is only a timeout, 1.5 s after the fade."""
    d.run("swaymsg 'output Virtual-1 mode --custom 1280x800@8Hz'")
    time.sleep(1)
    d.run("setsid greetlock standby > /tmp/lock.log 2>&1 &")
    d.vm.wait_for("ls /run/user/1001/greetlock-*.sock")
    time.sleep(1.5)
    for _ in range(3):
        took = int(d.run("start=$(date +%s%3N); greetlock; echo $(($(date +%s%3N) - start))"))
        expect(took < 1300, f"it took {took} ms")
        d.assert_locked()
        d.unlock()
        d.vm.wait_for("test $(pgrep -u alice -x greetlock | wc -l) = 4", 10)
        time.sleep(1)
    d.vm.root("pkill -x greetlock")
    d.run("swaymsg reload")
    d.vm.wait_for("! pgrep -x greetlock", 5)


@test("robust")
def says_when_it_did_not_work(d):
    """Who runs it before a suspend has to know."""
    config = d.vm.root("cat /etc/greetlock/config.toml")
    d.vm.write("/etc/greetlock/config.toml", re.sub(r"\nfade_in = .*", "\nfade_in = { ms = 5000 }", config))
    d.run("(greetlock; echo $? > /tmp/code) > /dev/null 2>&1 &")
    time.sleep(1.5)
    first, *others = d.processes()
    d.vm.root(f"rm -f /tmp/code; kill -KILL {' '.join(map(str, others))}")
    d.vm.wait_for("test -s /tmp/code")
    expect(d.vm.root("cat /tmp/code") != "0", "it says that the screen is locked")


@test("robust")
def locks_without_an_output(d):
    d.run("swaymsg 'output Virtual-1 disable'")
    d.run("(sleep 1; greetlock) > /dev/null 2>&1 &")
    time.sleep(3)
    d.run("swaymsg 'output Virtual-1 enable'")
    d.wait_for_color(BACKGROUND)
    d.assert_locked()
    d.unlock()


@test("robust")
def every_fade_hides_the_desktop(d):
    good = d.vm.root("cat /etc/greetlock/config.toml")
    try:
        for fade in ["none", "compositor", "capture"]:
            with_config(d, good.replace('fade = "capture"', f'fade = "{fade}"'))
            d.lock()
            for _ in range(5):
                d.assert_locked()
            d.unlock()
    finally:
        with_config(d, good)


@test("robust")
def blur_of_the_desktop(d):
    good = d.vm.root("cat /etc/greetlock/config.toml")
    try:
        with_config(d, good.replace('color = "#1e1f29"', 'path = "screenshot"\nblur = { passes = 3, brightness = 0.3 }'))
        d.run("greetlock")
        time.sleep(0.3)
        red, green, blue = d.vm.screen().at(0.1, 0.6)
        expect(red > 40 and green < 40 and blue > 40, f"no blurred desktop, but {red, green, blue}")
        expect(red < 200, "it isn't darkened")
        d.unlock()
    finally:
        with_config(d, good)


# Ways in


# When PAM starts, see the README
START_CHECK = ("enter", "key", "lock")


@contextlib.contextmanager
def with_pam(d, rules):
    """PAM's list for the lock screen."""
    good = d.vm.root("cat /etc/pam.d/greetlock")
    d.vm.write("/etc/pam.d/greetlock", rules)
    try:
        yield
    finally:
        d.vm.write("/etc/pam.d/greetlock", good + "\n")


def start_check(d, when):
    text = d.vm.root("cat /etc/greetlock/config.toml")
    with_config(d, re.sub(r'start_check = "\w+"', f'start_check = "{when}"', text))


def wait_for_pam(d, waits, seconds=5):
    """Whether a conversation with PAM is there, which is a process of its own. Without a password it waits for one."""
    d.vm.wait_for(f"test $(pgrep -u {d.user} -x greetlock | wc -l) = {4 if waits else 3}", seconds)


@test("auth")
def pam_asks_for_a_code(d):
    install_module(d.vm)
    # With something to say before the first question, as well as before the second one
    with with_pam(d, "auth optional pam_echo.so Hello\nauth required pam_unix.so\nauth required pam_question.so\n"):
        for when in START_CHECK:
            start_check(d, when)
            d.lock()
            d.enter("alice-pass")
            time.sleep(1)
            d.vm.png(d.vm.dir / f"question-{when}.png")
            d.enter("654321")
            d.wait_for_failure()
            time.sleep(0.5)
            # The next attempt starts with the password again, and a wrong one isn't good enough with the right code
            for password in ["wrong", "123456"]:
                d.enter(password)
                time.sleep(1)
                d.enter("123456")
                d.wait_for_failure()
                time.sleep(0.5)
            d.enter("alice-pass")
            time.sleep(1)
            d.assert_locked()
            d.enter("123456")
            d.wait_for_desktop()


@test("auth")
def pam_starts_when_the_config_says(d):
    for when in START_CHECK:
        start_check(d, when)
        d.lock()
        time.sleep(0.5)
        wait_for_pam(d, when == "lock")
        d.vm.press("a")
        time.sleep(0.5)
        wait_for_pam(d, when != "enter")
        for delete in ["backspace", "esc"]:
            d.vm.press(delete)
            time.sleep(0.5)
            wait_for_pam(d, when == "lock")
            d.vm.type("ab" if delete == "backspace" else "c")
            wait_for_pam(d, when != "enter")
            d.vm.press("ctrl", "u")
            wait_for_pam(d, when == "lock")
        # Somebody else is asked by their own lock screen. PAM isn't, until it is about this user again
        for _ in range(2):
            d.vm.press("down")
            wait_for_pam(d, False)
            d.vm.press("esc")
            wait_for_pam(d, when == "lock")
        d.assert_locked()
        d.enter("wrong")
        d.wait_for_failure()
        wait_for_pam(d, when == "lock")
        d.unlock()


def counted(d):
    """How many wrong passwords pam_faillock knows of."""
    return int(d.vm.root("faillock --user alice | grep -c ' V$'; true"))


@contextlib.contextmanager
def faillock(d, unlock_time):
    """As Arch has it: after three wrong passwords none is good enough for a while."""
    d.vm.write("/etc/security/faillock.conf", f"deny = 3\nunlock_time = {unlock_time}\nnodelay\n")
    d.vm.root("faillock --user alice --reset")
    try:
        yield
    finally:
        d.vm.write("/etc/security/faillock.conf", "deny = 0\nnodelay\n")
        d.vm.root("faillock --user alice --reset")


def wrong_with_sudo(d, times):
    """Somewhere else, but it is the same count."""
    before = counted(d)
    for _ in range(times):
        d.run("echo wrong | sudo -k -S true", check=False)
    expect(counted(d) == before + times, f"sudo counted {counted(d) - before} instead of {times}")


@test("auth")
def only_answers_are_counted(d):
    """A conversation that nobody has answered may end in any way: it is no wrong password."""
    with faillock(d, 600):
        for when in START_CHECK:
            start_check(d, when)
            d.lock()
            for end in ["esc", "down", "kill"]:
                d.vm.press("a")
                time.sleep(0.4)
                match end:
                    case "kill":
                        d.crash()
                    case key:
                        d.vm.press(key)
                        time.sleep(0.2)
                        d.vm.press("esc")
                time.sleep(0.4)
                expect(counted(d) == 0, f"{when}: {end} counts as a wrong password")
            d.vm.press("ctrl", "u")
            # Each wrong one counts once, also while PAM waits for the next
            for wrong in [1, 2]:
                d.enter("wrong")
                d.wait_for_failure()
                time.sleep(1)
                expect(counted(d) == wrong, f"{when}: {counted(d)} instead of {wrong}")
            d.unlock()
            expect(counted(d) == 0, f"{when}: the right one doesn't end the count")
            d.vm.wait_for("! pgrep -x greetlock", 5)


@test("auth")
def wrong_passwords_elsewhere_count(d):
    """Also those from after PAM has started."""
    with faillock(d, 600):
        for when in START_CHECK:
            start_check(d, when)
            d.lock()
            d.vm.type("alice-pas")
            time.sleep(0.5)
            wrong_with_sudo(d, 3)
            d.enter("s")
            d.wait_for_failure()
            d.vm.root("faillock --user alice --reset")
            time.sleep(1)
            # What is there now began before that, at most a moment ago
            d.vm.press("esc")
            if when == "lock":
                d.enter("alice-pass")
                d.wait_for_failure()
                time.sleep(1)
            d.unlock()


@test("auth", idle=True)
def an_old_check_starts_over(d):
    """The account was locked when PAM started, and isn't any more. pam_faillock looks when it starts, and would refuse
    the right password now."""
    with faillock(d, 40):
        start_check(d, "lock")
        wrong_with_sudo(d, 3)
        d.lock()
        wait_for_pam(d, True)
        first = d.processes()[3]
        time.sleep(62)
        expect(d.processes()[3] == first, "it started over, and nobody was there")
        d.vm.type("alice-pas")
        time.sleep(0.5)
        expect(d.processes()[3] != first, "it is still the old one")
        d.enter("s")
        d.wait_for_desktop()


@test("auth")
def a_reader_in_the_list_of_pam(d):
    """pam_fprintd, the real one, before the password. It asks nothing, and gives up after some time."""
    own = d.vm.root("cat /etc/pam.d/greetlock")
    with with_pam(d, f"auth sufficient pam_fprintd.so timeout=4\n{own}\n"), Reader(d.vm) as reader:
        scans = 0

        def starts(within=3):
            nonlocal scans
            scans += 1
            d.vm.wait_for(f"test $(grep -c '^VerifyStart' /tmp/fprintd.log) = {scans}", within)

        def nothing(seconds=1.5):
            time.sleep(seconds)
            found = int(d.vm.root("grep -c '^VerifyStart' /tmp/fprintd.log; true"))
            expect(found == scans, "the reader waits for a finger too early")
            d.assert_locked()

        # At Enter
        start_check(d, "enter")
        d.lock()
        d.vm.press("x")
        nothing()
        d.vm.press("ret")
        starts()
        reader.say("signal 0 verify-match")
        d.wait_for_desktop()

        # With the first key. It unlocks with Enter, or the rest of the password would go to the desktop
        start_check(d, "key")
        d.lock()
        nothing()
        d.vm.press("x")
        starts()
        reader.say("signal 0 verify-match")
        time.sleep(1.5)
        d.assert_locked()
        d.vm.png(d.vm.dir / "finger.png")
        d.vm.press("ret")
        d.wait_for_desktop()
        # The reader is free again for the next one
        d.lock()
        for _ in range(2):
            d.vm.press("x")
            starts()
            d.vm.press("backspace")
            wait_for_pam(d, False)
        reader.say("signal 0 verify-match")
        time.sleep(1)
        d.assert_locked()
        # The password comes while it still waits for a finger, and counts after that
        d.vm.type("alice-pass")
        starts()
        d.vm.press("ret")
        d.wait_for_desktop()

        # From the lock on. Nobody has to touch the keyboard
        start_check(d, "lock")
        d.lock()
        starts()
        reader.say("signal 0 verify-match")
        d.wait_for_desktop()
        # It gives up, and that is no error
        d.lock()
        starts()
        time.sleep(5)
        screen = d.vm.screen()
        expect(screen.count(FAILED) == 0, "an error without anybody there")
        d.unlock()
        expect("refused" not in d.vm.root("cat /tmp/fprintd.log"), "the reader was still taken")


@test("auth")
def a_list_of_pam_that_never_asks(d):
    """As for a user without a password, or a token that is plugged in."""
    with with_pam(d, "auth sufficient pam_permit.so\n"):
        for when in ["enter", "key"]:
            start_check(d, when)
            d.lock()
            time.sleep(1)
            d.assert_locked()
            d.vm.type("whatever")
            time.sleep(1)
            # Nothing that somebody types gets to the desktop
            d.assert_locked()
            d.vm.press("ret")
            d.wait_for_desktop()
        # Whoever wants this gets it: the README says so
        start_check(d, "lock")
        d.run("greetlock")
        d.wait_for_desktop()
        d.vm.wait_for("! pgrep -x greetlock", 5)


@test("auth")
def a_waiting_check_does_not_keep_the_display_on(d):
    goes_off(d, 2, 2)
    for when in ["key", "lock"]:
        start_check(d, when)
        d.lock()
        if when == "key":
            d.vm.press("x")
        wait_for_pam(d, True)
        wait_until_lit(d, False)
        stays(d, False, 2)
        wait_for_pam(d, True)
        d.vm.press("y")
        wait_until_lit(d)
        d.vm.press("esc")
        d.unlock()


@test("auth")
def unlocks_while_nobody_may_log_in(d):
    """As in the last minutes before a planned shutdown: that is about new sessions, not about the one that is open."""
    d.lock()
    d.vm.write("/run/nologin", "The system is going down\n")
    try:
        d.enter("wrong")
        d.wait_for_failure()
        d.assert_locked()
        time.sleep(0.5)
        d.unlock()
    finally:
        d.vm.root("rm /run/nologin")


@test("auth")
def logind_can_lock(d):
    d.run("setsid greetlock standby > /tmp/lock.log 2>&1 &")
    d.vm.wait_for("ls /run/user/1001/greetlock-*.sock")
    time.sleep(1.5)
    d.run("loginctl lock-session")
    d.wait_for_color(BACKGROUND)
    d.assert_locked()
    session = d.run("echo $XDG_SESSION_ID")
    d.vm.wait_for(f"loginctl show-session {session} -p LockedHint | grep -q yes", 5)
    d.unlock()
    d.vm.wait_for(f"loginctl show-session {session} -p LockedHint | grep -q no", 5)
    # The waiting one died: the next one is there already
    time.sleep(1)
    _, watcher, waiting, _ = d.processes()
    d.vm.root(f"kill -KILL {waiting}")
    d.lock()
    d.unlock()
    # So is what listens to logind
    d.vm.root(f"kill -KILL {watcher}")
    time.sleep(2)
    d.run("loginctl lock-session")
    d.wait_for_color(BACKGROUND)
    d.unlock()
    d.vm.root("pkill -x greetlock")


@test("auth")
def no_request_of_logind_is_lost(d):
    """Also not one that comes while the last lock screen fades out, or right after it."""
    config = d.vm.root("cat /etc/greetlock/config.toml")
    d.vm.write("/etc/greetlock/config.toml", config.replace("fade_out = { ms = 200 }", "fade_out = { ms = 1500 }"))
    d.run("setsid greetlock standby > /tmp/lock.log 2>&1 &")
    d.vm.wait_for("ls /run/user/1001/greetlock-*.sock")
    time.sleep(1.5)
    d.lock()
    for delay in [0.7, 1.4, 1.6, 1.8]:
        d.enter("alice-pass")
        d.vm.wait_for("tail -n 1 /tmp/lock.log | grep -q unlocked", 10, 0.05)
        time.sleep(delay)
        d.run("loginctl lock-session")
        time.sleep(3)
        d.assert_locked()
        d.wait_for_color(BACKGROUND)


def with_fingerprint(d):
    d.vm.write("/etc/greetlock/config.toml",
               d.vm.root("cat /etc/greetlock/config.toml").replace("fingerprint = false", "fingerprint = true"))


@test("auth")
def a_finger_unlocks(d):
    with_fingerprint(d)
    with Reader(d.vm) as reader:
        d.lock()
        reader.wait_for("VerifyStart")
        reader.say("signal 0 verify-retry-scan")
        reader.say("signal 0 verify-no-match")
        d.wait_for_failure()
        reader.wait_for("VerifyStart", 2)
        reader.say("signal 0 verify-match")
        d.wait_for_desktop()
        # The password works as well, and lets go of the reader for the next time
        d.lock()
        reader.wait_for("VerifyStart", 3)
        d.unlock()
        d.lock()
        reader.wait_for("VerifyStart", 4)
        # After four wrong ones only the password is left
        for scan in range(4):
            reader.wait_for("VerifyStart", 4 + scan)
            reader.say("signal 0 verify-no-match")
            d.wait_for_failure()
        reader.say("signal 0 verify-match")
        time.sleep(1)
        d.assert_locked()
        d.unlock()


@test("auth")
def the_display_stays_on_while_it_is_checked(d):
    goes_off(d, 2, 2)
    with slow(d, "greetlock"):
        d.lock()
        d.enter("wrong")
        stays(d, True, 2.7)
        d.wait_for_failure()
        wait_until_lit(d, False)
        d.vm.press("x")
        wait_until_lit(d)
        d.unlock()


@test("auth")
def only_the_own_scan_unlocks(d):
    with_fingerprint(d)
    with Reader(d.vm) as reader:
        # Somebody else's scan ends while the lock screen waits for the reader
        reader.say("busy")
        d.lock()
        reader.wait_for("Claim .* refused")
        reader.say("signal 0 verify-match")
        reader.wait_for("VerifyStatus verify-match")
        reader.say("free")
        reader.wait_for("VerifyStart")
        time.sleep(1)
        d.assert_locked()
        # Another reader
        reader.say("signal 1 verify-match")
        # Another program, which claims to be fprintd
        path = "/net/reactivated/Fprint/Device/0"
        d.run(f"busctl --system emit {path} net.reactivated.Fprint.Device VerifyStatus sb verify-match true", check=False)
        d.vm.root(f"busctl --system emit {path} net.reactivated.Fprint.Device VerifyStatus sb verify-match true")
        time.sleep(1)
        d.assert_locked()
        reader.say("signal 0 verify-match")
        d.wait_for_desktop()


@test("auth")
def the_waiting_one_follows_the_config(d):
    d.run("setsid greetlock standby > /tmp/lock.log 2>&1 &")
    d.vm.wait_for("ls /run/user/1001/greetlock-*.sock")
    time.sleep(1.5)
    config = d.vm.root("cat /etc/greetlock/config.toml")
    d.vm.write("/etc/greetlock/config.toml", config.replace("#1e1f29", "#204060"))
    time.sleep(1.5)
    d.lock()
    d.wait_for_color((0x20, 0x40, 0x60))
    d.unlock()


# The login screen


@contextlib.contextmanager
def greeter_of(d):
    """`d.compositor`, or none, for the login screen, and sway for the desktop."""
    compositor, original = d.compositor, d.greeter
    d.compositor, d.greeter_name = "sway", compositor
    d.greeter = lambda: original(compositor)
    d.vm.root("rm -f /var/lib/greetlock/state.toml")
    try:
        d.start(login=False)
        yield
    finally:
        d.greeter, d.compositor = original, compositor


@test("greeter", GREETERS, prepare=nothing)
def logs_in(d):
    with greeter_of(d):
        d.enter("wrong")
        d.wait_for_failure()
        time.sleep(0.5)
        d.enter("alice-pass")
        d.wait_for_desktop()
        d.wait_for_agent()
        expect(d.run("id -un; echo $XDG_CURRENT_DESKTOP $XDG_SESSION_TYPE") == "alice\ne2e wayland", "the session is wrong")
        expect('user = "alice"' in d.vm.root("cat /var/lib/greetlock/state.toml"), "alice isn't remembered")
        d.vm.wait_for("! pgrep -u greeter 'greetlock|sway|Hyprland|labwc|cage'", 10)


# From the login screen to the session. Whose picture is on the display is what the kernel says: a console that is only
# there for a moment would not be in every film

WATCH = """import re, subprocess, time
seen, end = None, time.monotonic() + 60
while time.monotonic() < end:
    with open("/sys/kernel/debug/dri/0000:00:05.0/state") as state:
        plane = state.read().split("plane[")[1]
    owner = re.search("allocated by = (.*)", plane)
    owner = owner[1].strip() if owner and "fb=0\\n" not in plane else "nobody"
    if owner != seen:
        print(f"{time.monotonic():.3f} {owner}", flush=True)
        seen = owner
"""


@contextlib.contextmanager
def watched(d):
    """Gives a function that says whose pictures were on the display since then, one after the other."""
    d.vm.root("mountpoint -q /sys/kernel/debug || mount -t debugfs none /sys/kernel/debug; "
              "ls -d /sys/kernel/debug/dri/0000:00:05.0")
    d.vm.write("/opt/e2e/watch.py", WATCH)
    d.vm.root("rm -f /tmp/shown; systemctl stop watch 2> /dev/null; systemd-run -q --collect --unit watch "
              "-p StandardOutput=file:/tmp/shown python3 -I /opt/e2e/watch.py")
    d.vm.wait_for("test -s /tmp/shown")
    try:
        yield lambda: [line.split(maxsplit=1)[1] for line in d.vm.root("cat /tmp/shown").splitlines()]
    finally:
        d.vm.root("systemctl stop watch", check=False)


def instead_of_the_session(d, script):
    d.vm.write("/opt/e2e/session.sh", f"#!/bin/sh\n{script}\n", "755")


def film(d, seconds, until=lambda screen: False):
    """The pictures that differ from the one before."""
    pictures, deadline = [d.vm.screen()], time.monotonic() + seconds
    while time.monotonic() < deadline and not until(pictures[-1]):
        screen = d.vm.screen()
        if screen.pixels != pictures[-1].pixels:
            pictures.append(screen)
    return pictures


def lets_go(d):
    """Nothing of the service is left, and the kernel has its console again."""
    d.vm.wait_for("! systemctl list-units --no-legend 'greetlock-handover@*' | grep .", 15)
    left = d.vm.root("ls /run/greetlock-handover 2> /dev/null; cat /sys/module/drm_kms_helper/parameters/fbdev_emulation")
    expect(left == "Y", f"this is left: {left}")


CONSOLE = "[fbcon]"


@test("greeter", GREETERS, prepare=nothing)
def no_console_before_the_session(d):
    with greeter_of(d), watched(d) as shown:
        # The session draws nothing before this has seen what stays until then. In a film the last picture can be missing:
        # it may be there for less time than two screenshots are apart
        d.vm.root("rm -f /tmp/draw; sed -i 's|^exec |until test -e /tmp/draw; do sleep 0.02; done; exec |' /opt/e2e/session.sh")
        d.enter("alice-pass")
        d.vm.wait_for("pgrep -u alice -f session.sh && ! pgrep -u greeter 'greetlock|sway|Hyprland|labwc|cage'")
        stays = d.vm.screen()
        d.vm.root("touch /tmp/draw")
        pictures = film(d, 30, lambda screen: screen.count(COLORS["alice"]) > 500_000)
        owners = shown()
    expect(pictures[-1].count(COLORS["alice"]) > 500_000, "there is no desktop")
    expect(CONSOLE not in owners, f"the console was there: {owners}")
    if d.greeter_name == "direct":
        expect(owners == ["greetlock", "sway"], f"there was something in between: {owners}")
    # Hyprland turns the display off when it ends
    if d.greeter_name != "hyprland":
        expect(boot.is_login(stays), "the picture didn't stay")
    expect(boot.dots(stays) == 0, "what stays says how much was typed")
    lets_go(d)


@test("greeter", ["direct"], prepare=nothing)
def no_console_before_other_compositors(d):
    for compositor, name in {"labwc": "labwc", "hyprland": "Hyprland"}.items():
        original = d.greeter
        with greeter_of(d):
            # The desktop of `greeter_of` is sway
            d.compositor, d.greeter = compositor, lambda: original("direct")
            d.start(login=False)
            with watched(d) as shown:
                d.enter("alice-pass")
                d.wait_for_desktop()
                owners = shown()
        expect([owner.lower() for owner in owners] == ["greetlock", name.lower()], f"{compositor}: {owners}")
        lets_go(d)


@test("greeter", ["direct"], prepare=nothing)
def the_login_screen_stays_if_there_is_no_session(d):
    for script in ["exec /nonexistent", "sleep 1; exit 1"]:
        with greeter_of(d), watched(d) as shown:
            instead_of_the_session(d, script)
            before = d.vm.root("pgrep -o -u greeter -x greetlock")
            d.enter("alice-pass")
            d.vm.wait_for(f"pid=$(pgrep -o -u greeter -x greetlock) && test $pid != {before}")
            pictures = film(d, 2)
            owners = shown()
            expect(set(owners) == {"greetlock"}, f"{script}: there was something else: {owners}")
            expect(all(boot.is_login(screen) for screen in pictures), f"{script}: it wasn't there all the time")
            # And it works
            d.greeter()
            d.enter("alice-pass")
            d.wait_for_desktop()
        lets_go(d)


@test("greeter", ["direct"], prepare=nothing)
def there_is_a_way_out_of_a_kept_picture(d):
    def console(screen):
        return screen.count((0, 0, 0)) > 0.8 * screen.width * screen.height

    ways = {
        "another terminal": lambda: d.vm.press("ctrl", "alt", "f2"),
        "the service crashes": lambda: d.vm.root("systemctl kill -s KILL 'greetlock-handover@*'"),
        # Which may be what it is there for
        "a session that only writes": lambda: None,
    }
    for way, take in ways.items():
        with greeter_of(d), watched(d) as shown:
            instead_of_the_session(d, "echo something; sleep 40")
            d.enter("alice-pass")
            d.vm.wait_for("pgrep -u alice sleep")
            time.sleep(1)
            expect(boot.is_login(d.vm.screen()), f"{way}: the picture didn't stay")
            take()
            d.wait(console, 20, f"{way}: the console doesn't come")
            # The picture may be faster than who watches
            time.sleep(0.5)
            expect(shown()[-1] == CONSOLE, f"{way}: {shown()}")
        lets_go(d)


@test("greeter", ["direct"], prepare=nothing)
def logs_in_without_the_service(d):
    d.vm.root("systemctl disable --now greetlock-handover.socket")
    try:
        with greeter_of(d):
            d.enter("alice-pass")
            d.wait_for_desktop()
    finally:
        d.vm.root("systemctl enable --now greetlock-handover.socket")


@test("greeter", ["direct"], prepare=nothing)
def only_the_login_screen_can_keep_a_picture(d):
    keep = """import socket, sys
s = socket.socket(socket.AF_UNIX)
s.settimeout(5)
s.connect("/run/greetlock-handover.sock")
s.sendall(bytes([int(sys.argv[1])]))
print("kept" if s.recv(1) else "refused")"""
    d.vm.write("/opt/e2e/keep.py", keep)

    def ask(user, terminal):
        return d.vm.root(f"runuser -u {user} -- python3 -I /opt/e2e/keep.py {terminal} 2>&1 | tail -n 1", check=False)

    with greeter_of(d):
        expect("PermissionError" in ask("alice", 1), "alice can connect")
        # Not the one on the screen, and none at all
        for terminal in [2, 0, 255]:
            answer = ask("greeter", terminal)
            expect(answer == "refused" or "ConnectionReset" in answer, f"terminal {terminal}: {answer}")
        expect(ask("greeter", 1) == "kept", "not even the login screen can, so this shows nothing")
        d.unlock()
        d.wait_for_agent()
        # It is the terminal of alice now
        answer = ask("greeter", 1)
        expect(answer == "refused" or "ConnectionReset" in answer, f"on the desktop of alice: {answer}")
    lets_go(d)


@test("greeter", GREETERS, prepare=nothing)
def the_compositor_offers_nothing(d):
    """No terminal, menu or launcher, by any of the keys that compositors have for them."""
    programs = "ps -u greeter -o comm= | grep -v 'systemd\\|sd-pam\\|dbus' | sort | uniq"
    names = {"direct": set(), "sway": {"sway", "swaybg"}, "hyprland": {"Hyprland", "start-hyprland"}, "labwc": {"labwc"}, "cage": {"cage"}}
    with greeter_of(d):
        time.sleep(1)
        allowed = names[d.greeter_name] | {"greetlock", "sh"}
        before = set(d.vm.root(programs).split())
        expect(before <= allowed, f"there is more than the login screen: {before - allowed}")
        for modifiers in [["meta_l"], ["alt"], ["meta_l", "shift"], ["alt", "shift"], ["ctrl", "alt"]]:
            for key in ["ret", "d", "e", "f2", "f3", "f4", "q", "r", "spc", "t", "tab", "c", "m", "esc"]:
                if modifiers == ["ctrl", "alt"] and key[1:].isdigit():
                    continue  # The text logins on the other terminals
                d.vm.press(*modifiers, key)
        for button in ["right", "middle", "left"]:
            d.vm.click(0.2, 0.6, button)
        time.sleep(1)
        after = set(d.vm.root(programs).split())
        expect(after <= before, f"there is something new: {after - before}")
        expect(d.vm.screen().count(BACKGROUND) > 500_000, "something covers the login screen")
        d.vm.press("ctrl", "u")
        d.unlock()


@test("greeter", ["direct"], prepare=nothing)
def keeps_no_password_while_it_is_checked(d):
    # A machine that can hibernate, so that the field is in memory that root can read
    with hibernation(d), slow(d, "greetd"), greeter_of(d):
        pids = d.vm.root("pgrep -u greeter -x greetlock").split()
        d.vm.type("kfhwqpzmtb")
        expect(d.vm.copies("kfhwqpzmtb", pids) == 1, "it should be in memory once, or this finds nothing")
        d.vm.press("ret")
        time.sleep(0.3)
        found = d.vm.copies("kfhwqpzmtb", pids)
        expect(d.vm.root("pgrep -xc sleep || true") == "1", "it isn't checked any more, so this shows nothing")
        print(f"{found} copies while greetd checks it")
        # greetd has it too
        hibernate(d)
        expect(found == 0, f"{found} copies while greetd checks it")
        d.wait_for_failure()


@test("greeter", ["direct", "sway"], prepare=nothing)
def comes_back_after_a_crash(d):
    with greeter_of(d):
        for signal in ["KILL", "ABRT", "KILL"]:
            screen = d.vm.root("pgrep -u greeter -x greetlock").split()[-1]
            d.vm.root(f"kill -{signal} {screen}")
            d.vm.wait_for(f"! kill -0 {screen} && test $(pgrep -u greeter -x greetlock | wc -l) = 2", 10)
            d.wait_for_color(BACKGROUND)
        time.sleep(1)
        d.unlock()


@contextlib.contextmanager
def greeter_that_goes_off(d):
    before, d.config = d.config, config().replace("[general]", "[general]\ndisplay_off = { ac = 2, battery = 2 }")
    try:
        with greeter_of(d):
            yield
    finally:
        d.config = before


@test("greeter", GREETERS, prepare=nothing)
def its_display_goes_off(d):
    with greeter_that_goes_off(d):
        if d.greeter_name in KEEPS_THEM_ON:
            stays(d, True, 3.5)
            return
        for wake in [lambda: d.vm.press("x"), lambda: d.vm.press("shift"), lambda: d.vm.click(0.3, 0.3)]:
            wait_until_lit(d, False)
            stays(d, False, 1.2)
            wake()
            wait_until_lit(d, seconds=3)
            d.wait_for_color(BACKGROUND)
        # After a crash
        wait_until_lit(d, False)
        d.vm.root("kill -KILL $(pgrep -u greeter -x greetlock | tail -n 1)")
        wait_until_lit(d, seconds=5)
        d.wait_for_color(BACKGROUND)
        d.enter("wrong")
        d.wait_for_failure()
        time.sleep(0.5)
        d.vm.type("alice-pas")
        wait_until_lit(d, False)
        # Held down, it doesn't type once the display is on either
        d.vm.hold("s", 1.5)
        wait_until_lit(d, seconds=3)
        d.enter("s")
        d.wait_for_desktop()
        expect(is_lit(d), "the desktop is there, and the display is off")


@test("greeter", ["direct"], prepare=nothing)
def its_display_comes_back(d):
    """Off or on, it is as it should be after everything else that happens to displays."""
    with hibernation(d), greeter_that_goes_off(d):
        for _ in range(2):
            wait_until_lit(d, False)
            d.vm.root("chvt 3")
            wait_until_lit(d, seconds=3)
            stays(d, True, 3)
            d.vm.root("chvt 1")
            d.wait_for_color(BACKGROUND, seconds=2)
            expect(is_lit(d), "it is off")
        wait_until_lit(d, False)
        hibernate(d)
        wait_until_lit(d, seconds=3)
        d.wait_for_color(BACKGROUND)
        # The kernel says that something was plugged in or out. It is the same display
        wait_until_lit(d, False)
        d.vm.root("udevadm trigger --action=change --subsystem-match=drm")
        stays(d, False, 2)
        d.vm.press("x")
        wait_until_lit(d)
        d.unlock()


@contextlib.contextmanager
def greeter_showing(d, more):
    """The login screen with something else in its config."""
    original = d.greeter

    def greeter(compositor):
        command = original(compositor)
        config = d.vm.root("cat /etc/greetlock/config.toml")
        d.vm.write("/etc/greetlock/config.toml", f"{config}\n\n{more}\n")
        return command

    d.greeter = greeter
    try:
        with greeter_of(d):
            yield
    finally:
        d.greeter = original


def black_png(width, height):
    def chunk(kind, data):
        return struct.pack(">I", len(data)) + kind + data + struct.pack(">I", zlib.crc32(kind + data))

    return (b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", width, height, 8, 0, 0, 0, 0))
            + chunk(b"IDAT", zlib.compress(bytes((width + 1) * height))) + chunk(b"IEND", b""))


@test("greeter", ["direct"], prepare=nothing)
def portraits_need_little_memory(d):
    """Everybody can choose one that is small as a file, and it is decoded by the login screen and all lock screens."""
    path = d.vm.dir / "huge.png"
    path.write_bytes(black_png(11000, 11000))
    icons = "/var/lib/AccountsService/icons"
    d.vm.root(f"mkdir -p {icons}")
    for user in COLORS:
        d.vm.put(path, f"{icons}/{user}", "644")
    try:
        with greeter_showing(d, "[[avatar]]"):
            time.sleep(4)
            most = d.vm.root("cat $(pgrep -u greeter -x greetlock | sed 's|.*|/proc/&/status|') | awk '/VmHWM/ {print $2}'")
            most = max(map(int, most.split())) // 1024
            print(f"the login screen needed {most} MiB at most")
            expect(most < 400, f"it needed {most} MiB")
            said = d.vm.root("grep avatar_memory /tmp/greeter.log", check=False).splitlines()
            expect(len(said) == len(COLORS), f"nobody is told why, or more than once: {said}")
            d.unlock()
    finally:
        d.vm.root(f"rm {icons}/*")


@test("greeter", ["direct"], prepare=nothing)
def large_portraits_are_decoded_once(d):
    """The login screen and the lock screen of each user keep small copies of their own."""
    path = d.vm.dir / "large.png"
    path.write_bytes(black_png(4000, 4000))
    icons = "/var/lib/AccountsService/icons"
    d.vm.root(f"mkdir -p {icons}; rm -rf /var/cache/greetlock/greetlock /home/alice/.cache/greetlock")
    for user in COLORS:
        d.vm.put(path, f"{icons}/{user}", "644")

    def copies_of(user, cache, of=tuple(COLORS)):
        find = f"find {cache}/greetlock/avatars -type f -user {user} -perm 600"
        names = " && ".join(f"{find} | grep -q '%2Ficons%2F{one}$'" for one in of)
        d.vm.wait_for(f"{names} && test $({find} | wc -l) = {len(of)}", 15)
        return d.vm.root(f"{find} | sort")

    def memory():
        most = d.vm.root("cat $(pgrep -u greeter -x greetlock | sed 's|.*|/proc/&/status|') | awk '/VmHWM/ {print $2}'")
        return max(map(int, most.split())) // 1024

    try:
        with greeter_showing(d, "[[avatar]]"):
            first = copies_of("greeter", "/var/cache/greetlock"), memory()
        with greeter_showing(d, "[[avatar]]"):
            time.sleep(1.5)
            second = copies_of("greeter", "/var/cache/greetlock"), memory()
            print(f"the login screen needed {first[1]} MiB at most, and the next one {second[1]}")
            expect(second[0] == first[0], "they were made again")
            expect(second[1] < first[1] - 30, f"it needed {second[1]} MiB after {first[1]}")
            d.vm.root(f"rm {icons}/bob; echo >> {icons}/carol")
            d.unlock()
            d.wait_for_agent()
            # Without the one that is gone
            d.lock()
            copies_of("alice", "/home/alice/.cache", ["alice", "carol"])
            d.unlock()
    finally:
        d.vm.root(f"rm -f {icons}/*")


@test("greeter", ["direct", "sway"], prepare=nothing)
def a_picture_of_a_user_that_is_too_large(d):
    """Users may choose their own. It must not take the login screen from everybody."""
    png = black_png(40000, 1)
    path = d.vm.dir / "wide.png"
    path.write_bytes(png)
    d.vm.put(path, "/opt/e2e/icons/alice", "644")
    with greeter_showing(d, '[[image]]\npath = "/opt/e2e/icons/{user}"'):
        time.sleep(1)
        d.unlock()


@test("greeter", ["direct", "sway"], prepare=nothing)
def everything_with_the_pointer(d):
    d.vm.write("/opt/e2e/sessions/other.desktop", """[Desktop Entry]
Name=Another desktop
Exec=env E2E_OTHER=1 /opt/e2e/session.sh
DesktopNames=other
""")
    with greeter_of(d):
        # The sessions are in the order of their names: from "Another desktop" to "Test desktop" and back. Then bob
        for _ in range(2):
            d.vm.click(0.04, 0.955)
            time.sleep(0.3)
        d.vm.click(0.5, 0.745)
        time.sleep(0.3)
        d.vm.png(d.vm.dir / "greeter-clicked.png")
        d.enter("bob-pass")
        d.wait_for_desktop("bob")
        d.wait_for_agent("bob")
        expect(d.run("echo $XDG_CURRENT_DESKTOP $E2E_OTHER", user="bob") == "other 1", "the wrong session")
        # Next time that is where it starts
        d.vm.root("loginctl kill-user -s KILL bob", check=False)
        d.wait_for_color(BACKGROUND)
        time.sleep(1)
        d.enter("bob-pass")
        d.wait_for_desktop("bob")
        d.wait_for_agent("bob")
        expect(d.run("echo $XDG_CURRENT_DESKTOP", user="bob") == "other", "the session isn't remembered")
    d.vm.root("rm /opt/e2e/sessions/other.desktop")


# Several users


def wait_for_switch(d, away):
    """To another virtual terminal than alice's, or back to it."""
    d.vm.wait_for(f"test $(cat /sys/class/tty/tty0/active) {'!=' if away else '='} tty1", 15)
    # The compositor gets its keyboard back only after that, and nothing tells when
    time.sleep(1)


@test("users")
def switches_there_and_back(d):
    d.lock()
    d.vm.press("down")
    d.vm.press("ret")
    wait_for_switch(d, away=True)
    d.wait(boot.is_login, 20, "there is no login screen")
    d.assert_locked()
    # The login screen knows who was asked for
    d.enter("alice-pass")
    d.wait_for_failure()
    time.sleep(0.5)
    d.unlock("bob")
    d.wait_for_agent("bob")
    expect(d.run("id -un", user="bob") == "bob", "it isn't bob")

    # And back, to a session that asks for the password itself
    d.run("greetlock", user="bob")
    d.assert_locked()
    d.vm.press("down")
    d.vm.press("ret")
    wait_for_switch(d, away=False)
    d.assert_locked()
    d.enter("bob-pass")
    d.wait_for_failure()
    d.unlock("alice")

    # bob's is still there, and nobody gets a second one
    d.lock()
    d.vm.press("down")
    d.vm.press("ret")
    wait_for_switch(d, away=True)
    d.unlock("bob")
    count = d.vm.root("pgrep -u bob -x sway | wc -l")
    expect(count == "1", f"bob has {count} desktops")


@test("users")
def the_display_is_on_when_a_session_comes_back(d):
    """The lock screen behind another session leaves the displays alone, and whoever comes back to it sees it at once."""
    goes_off(d)
    d.lock()
    for _ in range(2):
        d.vm.root("chvt 5")
        stays(d, True, 3)
        d.vm.root("chvt 1")
        d.wait_for_color(BACKGROUND, seconds=2)
        stays(d, True, 1)
        # The way back from here is one without a key
        wait_until_lit(d, False)
    d.vm.press("x")
    wait_until_lit(d)
    d.unlock()


def go_to_bob(d):
    d.vm.press("down")
    d.vm.press("ret")


@contextlib.contextmanager
def unit_with(d, text):
    """More lines for the unit of the second login screen."""
    path = "/run/systemd/system/greetlock-greeter@.service.d/e2e.conf"
    d.vm.write(path, f"[Service]\n{text}\n")
    d.vm.root("systemctl daemon-reload")
    try:
        yield
    finally:
        d.vm.root(f"rm {path}; systemctl daemon-reload")


def nothing_is_left(d):
    """Of a second login screen that has ended."""
    d.vm.wait_for("! systemctl list-units --no-legend 'greetlock-greeter@*' | grep .", 15)
    left = d.vm.root("ls /run/greetlock-greeter; cat /sys/module/drm_kms_helper/parameters/fbdev_emulation")
    expect(left.split() == ["lock", "Y"], f"this is left: {left}")


@test("users")
def no_console_before_the_second_login_screen(d):
    """The picture of the lock screen stays until the one of the login screen is there, which doesn't fade in."""
    d.lock()
    # The compositor's pointer, which is a picture of its own in front of the other one
    d.vm.click(0.3, 0.3)
    with watched(d) as shown:
        go_to_bob(d)
        pictures = film(d, 20, boot.is_login)
        pictures += film(d, 1)
        owners = shown()
    expect(owners == ["sway", "greetlock"], f"there was something in between: {owners}")
    expect(boot.is_login(pictures[-1]), "there is no login screen")
    seen = {screen.at(0.02, 0.5) for screen in pictures}
    expect(seen == {BACKGROUND}, f"there is something in between: {seen}")
    planes = d.vm.root("cat /sys/kernel/debug/dri/0000:00:05.0/state").split("plane[")[1:]
    expect(not any("allocated by = sway" in plane for plane in planes), "the pointer of the lock screen is still there")
    d.unlock("bob")


@test("users")
def only_the_picture_of_a_locked_session_stays(d):
    """Whoever sits there can also start a login screen when nothing is locked, and then the desktop must not stay."""
    session = d.run("echo $XDG_SESSION_ID")
    # In front of greetd, as nobody could see it otherwise
    with unit_with(d, "ExecStartPre=/usr/bin/sleep 1.5"), watched(d) as shown:
        d.run(f"systemctl --no-ask-password --no-block start greetlock-greeter@{session}:bob.service")
        wait_for_switch(d, away=True)
        d.assert_locked()
        d.wait(boot.is_login, 20, "there is no login screen")
        owners = shown()
    expect(owners == ["sway", CONSOLE, "greetlock"], f"the desktop may have stayed: {owners}")


@test("users")
def back_to_the_lock_screen_if_no_login_screen_comes(d):
    greetd = d.vm.root("cat /etc/greetd/config.toml")
    broken = "import re, sys; print(re.sub('(?s)(.default_session..command = )\".*?\"', r'\\1\"' + sys.argv[1] + '\"', sys.stdin.read()))"
    # As if it was killed before the terminal has a program that looks after it
    killed = ("ExecStartPre=/usr/bin/python3 -I -c 'import fcntl, os; "
              "fcntl.ioctl(os.open(\"/dev/tty0\", os.O_RDWR | os.O_NOCTTY), 0x4B3A, 1); os.kill(os.getpid(), 9)'")
    for command, more in [("exit 1", ""), ("sleep 100", ""), ("sleep 100", "ExecStart=\nExecStart=/usr/bin/sleep 100"),
                          ("exit 1", killed)]:
        d.lock()
        config = d.vm.root(f"python3 -I -c {shlex.quote(broken)} {shlex.quote(command)}", input=greetd)
        expect(command in config, "greetd's config isn't as this test knows it")
        d.vm.write("/etc/greetd/config.toml", config)
        with unit_with(d, more):
            go_to_bob(d)
            time.sleep(1)
            d.assert_locked()
            d.vm.wait_for("test $(cat /sys/class/tty/tty0/active) = tty1", 20)
            d.wait_for_color(BACKGROUND)
            time.sleep(1)
            d.assert_locked()
            d.unlock()
            nothing_is_left(d)
        # And it works again
        d.vm.write("/etc/greetd/config.toml", greetd)
    d.lock()
    go_to_bob(d)
    d.wait(boot.is_login, 15, "there is no login screen")


@test("users")
def a_session_that_draws_nothing_stays(d):
    """Somebody who has logged in isn't taken for a login screen that hangs, whatever is on the screen by then."""
    session = d.vm.root("cat /opt/e2e/session.sh")
    d.lock()
    instead_of_the_session(d, "echo nothing to see here; exec sleep 60")
    go_to_bob(d)
    start = time.monotonic()
    d.wait(boot.is_login, 15, "there is no login screen")
    d.vm.type("bob-pass")
    d.vm.press("ret")
    d.vm.wait_for("pgrep -u bob -x sleep", 10)
    terminal = d.vm.root("cat /sys/class/tty/tty0/active")
    expect(terminal != "tty1", "the lock screen is on the screen")
    # The patience of greetd-started is 15 s, and it began after the switch
    time.sleep(max(0, start + 19 - time.monotonic()))
    expect(d.vm.root("pgrep -u bob -x sleep || true"), "the session of the other user is gone")
    expect(d.vm.root("cat /sys/class/tty/tty0/active") == terminal, "it isn't on the screen any more")
    d.vm.write("/opt/e2e/session.sh", session + "\n", "755")


@test("users")
def the_desktop_is_gone_before_the_switch(d):
    """The picture that stays has nothing of it, also if somebody is faster than the fade."""
    text = d.vm.root("cat /etc/greetlock/config.toml")
    fade = next(line for line in text.splitlines() if line.startswith("fade_in"))
    d.vm.write("/etc/greetlock/config.toml", text.replace(fade, "fade_in = { ms = 3000, curve = [0.0, 0.0, 1.0, 1.0] }"))
    session = d.run("echo $XDG_SESSION_ID")
    d.run("setsid greetlock > /tmp/lock.log 2>&1 &")
    d.vm.wait_for(f"loginctl show-session {session} -p LockedHint | grep yes", every=0.02)
    go_to_bob(d)
    seen = d.vm.screen()
    corner = seen.at(0.02, 0.5)
    expect(corner[0] > BACKGROUND[0] + 20, f"the fade was over already: {corner}")
    d.vm.wait_for("test $(cat /sys/class/tty/tty0/active) != tty1", 15, every=0.02)
    d.assert_locked()
    d.wait(boot.is_login, 15, "there is no login screen")


@test("auth")
def logind_knows_it_before_the_desktop_is_seen(d):
    """Whoever lets the picture of a locked session stay for somebody else goes by that."""
    text = d.vm.root("cat /etc/greetlock/config.toml")
    fade = next(line for line in text.splitlines() if line.startswith("fade_out"))
    d.vm.write("/etc/greetlock/config.toml", text.replace(fade, "fade_out = { ms = 4000, curve = [0.0, 0.0, 1.0, 1.0] }"))
    session = d.run("echo $XDG_SESSION_ID")
    d.lock()
    d.vm.wait_for(f"loginctl show-session {session} -p LockedHint | grep -q yes", 5)
    d.enter("alice-pass")
    d.vm.wait_for(f"loginctl show-session {session} -p LockedHint | grep -q no", 10, every=0.02)
    seen = d.vm.screen().at(0.02, 0.5)
    middle = [(a + b) / 2 for a, b in zip(BACKGROUND, COLORS["alice"])]
    nearer = sum(abs(a - b) for a, b in zip(seen, BACKGROUND)) < sum(abs(a - b) for a, b in zip(middle, BACKGROUND))
    expect(nearer, f"the fade was half over already: {seen}")
    d.wait_for_desktop()


@test("users")
def nothing_unlocks_on_the_way_to_somebody_else(d):
    """What unlocks fades back to the desktop, and that must not be the picture that stays."""
    d.vm.write("/etc/greetlock/config.toml",
               d.vm.root("cat /etc/greetlock/config.toml").replace("fingerprint = false", "fingerprint = true"))
    first = "ExecStartPre=\nExecStartPre=/usr/bin/{}\nExecStartPre=/usr/bin/greetlock greetd-config %I /run/greetlock-greeter/%i.toml"
    with Reader(d.vm) as reader:
        d.lock()
        reader.wait_for("VerifyStart")
        with unit_with(d, first.format("sleep 1.5")):
            go_to_bob(d)
            time.sleep(0.4)
            reader.say("signal 0 verify-match")
            reader.wait_for("VerifyStatus verify-match")
            # Nor is anything typed any more, it may be meant for the login screen
            d.enter("alice-pass")
            pictures = film(d, 15, boot.is_login)
        expect(boot.is_login(pictures[-1]), "there is no login screen")
        for screen in pictures:
            expect(screen.count(COLORS["alice"], 40) == 0 and screen.at(0.02, 0.5) == BACKGROUND, "the desktop was there")
            expect(boot.dots(screen) == 0, "what stays says how much was typed")
        d.vm.press("esc")
        wait_for_switch(d, away=False)
        d.assert_locked()
        d.unlock()
        # If nobody comes the finger counts
        d.lock()
        reader.wait_for("VerifyStart", 2)
        with unit_with(d, first.format("false")):
            go_to_bob(d)
            time.sleep(0.4)
            reader.say("signal 0 verify-match")
            d.wait_for_desktop()


@test("users")
def escape_goes_back(d):
    d.lock()
    d.vm.press("down")
    d.vm.press("down")
    d.vm.press("ret")
    wait_for_switch(d, away=True)
    d.wait(boot.is_login, 20, "there is no login screen")
    time.sleep(1)
    d.vm.press("esc")
    wait_for_switch(d, away=False)
    d.assert_locked()
    d.vm.wait_for("! systemctl list-units --no-legend 'greetlock-greeter@*' | grep .", 15)
    d.unlock()


@test("users")
def no_console_before_the_session_of_somebody_else(d):
    d.lock()
    d.vm.press("down")
    d.vm.press("ret")
    wait_for_switch(d, away=True)
    d.wait(boot.is_login, 20, "there is no login screen")
    time.sleep(1)
    with watched(d) as shown:
        d.unlock("bob")
        owners = shown()
    expect(owners == ["greetlock", "sway"], f"there was something in between: {owners}")
    lets_go(d)


@test("users")
def escape_does_not_open_an_unlocked_session(d):
    d.lock()
    d.vm.press("down")
    d.vm.press("ret")
    wait_for_switch(d, away=True)
    d.wait(boot.is_login, 20, "there is no login screen")
    # alice came back in the meantime, and left without locking
    d.run("busctl call org.freedesktop.login1 /org/freedesktop/login1/session/auto org.freedesktop.login1.Session "
          "SetLockedHint b false")
    d.vm.press("esc")
    time.sleep(2)
    expect(d.vm.root("cat /sys/class/tty/tty0/active") != "tty1", "that opened the session of alice")


@test("users")
def no_unit_of_their_own(d):
    """polkit's rule is about names, and systemd lets make up a unit with a name that has no file."""
    command = ("busctl --allow-interactive-authorization=no call org.freedesktop.systemd1 /org/freedesktop/systemd1 "
               "org.freedesktop.systemd1.Manager StartTransientUnit 'ssa(sv)a(sa(sv))' greetlock-greeter@{}.service replace "
               "1 ExecStart 'a(sasb)' 1 /usr/bin/touch 2 /usr/bin/touch /root/owned false 0")
    unit = "/usr/lib/systemd/system/greetlock-greeter@.service"
    d.run(command.format("a"), check=False)
    d.vm.root(f"mv {unit} /root/unit; systemctl daemon-reload")
    try:
        d.run(command.format("b"), check=False)
        time.sleep(1)
        expect(d.vm.root("test -e /root/owned; echo $?", check=False) == "1", "alice ran a command as root")
    finally:
        d.vm.root(f"mv /root/unit {unit}; systemctl daemon-reload; rm -f /root/owned")


@test("users")
def only_that_unit_may_be_started(d):
    session = d.run("echo $XDG_SESSION_ID")
    for command in [
        "systemctl --no-ask-password start systemd-timesyncd.service",
        "systemctl --no-ask-password stop greetd.service",
        f"systemctl --no-ask-password restart greetlock-greeter@{session}:bob.service",
        "systemctl --no-ask-password start greetlock-greeter@zz:bob.service",
        f"systemctl --no-ask-password start greetlock-greeter@{session}:root.service",
        f"systemctl --no-ask-password start greetlock-greeter@{session}:nobody.service",
        "systemctl --no-ask-password start 'greetlock-greeter@..-..-tmp:bob.service'",
        "systemctl --no-ask-password start 'greetlock-greeter@4:bob\\x20-x.service'",
    ]:
        code = d.run(f"{command} > /dev/null 2>&1; echo $?")
        expect(code != "0", f"`{command}` worked")
    # Not in a session at the machine: never
    code = d.vm.root("runuser -u bob -- systemctl --no-ask-password start greetlock-greeter@4:bob.service; echo $?",
                     check=False)
    expect(code.splitlines()[-1] != "0", "somebody who isn't at the machine can start it")


@test("users")
def only_one_login_screen_waits(d):
    """Also when several are asked for at once, before logind knows any of them."""
    d.lock()
    session = d.run("echo $XDG_SESSION_ID")
    units = [f"greetlock-greeter@{session}:{user}.service" for user in ["alice", "bob", "carol"]]
    d.run(" & ".join(f"systemctl --no-ask-password start {unit}" for unit in units) + " & wait", check=False, timeout=60)
    wait_for_switch(d, away=True)
    d.wait(boot.is_login, 20, "there is no login screen")
    time.sleep(2)
    running = d.vm.root("pgrep -fc '^/usr/bin/greetd --config /run/greetlock-greeter'")
    expect(running == "1", f"{running} login screens were started")

    # Once somebody has logged in there, another one can come
    d.vm.root("systemctl stop 'greetlock-greeter@*'; ls /run/greetlock-greeter/*.toml /run/greetlock-greeter/*.starting "
              "2> /dev/null && exit 1; loginctl activate " + session)
    wait_for_switch(d, away=False)
    d.assert_locked()
    d.vm.press("down")
    d.vm.press("ret")
    wait_for_switch(d, away=True)
    d.wait(boot.is_login, 20, "there is no login screen")
    d.unlock("bob")
    d.wait_for_agent("bob")
    d.vm.root(f"loginctl activate {session}")
    wait_for_switch(d, away=False)
    d.run(f"systemctl --no-ask-password start greetlock-greeter@{session}:carol.service")
    wait_for_switch(d, away=True)
    d.wait(boot.is_login, 20, "there is no login screen")
    d.unlock("carol")
    d.wait_for_agent("carol")


# The theme "dusk", where the mouse can do everything

PICTURE = (0.5, 0.765)
HINT = (0.5, 0.889)
SUBMIT = (0.572, 0.89)
BESIDE = (0.2, 0.5)
# Three users side by side. The one whose lock screen it is comes first
FACES = [(0.392, 0.765), (0.5, 0.765), (0.608, 0.765)]


def asks(screen):
    """The field is there: brighter than the background."""
    return screen.count((0x47, 0x47, 0x50), 2) > 4000


def lists(screen):
    """There are faces to the left and right of the one in the middle."""
    colors = [screen.at(x, y - 0.03) for x, y in (FACES[0], FACES[2])]
    return all(sum(color) > 250 for color in colors)


def rests(screen):
    return not asks(screen) and not lists(screen)


def says_why(screen):
    """There is a text at the bottom."""
    places = ((x / 200, y / 100) for x in range(70, 130) for y in (92.8, 93.2, 93.6, 94, 94.4))
    return sum(sum(screen.at(x, y)) > 500 for x, y in places) > 5


def dusk(login=True):
    def prepare(d):
        # The background of the tests goes over the one of the theme
        d.config = config("dusk") + '\n[[background]]\ncolor = "#1e1f29"\n'
        d.start(login)

    return prepare


@test("dusk", prepare=dusk())
def unlocks_with_the_mouse(d):
    d.lock()
    d.wait(rests, 5, "there is more than the picture and the name")
    d.vm.click(*PICTURE)
    d.wait(lists, 5, "there is no list")
    d.vm.png(d.vm.dir / "dusk-list.png")
    d.vm.click(*BESIDE)
    d.wait(rests, 5, "the list is still there")
    d.vm.click(*HINT)
    d.wait(asks, 5, "there is no field")
    d.vm.click(*SUBMIT)
    d.vm.type("alice-pass")
    d.vm.click(*SUBMIT)
    d.wait_for_desktop()


@test("dusk", prepare=dusk())
def the_first_key_counts(d):
    d.lock()
    d.enter("wrong")
    d.wait(says_why, 10, "it doesn't say that it was wrong")
    d.assert_locked()
    # Escape empties the field, and then closes it
    d.vm.type("alice")
    d.vm.press("esc")
    d.wait(asks, 5, "the field is gone")
    d.vm.press("esc")
    d.wait(rests, 5, "the field is still there")
    d.vm.press("ret")
    d.wait(asks, 5, "there is no field")
    d.vm.press("esc")
    d.unlock()


@test("dusk", prepare=dusk())
def switches_with_two_clicks(d):
    d.lock()
    # What was typed for one isn't for the other
    d.vm.type("alice-pass")
    d.vm.click(*PICTURE)
    d.wait(lists, 5, "there is no list")
    d.vm.click(*FACES[1])
    wait_for_switch(d, away=True)
    d.wait(asks, 20, "the login screen doesn't ask")
    d.assert_locked()
    d.unlock("bob")
    d.wait_for_agent("bob")

    d.run("greetlock", user="bob")
    d.assert_locked()
    d.vm.click(*PICTURE)
    d.wait(lists, 5, "there is no list")
    d.vm.click(*FACES[1])
    wait_for_switch(d, away=False)
    d.wait(rests, 5, "alice's lock screen isn't as it was")
    d.assert_locked()
    d.unlock()


@test("dusk", prepare=dusk())
def the_list_leads_back_to_a_locked_session(d):
    d.lock()
    d.vm.press("down")
    d.wait(lists, 5, "there is no list")
    d.vm.press("ret")
    wait_for_switch(d, away=True)
    d.wait(asks, 20, "the login screen doesn't ask")
    d.vm.click(*PICTURE)
    d.wait(lists, 5, "there is no list")
    d.vm.click(*FACES[0])
    wait_for_switch(d, away=False)
    d.assert_locked()
    d.unlock()


@test("dusk", prepare=dusk())
def a_finger_without_the_field(d):
    with_fingerprint(d)
    with Reader(d.vm) as reader:
        d.lock()
        reader.wait_for("VerifyStart")
        reader.say("signal 0 verify-no-match")
        d.wait(says_why, 5, "it doesn't say that the finger was wrong")
        d.assert_locked()
        reader.wait_for("VerifyStart", 2)
        reader.say("signal 0 verify-match")
        d.wait_for_desktop()


@test("dusk", prepare=dusk(login=False))
def logs_in_with_the_mouse(d):
    d.wait(lists, 5, "the login screen doesn't show who there is")
    d.vm.click(*FACES[1])
    d.wait(asks, 5, "there is no field for bob")
    d.enter("alice-pass")
    d.wait(says_why, 10, "it doesn't say that it was wrong")
    d.vm.press("esc")
    d.wait(lists, 5, "Escape doesn't go back to the list")
    d.vm.press("down")
    d.vm.press("ret")
    d.wait(asks, 5, "there is no field for carol")
    d.vm.type("carol-pass")
    d.vm.click(*SUBMIT)
    d.wait_for_desktop("carol")
    expect('user = "carol"' in d.vm.root("cat /var/lib/greetlock/state.toml"), "carol isn't remembered")


@test("dusk", prepare=nothing)
def more_users_than_fit(d):
    names = [f"guest{i}" for i in range(1, 12)]
    d.vm.root("; ".join(f"useradd -m {name}; echo {name}:{name}-pass | chpasswd" for name in names))
    try:
        dusk(login=False)(d)
        d.wait(lists, 5, "the login screen doesn't show who there is")
        d.vm.png(d.vm.dir / "dusk-many.png")
        first = d.vm.screen().at(*FACES[0])
        # Seven are shown. The arrow at the right end shows the next seven, and the wheel the last ones, but not around
        d.vm.click(0.5 + 3.5 * 0.108 + 0.0145, 0.765)
        d.vm.scroll(20)
        d.wait(lambda screen: screen.at(*FACES[0]) != first, 5, "it shows the same users")
        time.sleep(0.5)
        d.vm.png(d.vm.dir / "dusk-many-last.png")
        d.vm.press("ret")
        d.wait(asks, 5, "there is no field")
        d.vm.type(f"{names[-1]}-pass")
        d.vm.click(*SUBMIT)
        d.vm.wait_for(f"loginctl list-users | grep -q {names[-1]}")
    finally:
        d.vm.root("systemctl stop greetd", check=False)
        d.vm.root("; ".join(f"loginctl kill-user -s KILL {name}; userdel -rf {name}" for name in names), check=False)


# Backgrounds that move

# Red goes from 0 to 200 in 20 seconds, green says where up is, blue that it is this one
CLOCK = """
void mainImage(out vec4 color, in vec2 pixel) {
    color = vec4(mod(iTime * 10.0, 200.0) / 255.0, pixel.y / iResolution.y, 200.0 / 255.0, 0.3);
}
"""


# Red at the top, green at the bottom
LARGE_PICTURE = """import struct, sys, zlib
def chunk(kind, data):
    return struct.pack(">I", len(data)) + kind + data + struct.pack(">I", zlib.crc32(kind + data))
rows = (b"\\0" + b"\\xc8\\x14\\x14" * 3840) * 1200 + (b"\\0" + b"\\x14\\xc8\\x14" * 3840) * 1200
sys.stdout.buffer.write(b"\\x89PNG\\r\\n\\x1a\\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", 3840, 2400, 8, 2, 0, 0, 0))
                        + chunk(b"IDAT", zlib.compress(rows)) + chunk(b"IEND", b""))
"""


def hang(d):
    """Nothing of the disk is in memory any more, and it doesn't answer."""
    d.vm.root("umount /mnt/slow; mount /dev/mapper/slow /mnt/slow; dmsetup suspend --noflush --nolockfs slow")


def on_a_disk_that_hangs(d):
    d.vm.write("/opt/e2e/large.py", LARGE_PICTURE)
    d.vm.root("""set -e
        ! mountpoint -q /mnt/slow || exit 0
        truncate -s 32M /var/tmp/slow.img; mkfs.ext4 -q /var/tmp/slow.img
        echo "0 65536 linear $(losetup -f --show /var/tmp/slow.img) 0" | dmsetup create slow
        mkdir -p /mnt/slow; mount /dev/mapper/slow /mnt/slow
        python3 -I /opt/e2e/large.py > /mnt/slow/wall.png; chmod 644 /mnt/slow/wall.png""")
    d.config = config() + '\n[[background]]\npath = "/mnt/slow/wall.png"\ncolor = "#1e1f29"\n'
    d.start()


@test("disk", prepare=on_a_disk_that_hangs)
def a_picture_that_is_late(d):
    """It is shown once it can be read. Until then the screen is locked without it."""
    hang(d)
    try:
        d.lock()
        d.assert_locked()
        time.sleep(1)
        color = d.vm.screen().at(0.05, 0.5)
        expect(color == (0x1E, 0x1F, 0x29), f"{color} isn't the color without the picture")
    finally:
        d.vm.root("dmsetup resume slow")
    is_red = lambda color: color[0] > 150 and color[1] < 60
    is_green = lambda color: color[1] > 150 and color[0] < 60
    d.wait(lambda screen: is_red(screen.at(0.05, 0.02)) and is_red(screen.at(0.05, 0.45)), 10, "the picture isn't there")
    screen = d.vm.screen()
    expect(is_green(screen.at(0.05, 0.55)) and is_green(screen.at(0.05, 0.98)), "a part of the picture is missing")
    d.assert_locked()
    d.unlock()


@test("disk", prepare=on_a_disk_that_hangs)
def standby_locks_while_a_disk_hangs(d):
    """It has the picture already, and doesn't wait to hear whether there is a new one."""
    d.run("setsid greetlock standby > /tmp/lock.log 2>&1 &")
    d.vm.wait_for("ls /run/user/1001/greetlock-*.sock")
    time.sleep(1.5)
    hang(d)
    try:
        d.lock()
        d.assert_locked()
        color = d.vm.screen().at(0.05, 0.45)
        expect(color[0] > 150 and color[1] < 60, f"{color} isn't of the picture")
    finally:
        d.vm.root("dmsetup resume slow")
    d.unlock()
    d.vm.root("pkill -x greetlock")


def shader(background, theme="dusk", source=CLOCK):
    def prepare(d):
        d.vm.write("/etc/greetlock/test.frag", source)
        d.vm.root("modprobe -r test_power; modprobe test_power ac_online=on battery_status=charging")
        d.config = config(theme) + f"\n[[background]]\n{background}\n"
        d.start()

    return prepare


def plug(d, where):
    battery = "charging" if where == "on" else "discharging"
    d.vm.root(f"cd /sys/module/test_power/parameters; echo {battery} > battery_status; echo {where} > ac_online")


def red(d):
    """Where nothing else is."""
    color = d.vm.screen().at(0.05, 0.5)
    expect(color[2] in range(198, 203), f"{color} isn't of the shader")
    return color[0]


def cpu_time(d):
    """Of the lock screen, in hundredths of a second."""
    stats = [d.vm.root(f"cat /proc/{pid}/stat").split() for pid in d.processes()]
    return sum(int(stat[13]) + int(stat[14]) for stat in stats)


@test("shader", prepare=shader('shader = "/etc/greetlock/test.frag"\nresolution = 0.5'))
def a_background_moves_without_the_battery(d):
    d.lock()
    d.wait(lambda screen: 15 < screen.at(0.05, 0.5)[0] < 60, 10, "it doesn't move")
    screen = d.vm.screen()
    expect(screen.at(0.05, 0.1)[1] > 200 and screen.at(0.05, 0.9)[1] < 50, "it is upside down")
    d.assert_locked()
    used = cpu_time(d)
    time.sleep(2)
    expect(cpu_time(d) - used > 15, "moving takes no time, so this can't tell whether it does")

    plugged = red(d)
    plug(d, "off")
    # It slows down for 1.5 seconds
    time.sleep(3)
    before, used = red(d), cpu_time(d)
    expect(plugged <= before < plugged + 40, f"it jumps when it comes to rest: {plugged}, {before}")
    time.sleep(5)
    expect(red(d) == before, "it moves on the battery")
    # The clock may change once
    used = cpu_time(d) - used
    print(f"on the battery: {used / 100} s of the CPU in 5 s")
    expect(used <= 15, f"it has nothing to do on the battery, and took {used / 100} s of the CPU")

    plug(d, "on")
    time.sleep(1)
    after = red(d)
    expect(before < after < before + 40, f"it doesn't go on where it was: {before}, {after}")

    # The first picture knows it as well
    d.unlock()
    plug(d, "off")
    d.lock()
    time.sleep(2)
    expect(red(d) == 0, "it moves on the battery")
    d.unlock()


@test("shader", prepare=shader('shader = "/etc/greetlock/test.frag"\nanimate = "always"\nfps = 10'))
def a_background_can_always_move(d):
    plug(d, "off")
    d.lock()
    d.wait(lambda screen: 15 < screen.at(0.05, 0.5)[0], 10, "it doesn't move")
    d.enter("wrong")
    d.wait(says_why, 10, "it doesn't say that it was wrong")
    d.assert_locked()
    # An output that is off asks for nothing
    d.run("swaymsg 'output Virtual-1 power off'")
    time.sleep(1)
    used = cpu_time(d)
    time.sleep(5)
    used = cpu_time(d) - used
    expect(used <= 15, f"nobody sees it, and it took {used / 100} s of the CPU")
    d.run("swaymsg 'output Virtual-1 power on'")
    time.sleep(1)
    before = red(d)
    time.sleep(1)
    expect(red(d) != before, "it doesn't move any more")
    d.unlock()


# As if the screen had been locked a day ago
A_DAY_LATER = (ROOT / "dist/shaders/terminal.frag").read_text().replace("iTime", "(iTime + 86400.0)")


@test("shader", prepare=shader('shader = "/etc/greetlock/test.frag"', source=A_DAY_LATER))
def the_terminal_goes_on_for_days(d):
    # Below the clock and away from the texts, where the signs run
    places = [(0.80 + x / 1000, 0.70 + y / 100) for x in range(0, 190, 2) for y in range(25)]

    def signs():
        screen = d.vm.screen()
        return [screen.at(*place)[1] > 60 for place in places]

    d.lock()
    time.sleep(2)
    before = signs()
    time.sleep(3)
    after = signs()
    changed = sum(a != b for a, b in zip(before, after))
    print(f"{sum(before)} and {sum(after)} of {len(places)} places are lit, {changed} changed")
    expect(sum(before) > 20 and sum(after) > 20, "there are no signs any more")
    expect(changed > 20, "the signs don't move any more")
    d.unlock()


@test("shader", prepare=shader('shader = "glow"\nanimate = "never"'))
def the_lights_of_dusk_start_as_the_picture(d):
    places = [(x / 20, y / 10) for x in range(20) for y in range(1, 10)]
    d.lock()
    time.sleep(1)
    moving = d.vm.screen()
    d.vm.png(d.vm.dir / "glow.png")
    d.unlock()
    d.vm.write("/etc/greetlock/config.toml", config("dusk"))
    d.lock()
    time.sleep(1)
    still = d.vm.screen()
    # Not where the clock and the texts are
    free = [place for place in places if place[0] < 0.25 or place[0] > 0.75]
    for place in free:
        a, b = moving.at(*place), still.at(*place)
        expect(all(abs(x - y) <= 3 for x, y in zip(a, b)), f"{a} instead of {b} at {place}")
    d.unlock()


def moves(d, theme, background=None):
    """How many of 741 places change in two seconds, and the time of the CPU in hundredths of a second."""
    places = [(x / 40, y / 20) for x in range(1, 40) for y in range(1, 20)]
    own = f"\n[[background]]\n{background}\n" if background else ""
    d.vm.write("/etc/greetlock/config.toml", config(theme) + own)
    d.lock()
    time.sleep(1.5)
    before, used = d.vm.screen(), cpu_time(d)
    time.sleep(2)
    used, after = cpu_time(d) - used, d.vm.screen()
    d.assert_locked()
    d.unlock()
    changed = sum(any(abs(a - b) > 2 for a, b in zip(before.at(*place), after.at(*place))) for place in places)
    print(f"{theme} with {background!r}: {changed} places changed, {used / 100} s of the CPU")
    return changed, used


@test("shader", prepare=shader('animate = "never"', theme="aurora"))
def a_config_changes_the_background_of_its_theme(d):
    """Without naming its shader again."""
    changed, used = moves(d, "aurora")
    expect(changed > 40 and used > 30, "the theme doesn't move, so this can't tell whether it stops")
    for theme in ("aurora", "terminal"):
        changed, used = moves(d, theme, 'animate = "never"')
        # The clock may change once, and a cursor blinks
        expect(changed <= 20 and used <= 20, f"{theme} goes on moving")


@test("shader", prepare=shader('shader = "glow"\nanimate = "never"', theme="aurora"))
def a_hidden_background_takes_no_time(d):
    """The one of the theme moves, with one in front of it that doesn't."""
    for theme, background in (
        ("aurora", 'shader = "glow"\nanimate = "never"'),
        ("terminal", 'shader = "glow"\nanimate = "never"'),
        ("aurora", 'color = "#1e1f29"'),
    ):
        changed, used = moves(d, theme, background)
        expect(changed <= 20 and used <= 20, f"{theme} is drawn behind {background!r}")


@test("shader", prepare=shader('shader = "/etc/greetlock/test.frag"\ncolor = "#1e1f29"', source="nonsense"))
def a_broken_shader_locks_as_well(d):
    d.lock()
    d.wait_for_color(BACKGROUND)
    expect("/etc/greetlock/test.frag" in d.vm.root("journalctl -b -t greetlock -o cat"), "it doesn't say what is wrong")
    d.unlock()
    d.vm.root("rm /etc/greetlock/test.frag")
    d.lock()
    d.wait_for_color(BACKGROUND)
    d.unlock()
    d.lock("__EGL_VENDOR_LIBRARY_FILENAMES=/dev/null greetlock")
    d.wait_for_color(BACKGROUND)
    d.unlock()


LINE = """void mainImage(out vec4 color, in vec2 pixel) {
    color = pixel.y > 0.5 * iResolution.y ? vec4(1.0, 0.0, 0.0, 1.0) : vec4(0.0, 0.0, 1.0, 1.0);
}
"""


@test("shader", prepare=shader('shader = "/etc/greetlock/test.frag"\nscene = "zoom"', source=LINE))
def a_background_can_be_as_large_as_the_rest(d):
    d.lock()
    time.sleep(1)
    screen = d.vm.screen()
    # A quarter of the height from below stays where it is, so what is above that goes up
    zoom = 1680 / min(screen.width, screen.height)
    line = 0.75 - 0.25 * zoom
    above, below = screen.at(0.05, line - 0.02), screen.at(0.05, line + 0.02)
    expect(above[0] > 200 > 50 > above[2] and below[2] > 200 > 50 > below[0], f"no line at {line}: {above}, {below}")
    d.unlock()


VEIL = """void mainImage(out vec4 color, in vec2 pixel) {
    color = vec4(1.0, 0.0, 0.0, 0.5);
}
"""


@test("shader", prepare=shader('shader = "/etc/greetlock/test.frag"\noverlay = true\nz = 1000\nresolution = 0.5', source=VEIL))
def a_shader_can_be_in_front(d):
    d.lock()
    time.sleep(1)
    screen = d.vm.screen()
    red, _, blue = screen.at(0.05, 0.5)
    expect(125 < red < 180 and blue > 20, f"{red}, {blue} isn't half of each")
    # The clock is behind it as well
    brightest = max(min(screen.at(x / 200, y / 200)) for x in range(80, 121) for y in range(20, 60))
    expect(90 < brightest < 150, f"{brightest}: the clock isn't there, or not behind it")
    d.unlock()


HALVES = """void mainImage(out vec4 color, in vec2 pixel) {
    color = pixel.x < 0.5 * iResolution.x ? vec4(1.0, 0.0, 0.0, 1.0) : vec4(0.0, 0.0, 1.0, 1.0);
}
"""
GLASS = """shader = "/etc/greetlock/test.frag"
[[shape]]
at = { anchor = "center", y = "-5%" }
width = 400
height = 200
color = "#00000000"
blur = { passes = 3, size = 8, noise = 0, contrast = 1, brightness = 1, vibrancy = 0 }
"""


@test("shader", prepare=shader(GLASS, source=HALVES))
def a_shape_blurs_what_is_behind_it(d):
    d.lock()
    time.sleep(1)
    screen = d.vm.screen()
    d.vm.png(d.vm.dir / "glass.png")
    # Right next to the edge between the colors, in the shape and below it
    for x, there in ((0.495, 0), (0.505, 2)):
        inside, outside = screen.at(x, 0.45), screen.at(x, 0.62)
        expect(min(inside[0], inside[2]) > 60, f"it isn't blurred: {inside} at {x}")
        expect(outside[there] > 250 and outside[2 - there] < 5, f"it is blurred outside of the shape: {outside} at {x}")
    # The right way round, and only there
    left, right = screen.at(0.38, 0.45), screen.at(0.62, 0.45)
    expect(left[0] > 200 > 50 > left[2] and right[2] > 200 > 50 > right[0], f"{left} and {right} at its ends")
    d.unlock()


@test("shader", compositors=("cage",), prepare=nothing)
def the_login_screen_keeps_its_shaders(d):
    """The user of greetd has no home, where the driver would keep what it compiled."""
    d.vm.root("rm -rf /var/cache/greetlock/*")
    d.config = config("dusk") + '\n[[background]]\nshader = "glow"\n'
    d.wait_for_color = lambda *_: None
    with greeter_of(d):
        d.wait(lists, 20, "the login screen doesn't show who there is")
        d.vm.wait_for("find /var/cache/greetlock -type f | grep -q .", 5)


CURSOR = """[general]
font = "monospace"
[[background]]
color = "#000000"
[[input]]
at = { anchor = "left", x = 100 }
color = "#000000"
border = 0
radius = 0
font_size = 60
height = 80
width = 900
text_color = "#ff0000"
dot = "*"
placeholder = ""
fail_text = ""
align = "left"
cursor = true
"""


@test("shader", prepare=lambda d: d.start())
def the_cursor_blinks(d):
    with_config(d, CURSOR)
    d.lock()

    def seen(seconds):
        """How many of the pictures show something in the field, which is only the cursor."""
        end, pictures = time.monotonic() + seconds, []
        while time.monotonic() < end:
            pictures.append(d.vm.screen().count((255, 0, 0), 60) > 100)
        print(f"{sum(pictures)} of {len(pictures)}")
        return pictures

    pictures = seen(4)
    expect(any(pictures) and not all(pictures), "it doesn't blink")
    d.unlock()


@test("shader", prepare=lambda d: d.start())
def a_held_key_goes_on_evenly(d):
    # So slow that each key comes long before the one before it is there
    slow = CURSOR.replace("font_size = 60", "font_size = 20").replace("cursor = true", "cursor = false")
    with_config(d, slow + "\n[animation]\ndots = { ms = 1000 }\n")
    d.lock()

    def width():
        """How far the characters go."""
        screen = d.vm.screen()
        reds = screen.pixels[::3]
        return max((i % screen.width for i, red in enumerate(reds) if red > 100), default=0) - 100

    d.vm.hold("x", 2)
    on_the_way = width()
    time.sleep(2)
    there = width()
    print(f"{on_the_way} of {there}")
    expect(there > 100, "the key doesn't repeat")
    expect(on_the_way > there * 0.5, "they wait until the key is released")
    d.vm.press("ctrl", "u")
    d.unlock()


# The clock of the backgrounds again, on the right half, in front and never at rest
CLOCK_IN_FRONT = CLOCK.replace("0.3);", "pixel.x > 0.5 * iResolution.x ? 1.0 : 0.0);")


@test("shader", prepare=shader('shader = "/etc/greetlock/test.frag"'))
def a_background_sets_off_at_once(d):
    d.vm.write("/etc/greetlock/beside.frag", CLOCK_IN_FRONT)
    d.config += '\n[[background]]\nshader = "/etc/greetlock/beside.frag"\noverlay = true\nanimate = "always"\nz = 1000\n'
    d.vm.write("/etc/greetlock/config.toml", d.config)

    def together(how):
        d.lock()
        time.sleep(2)
        screen = d.vm.screen()
        moved, passed = screen.at(0.05, 0.5)[0], screen.at(0.95, 0.5)[0]
        print(f"{how}: {moved / 10} s of {passed / 10} s")
        expect(passed > 10, "nothing moves")
        expect(passed - moved <= 2, f"{how} it lost {(passed - moved) / 10} s")
        d.unlock()

    # Which has to ask first whether the machine is plugged in
    together("on its own")
    d.run("setsid greetlock standby > /tmp/lock.log 2>&1 &")
    d.vm.wait_for("ls /run/user/1001/greetlock-*.sock")
    time.sleep(1.5)
    together("from standby")
    d.vm.root("pkill -x greetlock")


@test("shader", prepare=shader('shader = "/etc/greetlock/test.frag"'))
def standby_knows_the_battery(d):
    d.run("setsid greetlock standby > /tmp/lock.log 2>&1 &")
    d.vm.wait_for("ls /run/user/1001/greetlock-*.sock")
    time.sleep(1.5)
    plug(d, "off")
    d.lock()
    time.sleep(2)
    expect(red(d) == 0, "it moves on the battery, or began while it was waiting")
    plug(d, "on")
    d.wait(lambda screen: 10 < screen.at(0.05, 0.5)[0] < 60, 10, "it doesn't move when the machine is plugged in")
    d.unlock()
    d.vm.root("pkill -x greetlock")


# At rest: the battery pays for whatever goes on while nobody looks. Counts, since they are the same on every machine

# All that could want to do something all the time: a clock with seconds, a command, and a background that moves
BUSY = """
[[background]]
shader = "/etc/greetlock/test.frag"
animate = "always"

[[label]]
text = "{time:%H:%M:%S}"
at = { anchor = "bottom", y = "40%" }

[[label]]
command = ["sh", "-c", "echo >> /tmp/runs-$USER; date +%S"]
interval = 1
at = { anchor = "bottom", y = "45%" }
"""


def busy(d):
    shader("path = \"\"")(d)
    d.vm.write("/etc/greetlock/config.toml", d.vm.root("cat /etc/greetlock/config.toml") + BUSY)


def with_frames(prepare=lambda d: d.start()):
    """sway writes down what it is told, so that frames can be counted."""
    def prepared(d):
        d.environment = "WAYLAND_DEBUG=server"
        prepare(d)

    return prepared


@test("robust")
def only_a_fade_from_a_picture_sees_the_desktop(d):
    """Otherwise the compositor isn't even asked for the protocols, so it can refuse them."""
    good, log = d.vm.root("cat /etc/greetlock/config.toml"), f"/tmp/sway-{d.user}.log"
    before = d.environment
    try:
        with_frames()(d)
        for fade in ["none", "compositor", "capture"]:
            with_config(d, good.replace('fade = "capture"', f'fade = "{fade}"'))
            size = int(d.vm.root(f"cat {log} | wc -c"))
            d.run("greetlock")
            # Before anybody else asks for something
            bound = d.vm.root(f"tail -c +{size + 1} {log} | grep -o 'wl_registry[@#].*bind(.*'")
            d.assert_locked()
            expect("ext_session_lock_manager_v1" in bound, f"no log of the protocol: {bound}")
            for protocol in ["capture", "screencopy"]:
                expect((protocol in bound) == (fade == "capture"), f"{fade}: {bound}")
            d.unlock()
    finally:
        d.environment = before
        with_config(d, good)


def times_woken(d):
    """How often each thread of greetlock has waited for something, and it came."""
    pids = " ".join(d.vm.root("pgrep -x greetlock").split())
    lines = d.vm.root(f"for p in {pids}; do grep -H ^voluntary /proc/$p/task/*/status; done; true").splitlines()
    return {line.split(":")[0]: int(line.split()[-1]) for line in lines}


def at_rest(d, seconds=60):
    """How often greetlock is woken up in a minute, how many frames there are, and how often the command ran."""
    log = f"/tmp/sway-{d.user}.log"
    ran = f"cat /tmp/runs-{d.user} 2> /dev/null | wc -l"
    size, runs, before = int(d.vm.root(f"cat {log} | wc -c")), int(d.vm.root(ran)), times_woken(d)
    time.sleep(seconds)
    after = times_woken(d)
    woken = sum(count - before.get(thread, 0) for thread, count in after.items())
    frames = int(d.vm.root(rf"tail -c +{size + 1} {log} | grep -cE 'wl_surface[@#][0-9]+\.commit' ; true"))
    runs = int(d.vm.root(ran)) - runs
    print(f"in {seconds} s: woken {woken} times, {frames} frames, {runs} commands")
    return woken, frames, runs


@test("rest", prepare=with_frames(busy), idle=True)
def standby_does_nothing(d):
    d.run("setsid greetlock standby > /tmp/lock.log 2>&1 &")
    d.vm.wait_for("ls /run/user/1001/greetlock-*.sock")
    time.sleep(3)
    woken, frames, runs = at_rest(d, 10)
    expect(woken <= 2 and frames == 0 and runs == 0, f"new: woken {woken} times, {frames} frames, {runs} commands")
    before = int(d.vm.root("cat /tmp/runs-alice | wc -l"))
    d.lock()
    d.vm.wait_for(f"test $(cat /tmp/runs-alice | wc -l) -ge {before + 3}", 5)
    d.unlock()
    for change in ["disable", "enable"] * 2:
        d.run(f"swaymsg 'output Virtual-1 {change}'")
        time.sleep(1)
    time.sleep(2)
    woken, frames, runs = at_rest(d, 45)
    expect(woken <= 2 and frames == 0 and runs == 0, f"later: woken {woken} times, {frames} frames, {runs} commands")
    d.vm.root("pkill -x greetlock")


@test("rest", prepare=with_frames(busy), idle=True)
def nothing_happens_while_the_display_is_off(d):
    d.lock()
    time.sleep(1)
    _, frames, runs = at_rest(d, 5)
    expect(frames > 20 and runs >= 3, f"it doesn't move, so this can't tell: {frames} frames, {runs} commands")
    d.run("swaymsg 'output Virtual-1 power off'")
    time.sleep(3)
    woken, frames, runs = at_rest(d, 45)
    expect(woken <= 3 and frames == 0 and runs == 0, f"woken {woken} times, {frames} frames, {runs} commands")
    d.run("swaymsg 'output Virtual-1 power on'")
    time.sleep(1)
    _, frames, runs = at_rest(d, 5)
    expect(frames > 20 and runs >= 3, f"it doesn't go on: {frames} frames, {runs} commands")
    d.unlock()


@test("rest", prepare=with_frames(busy), idle=True)
def nothing_happens_once_it_has_turned_the_display_off(d):
    text = d.vm.root("cat /etc/greetlock/config.toml")
    d.vm.write("/etc/greetlock/config.toml", text.replace("[general]", "[general]\ndisplay_off = { ac = 3 }"))
    d.lock()
    wait_until_lit(d, False)
    time.sleep(3)
    woken, frames, runs = at_rest(d, 30)
    expect(woken <= 3 and frames == 0 and runs == 0, f"woken {woken} times, {frames} frames, {runs} commands")
    d.vm.press("x")
    wait_until_lit(d)
    _, frames, runs = at_rest(d, 2)
    expect(frames > 8 and runs >= 1, f"it doesn't go on: {frames} frames, {runs} commands")
    # It may be off again by now, and then the first key only turns it on
    d.vm.press("esc")
    wait_until_lit(d)
    d.unlock()


@test("rest")
def the_battery_has_a_time_of_its_own(d):
    d.vm.root("modprobe test_power")
    plug(d, "on")
    goes_off(d, 0, 4)
    d.lock()
    stays(d, True, 6)
    # That time is over already, counted from the same moment
    plug(d, "off")
    took = wait_until_lit(d, False, 2)
    print(f"off {took:.1f} s after it was unplugged")
    plug(d, "on")
    stays(d, False, 2)
    d.vm.press("x")
    wait_until_lit(d)
    stays(d, True, 6)
    d.unlock()


@test("rest")
def displays_that_go_when_they_are_turned_off(d):
    """Some do, and come back. sway remembers that they were off, whoever is there by then."""
    goes_off(d)
    d.lock()
    wait_until_lit(d, False)
    d.run("swaymsg 'output Virtual-1 disable'")
    time.sleep(1)
    d.run("swaymsg 'output Virtual-1 enable'")
    stays(d, False, 2)
    d.vm.press("x")
    wait_until_lit(d, seconds=3)
    d.wait_for_color(BACKGROUND)
    d.assert_locked()
    # Somebody comes while it isn't there, but another one
    d.run("swaymsg create_output")
    time.sleep(0.5)
    wait_until_lit(d, False)
    d.run("swaymsg 'output Virtual-1 disable'")
    time.sleep(1)
    d.vm.press("x")
    time.sleep(0.5)
    d.run("swaymsg 'output Virtual-1 enable'")
    wait_until_lit(d, seconds=3)
    d.wait_for_color(BACKGROUND)
    d.unlock()


@test("rest")
def off_while_the_compositor_fades(d):
    """Its fade needs frames too, and an output that is off has none: neither the lock nor the unlock may wait for them."""
    goes_off(d, 1, 1)
    text = d.vm.root("cat /etc/greetlock/config.toml").replace('fade = "capture"', 'fade = "compositor"')
    text = re.sub(r"\n(fade_in|fade_out) = .*", r"\n\1 = { ms = 1500 }", text)
    d.vm.write("/etc/greetlock/config.toml", text)
    with_fingerprint(d)
    with Reader(d.vm) as reader:
        # The time is over before the fade is, which is still seen to its end
        d.run("greetlock > /tmp/lock.log 2>&1 &")
        d.vm.wait_for("pgrep -x greetlock", 5, 0.05)
        stays(d, True, 1.4)
        wait_until_lit(d, False)
        d.vm.press("x")
        wait_until_lit(d)
        d.wait_for_color(BACKGROUND)
        d.assert_locked()
        reader.wait_for("VerifyStart")
        wait_until_lit(d, False)
        started = time.monotonic()
        reader.say("signal 0 verify-match")
        wait_until_lit(d, seconds=1)
        d.vm.wait_for("! pgrep -x greetlock", 4, 0.05)
        print(f"unlocked after {time.monotonic() - started:.1f} s, of which the fade is 1.5 s")
        d.wait_for_desktop()

        # In the middle of the fade, by somebody else. The last frame is the whole lock screen all the same, not one
        # that the fade got stuck in, and no other can come before the display is on
        d.run("greetlock > /tmp/lock.log 2>&1 &")
        time.sleep(0.4)
        d.run("swaymsg 'output * power off'")
        reader.wait_for("VerifyStart", 2)
        time.sleep(1.5)
        screen = d.processes()[-2]
        d.vm.root(f"kill -STOP {screen}")
        d.run("swaymsg 'output * power on'")
        for _ in range(5):
            time.sleep(0.1)
            color = d.vm.screen().at(0.05, 0.6)
            expect(all(abs(a - b) <= 2 for a, b in zip(color, BACKGROUND)), f"stuck in the fade, with {color}")
        d.vm.root(f"kill -CONT {screen}")
        d.run("swaymsg 'output * power off'")
        time.sleep(1)
        reader.say("signal 0 verify-match")
        wait_until_lit(d, seconds=2)
        d.vm.wait_for("! pgrep -x greetlock", 4, 0.05)
        d.wait_for_desktop()


@test("rest")
def keys_from_before_it_was_off_are_typed(d):
    """The compositor is slow, and passes them on when greetlock already wants the display to be off."""
    goes_off(d)
    d.lock()
    time.sleep(1)
    d.vm.type("alice-pa")
    d.vm.root("pkill -STOP -x sway")
    d.vm.type("ss")
    time.sleep(3)
    d.vm.root("pkill -CONT -x sway")
    time.sleep(0.5)
    d.vm.press("ret")
    d.wait_for_desktop()
    said = d.vm.root("journalctl -b -t greetlock -o cat | grep -c 'while Darkening'")
    expect(said != "0", "it never wanted to turn the display off, so this shows nothing")


@test("rest", prepare=with_frames())
def leaves_the_displays_to_others(d):
    """With both times 0 another program turns them off and on, and greetlock doesn't even ask how they are. Only a finger
    is nothing that such a program could hear."""
    goes_off(d, 0, 0)
    with_fingerprint(d)
    asks = "grep -c zwlr_output_power_v1 /tmp/sway-alice.log; true"
    with Reader(d.vm) as reader:
        d.lock()
        reader.wait_for("VerifyStart")
        d.run("swaymsg 'output * power off'")
        wait_until_lit(d, False)
        d.vm.press("x")
        d.vm.click(0.3, 0.3)
        reader.say("signal 0 verify-no-match")
        stays(d, False, 1)
        d.vm.root(f"kill -KILL {d.processes()[1]}")
        reader.wait_for("VerifyStart", 3)
        stays(d, False, 1)
        d.run("swaymsg create_output")
        stays(d, False, 1)
        expect(d.vm.root(asks) == "0", "it asked for the power of a display")
        # The new one is on, and whoever wants this one to be off still may
        d.run("swaymsg 'output HEADLESS-1 unplug'")
        reader.say("signal 0 verify-match")
        d.vm.wait_for("! pgrep -x greetlock", 3, 0.05)
        wait_until_lit(d, seconds=2)
        d.wait_for_desktop()


@test("rest")
def others_turn_displays_on_as_well(d):
    goes_off(d)
    d.lock()
    wait_until_lit(d, False)
    d.run("swaymsg 'output * power on'")
    d.wait_for_color(BACKGROUND)
    # They can be seen, so this is typed
    d.unlock()
    # One that is new has somebody next to it
    d.lock()
    wait_until_lit(d, False)
    d.run("swaymsg create_output")
    wait_until_lit(d, seconds=3)
    # One that was off before is left as it is
    d.unlock()
    d.run("swaymsg 'output Virtual-1 power off'")
    d.run("greetlock > /dev/null 2>&1 &")
    time.sleep(6)
    d.vm.press("x")
    stays(d, False, 1)
    d.enter("alice-pass")
    d.vm.wait_for("! pgrep -x greetlock", 5)


@test("rest", prepare=with_frames(), idle=True)
def a_locked_screen_rests(d):
    # Also with PAM waiting for a password
    start_check(d, "lock")
    d.lock()
    wait_for_pam(d, True)
    time.sleep(3)
    # The clock changes once. Each thread that draws it is woken up a few times. Something that runs each second: 60 times
    woken, frames, _ = at_rest(d)
    expect(woken <= 30 and frames <= 2, f"woken {woken} times, {frames} frames")
    wait_for_pam(d, True)
    d.unlock()


@test("rest", compositors=("direct",), prepare=nothing, idle=True)
def the_login_screen_rests(d):
    d.config = config() + BUSY.replace("[[background]]", "[[background]]\ncolor = \"#1e1f29\"")
    with greeter_of(d):
        d.user = "greeter"
        d.vm.wait_for("test $(cat /tmp/runs-greeter | wc -l) -ge 3", 10)
        # Another terminal is on the screen
        d.vm.root("chvt 3")
        time.sleep(3)
        woken, _, runs = at_rest(d)
        # Also for each device that the kernel says something about. The clock alone would be 60 times
        expect(woken <= 20 and runs == 0, f"away: woken {woken} times, {runs} commands")
        d.vm.root("chvt 1")
        time.sleep(1)
        _, _, runs = at_rest(d, 5)
        expect(runs >= 3, "it doesn't go on")

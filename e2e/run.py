"""Runs the end-to-end tests, several at once and each in a virtual machine of its own.

    python3 -B e2e/run.py               all of them
    python3 -B e2e/run.py lock          the groups or tests with this in their name
    python3 -B e2e/run.py --list
    python3 -B e2e/run.py --attach NAME lock/sway     in a VM started with `vm.py up NAME`

Environment: GREETLOCK_BINARY (default: target/debug/greetlock), GREETLOCK_JOBS (VMs at once, default: what this machine
has room for), GREETLOCK_PART (2/7 for the second of seven parts of them, which take about as long as each other).
"""

import concurrent.futures
import contextlib
import os
import sys
import time
import traceback

import tests
from desktop import ROOT, VM, Desktop, install
from vm import Once, jobs, share

BINARY = os.environ.get("GREETLOCK_BINARY", ROOT / "target/debug/greetlock")
# How many seconds the long ones take. Only for sharing them out: a wrong one costs time, nothing else
SECONDS = {
    "standby_does_nothing": 95,
    "nothing_happens_while_the_display_is_off": 90,
    "pam_asks_for_a_code": 80,
    "an_old_check_starts_over": 78,
    "the_login_screen_rests": 72,
    "a_locked_screen_rests": 66,
    "back_to_the_lock_screen_if_no_login_screen_comes": 64,
    "wrong_passwords_elsewhere_count": 62,
    "nothing_happens_once_it_has_turned_the_display_off": 51,
    "only_answers_are_counted": 47,
    "pam_starts_when_the_config_says": 38,
    "wrong_passwords_do_not_unlock": 37,
    "the_display_goes_off": 36,
    "its_display_goes_off": 35,
    "a_restarted_service_goes_on_locking": 30,
    "no_request_of_logind_is_lost": 26,
    "a_background_can_always_move": 25,
    "its_display_comes_back": 25,
    "a_reader_in_the_list_of_pam": 25,
    "a_background_moves_without_the_battery": 21,
    "others_turn_displays_on_as_well": 19,
    "the_battery_has_a_time_of_its_own": 18,
    "standby_knows_the_battery": 18,
    "another_one_takes_over_after_a_crash": 18,
    "the_lights_of_dusk_start_as_the_picture": 17,
    "a_broken_shader_locks_as_well": 17,
    "outputs_come_and_go": 17,
}
OTHERS = 10
# So many tests that only wait run besides the others
IDLE = 4


def groups():
    """Name → (compositor, tests)"""
    found = {}
    for test in tests.ALL:
        for compositor in test.compositors:
            found.setdefault(f"{test.group}/{compositor}", (compositor, []))[1].append(test)
    return found


def seconds(test):
    return SECONDS.get(test.__name__, OTHERS)


@Once
def installed():
    """What all tests start from."""
    with VM("installed", saves=True) as vm:
        install(vm, BINARY)
        return vm.save()


@Once
def logged_in(compositor):
    with VM(f"logged-in-{compositor}", start=installed(), saves=True) as vm:
        Desktop(vm, compositor).start()
        return vm.save()


def run_test(group, compositor, test, attach=None):
    name = f"{group}/{test.__name__}"
    vm = None
    started = time.monotonic()
    try:
        if attach:
            vm = VM.attach(attach)
            install(vm, BINARY)
        else:
            saved = installed() if test.prepare else logged_in(compositor)
            started = time.monotonic()
            vm = VM(name.replace("/", "-"), start=saved)
            vm.boot()
        desktop = Desktop(vm, compositor)
        if test.prepare or attach:
            (test.prepare or Desktop.start)(desktop)
        test(desktop)
        print(f"{group:16} ok    {test.__name__} ({time.monotonic() - started:.1f} s)", flush=True)
        return None
    except Exception as error:  # noqa: BLE001 - whatever it is, the others still run
        where = traceback.extract_tb(error.__traceback__)
        line = next((f.lineno for f in reversed(where) if f.filename.endswith("tests.py")), "?")
        lines = [f"FAIL  {test.__name__} ({time.monotonic() - started:.1f} s) tests.py:{line}: {error}"]
        with contextlib.suppress(Exception):
            log = vm.root("journalctl -n 12 --no-pager -t greetlock -t greetlock-handover -o cat | cut -c1-200; "
                          "tail -n 6 /tmp/greeter.log | cut -c1-200", check=False)
            lines += [f"      | {text}" for text in log.splitlines()]
            vm.png(vm.dir / "at-the-end.png")
        print("\n".join(f"{group:16} {line}" for line in lines), flush=True)
        return name
    finally:
        if attach and vm:
            vm.detach()
        elif vm:
            vm.stop()


def main():
    arguments = sys.argv[1:]
    attach = None
    if arguments[:1] == ["--attach"]:
        attach, arguments = arguments[1], arguments[2:]
    listing = "--list" in arguments
    wanted = [a for a in arguments if a != "--list"]
    chosen = {}
    for name, (compositor, all_tests) in groups().items():
        some = [t for t in all_tests if not wanted or any(w in f"{name}/{t.__name__}" for w in wanted)]
        if some:
            chosen[name] = (compositor, some)
    if listing:
        for name, (_, some) in chosen.items():
            print(*(f"{name}/{t.__name__}" for t in some), sep="\n")
        return
    started = time.monotonic()
    each = [(name, compositor, test, attach) for name, (compositor, some) in chosen.items() for test in some]
    if not attach:
        each = share(each, lambda one: seconds(one[2]))
    with (concurrent.futures.ThreadPoolExecutor(1 if attach else jobs()) as pool,
          concurrent.futures.ThreadPoolExecutor(1 if attach else IDLE) as idle):
        running = [(idle if one[2].idle else pool).submit(run_test, *one) for one in each]
        results = [test.result() for test in running]
    failed = [name for name in results if name]
    print(f"\n{len(results) - len(failed)} passed, {len(failed)} failed, {time.monotonic() - started:.0f} s")
    if failed or not results:
        sys.exit("\n".join(["failed:", *failed]))


if __name__ == "__main__":
    main()

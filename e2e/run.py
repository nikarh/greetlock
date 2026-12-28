"""Runs the end-to-end tests in virtual machines, several at once. A long group is split over more than one.

    python3 -B e2e/run.py               all of them
    python3 -B e2e/run.py lock          the groups or tests with this in their name
    python3 -B e2e/run.py --list
    python3 -B e2e/run.py --attach NAME lock/sway     in a VM started with `vm.py up NAME`

Environment: GREETLOCK_BINARY (default: target/debug/greetlock), GREETLOCK_JOBS (VMs at once, default: what this machine
has room for), GREETLOCK_PART (2/7 for the second of seven parts of them, which take about as long as each other).
"""

import concurrent.futures
import math
import os
import sys
import time
import traceback

import tests
from desktop import ROOT, VM, Desktop, install
from vm import jobs, share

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
# Of a virtual machine, as long as there is more than one test for it. Each takes a quarter of a minute to start
LONGEST = 100


def groups():
    """Name → (compositor, tests)"""
    found = {}
    for test in tests.ALL:
        for compositor in test.compositors:
            found.setdefault(f"{test.group}/{compositor}", (compositor, []))[1].append(test)
    return found


def seconds(some):
    return sum(SECONDS.get(test.__name__, OTHERS) for test in some)


def split(some):
    """A group's tests in parts of about the same length. Each test can be the first one of a virtual machine."""
    parts = math.ceil(seconds(some) / LONGEST)
    share, found = seconds(some) / parts, [[]]
    for test in some:
        if found[-1] and seconds(found[-1]) + seconds([test]) / 2 > share:
            found.append([])
        found[-1].append(test)
    return found


def run_group(name, compositor, selected, attach=None, part=0):
    results = []

    class Lines(list):
        """Printed at once, with the name since several groups run."""

        def append(self, line):
            print(f"{name:16} {line}", flush=True)

    lines = Lines()
    context = VM.attach(attach) if attach else VM(name.replace("/", "-") + (f"-{part}" if part else ""))
    try:
        vm = context if attach else context.__enter__()
        install(vm, BINARY)
        desktop = Desktop(vm, compositor)
        clean = False
        for test in selected:
            started = time.monotonic()
            try:
                if not clean:
                    test.prepare(desktop)
                test(desktop)
                clean = test.keeps_clean
                results.append((f"{name}/{test.__name__}", None))
                lines.append(f"ok    {test.__name__} ({time.monotonic() - started:.1f} s)")
            except Exception as error:  # noqa: BLE001 - whatever it is, the others still run
                clean = False
                results.append((f"{name}/{test.__name__}", error))
                where = traceback.extract_tb(error.__traceback__)
                line = next((f.lineno for f in reversed(where) if f.filename.endswith("tests.py")), "?")
                lines.append(f"FAIL  {test.__name__} ({time.monotonic() - started:.1f} s) tests.py:{line}: {error}")
                log = vm.root("journalctl -n 12 --no-pager -t greetlock -t greetlock-handover -o cat | cut -c1-200; "
                              "tail -n 6 /tmp/greeter.log | cut -c1-200", check=False)
                for text in log.splitlines():
                    lines.append(f"      | {text}")
                vm.png(vm.dir / f"{test.__name__}.png")
    except Exception as error:  # noqa: BLE001
        results.append((name, error))
        lines.append(f"FAIL  {name}: {error}")
    finally:
        if attach:
            context.detach()
        else:
            context.stop()
    return results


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
    if attach:
        parts = [(name, *group, attach) for name, group in chosen.items()]
    else:
        parts = [(name, compositor, some, None, part) for name, (compositor, tests_of_it) in chosen.items()
                 for part, some in enumerate(split(tests_of_it))]
        # Starting a machine and its desktop takes a while too
        parts = share(parts, lambda part: 20 + seconds(part[2]))
    with concurrent.futures.ThreadPoolExecutor(1 if attach else jobs()) as pool:
        running = [pool.submit(run_group, *part) for part in parts]
        results = [result for group in running for result in group.result()]
    failed = [name for name, error in results if error]
    print(f"\n{len(results) - len(failed)} passed, {len(failed)} failed, {time.monotonic() - started:.0f} s")
    if failed or not results:
        sys.exit("\n".join(["failed:", *failed]))


if __name__ == "__main__":
    main()

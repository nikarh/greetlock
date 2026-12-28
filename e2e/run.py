"""Runs the end-to-end tests: every group in a virtual machine of its own, several at once.

    python3 -B e2e/run.py               all of them
    python3 -B e2e/run.py lock          the groups or tests with this in their name
    python3 -B e2e/run.py --list
    python3 -B e2e/run.py --attach NAME lock/sway     in a VM started with `vm.py up NAME`

Environment: GREETLOCK_BINARY (default: target/debug/greetlock), GREETLOCK_JOBS (VMs at once, default 3).
"""

import concurrent.futures
import os
import sys
import time
import traceback

import tests
from desktop import ROOT, VM, Desktop, install

BINARY = os.environ.get("GREETLOCK_BINARY", ROOT / "target/debug/greetlock")
JOBS = int(os.environ.get("GREETLOCK_JOBS", "3"))


def groups():
    """Name → (compositor, tests)"""
    found = {}
    for test in tests.ALL:
        for compositor in test.compositors:
            found.setdefault(f"{test.group}/{compositor}", (compositor, []))[1].append(test)
    return found


def run_group(name, compositor, selected, attach=None):
    results = []

    class Lines(list):
        """Printed at once, with the name since several groups run."""

        def append(self, line):
            print(f"{name:16} {line}", flush=True)

    lines = Lines()
    context = VM.attach(attach) if attach else VM(name.replace("/", "-"))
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
    with concurrent.futures.ThreadPoolExecutor(1 if attach else JOBS) as pool:
        running = [pool.submit(run_group, name, *group, attach) for name, group in chosen.items()]
        results = [result for group in running for result in group.result()]
    failed = [name for name, error in results if error]
    print(f"\n{len(results) - len(failed)} passed, {len(failed)} failed, {time.monotonic() - started:.0f} s")
    if failed or not results:
        sys.exit("\n".join(["failed:", *failed]))


if __name__ == "__main__":
    main()

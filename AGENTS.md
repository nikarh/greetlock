# greetlock

A Wayland lock screen and greetd login screen in Rust. Read `docs/design.md` before changing how processes, the lock
or switching users work: most of it is the way it is for security.

- Add dependencies with `cargo add`, never by writing version numbers. Few and light ones: this holds passwords.
- `mise run check` (format, clippy, tests, cargo-deny) before each commit. Conventional commits, one per logical change.
- `main` only changes through pull requests, squashed: the title becomes the commit. CI runs the VM tests on each. Releases
  are described in `docs/releasing.md`.
- Anything that needs root, PAM, logind, greetd or a compositor is only ever run in the VMs of `e2e/`, never on the
  machine itself nor in a container on it. Unit tests are fine anywhere. `mise run e2e`, or `python3 -B e2e/run.py NAME`.
  Here only the tests of what you changed: CI runs all of them, in parallel, and faster than one machine can.
- A change of what the lock screen does needs a VM test. One of security needs a test that fails without it.
- A frame of all displays has 11 ms, on the thread that hears the keys: nothing waits there. `mise run bench` after changing
  what is drawn or how, with nothing else running.
- `unsafe` only in the crates that are there for a system interface (`os`, `secret`, `pam`, `fontconfig`, `gl`), with a
  comment that says why it is sound. What they offer is safe to call, whatever the caller does. The binary, `render` and
  `bus` forbid it.
- Typed text only lives in `Secret`. Never put it into a `String`, a log, an error or a message to a thread.
- The lock screen must always come up: a broken config, a missing font or image, no GPU are no reasons not to lock.
- Nothing on the screen moves or resizes while typing, on errors, or when the time changes.
- Describe changes in general terms, without details of a particular machine.

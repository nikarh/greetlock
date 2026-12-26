# The boot splash

`greetlock-splash` replaces Plymouth: it asks for the disk's password or PIN, shows what the boot is doing, what went
wrong and how long it still takes, and hands the screen to the login screen. It reads the same config as the lock and
login screens and draws with the same code.

This is the design. What is done is ticked off under [Milestones](#milestones).

## Scope

- Only an initramfs with systemd (mkinitcpio's `systemd` hook, dracut), systemd 255 or newer. Prompts, steps and errors
  come from systemd, and a busybox initramfs has none of them.
- No Plymouth themes or theme scripts. The look is in greetlock's config.
- `greetlock-splash` is a binary and a package of its own, which conflicts with `plymouth`. The lock and login screens
  work without it.

## Processes

```text
systemd (initramfs) ── greetlock-splash.service ── greetlock-splash
```

One process, one thread and one loop. It starts in the initramfs, goes along into the real system, and ends when the
login screen is there. It isn't started again from the real system: that would let go of the screen in between.

- `SurviveFinalKillSignal=yes` and `IgnoreOnIsolate=yes` keep it alive when systemd changes over.
- Just before that, `greetlock-splash new-root /sysroot` makes it change its root, so that it sees the real `/run`,
  `/dev` and `/var` afterwards. The connection to systemd ends there and is made again.
- Everything it needs is loaded before the first change of the root.

**If it dies, the machine still boots.** `ExecStopPost=` removes `/run/plymouth/pid`, and `OnFailure=` starts systemd's
own prompt on the console. That covers a crash, no display, and a config that can't be read. The kernel undoes the rest:
it drops the DRM master and the grabbed keyboards with the process, and the console's modes were never changed.

## The screen

Straight on KMS with dumb buffers, drawn by the CPU painter. No Mesa, no Wayland, no libinput.

- All displays of all graphics cards, each with its own scale. The mode the firmware or the driver has set is kept, so
  that the picture doesn't go dark.
- A firmware framebuffer (`simpledrm`) is used at once. When the card's own driver takes over, its displays are opened
  before the old one is let go. Plymouth waits up to 8 seconds for the driver instead, and on some machines the prompt
  then never appears (Plymouth 264, 310, 355, Omarchy 23459). There is no time limit here: whichever display appears, at
  any time, gets the current picture.
- A card is only closed when it is gone, and the state of the screen doesn't belong to a display. Most crashes and hangs
  of Plymouth come from there (366, 368, 349, 346, 285).
- `panel orientation` is followed, as is a display made of tiles.
- Only what changed is drawn. Nothing is drawn while nothing changes.

The text console can't get in front: the kernel doesn't let it draw while somebody is the DRM master. So the virtual
terminal stays in text mode. Plymouth and Omarchy switch it to graphics mode and turn its keyboard off, and whoever
fails to restore both leaves a black screen that takes no keys (Plymouth 356, 360, Omarchy 22708).

## The keyboard

Read from `/dev/input` and grabbed (`EVIOCGRAB`), so that a password doesn't also go to the terminal behind it. New
keyboards are found through the kernel's events.

- The keymap is compiled when the initramfs is built, from `/etc/vconsole.conf` or `[splash]` in the config. The image
  then has one file instead of all of xkb's data, and a wrong layout shows when building and not at the prompt.
- Caps lock and num lock start as the keyboard's lights say.
- Keys that are typed before the prompt appears count for it.
- With a grabbed keyboard, Ctrl+Alt+Del and the power key don't reach anybody else. The splash passes both on to
  systemd.

Typed text lives only in `Secret`, and goes from there straight into the socket of who asked.

## Prompts

The splash is a [password agent](https://systemd.io/PASSWORD_AGENTS/): it watches `/run/systemd/ask-password`. Everything
that asks through systemd works without the splash knowing it: LUKS passwords, recovery keys, TPM2 PINs, FIDO2 and
PKCS#11 PINs.

- The question is shown as it was asked: "Please enter TPM2 PIN:".
- `Echo=`, `Silent=` and `NotAfter=` are followed, and a prompt disappears when its file does, for example because the disk
  was unlocked over SSH (Plymouth 126).
- **A wrong password** is known for certain: the process that got the answer asks again. The field then says so
  (Plymouth 169).
- Several questions come one after the other. One password for several disks is systemd's work: it remembers the last one
  for a while and only asks if it doesn't fit.
- Tab shows what was typed, for recovery keys (Plymouth 318). `reveal = false` turns that off.
- An optional time after which an untouched prompt turns the machine off (Plymouth 202).

## Steps

systemd tells everybody who is connected to `/run/systemd/private` about every job that starts and ends, and what became of
it. The socket is there in the initramfs as well, before any D-Bus daemon.

- The step on the screen is the description of the job that the login screen waits for and that has been running the
  longest: "Mounting /home".
- If it has a time limit, that is shown once it takes longer than last time: "Waiting for /dev/sdb1, 12 s of 90 s". Both
  numbers are systemd's.
- `fsck` reports its progress through `/run/systemd/fsck.progress`.
- Escape shows the log instead (the journal, drawn by the splash), and Escape again the splash.

## Time left

The splash keeps a record of the last boots: for every unit on the way to the login screen, when it was done. That way is
the one of `systemd-analyze critical-chain`: from the login screen back through what each unit waited for last. The time
in which a prompt waited for somebody is taken out.

- The bar stands at the last unit of that way which is done, and moves on with the clock, but never past the next one
  that isn't done. So it never runs ahead of the boot, and never goes back.
- What is left is the recorded time from there to the end. If a unit takes longer than before, the number stops and the
  step says what it waits for.
- Of the last five boots, the median counts.
- Without a record (first boot, after a big change) there are only steps, and no number that would be made up.

The record is in `/var/lib/greetlock/boots`. The disk is still locked when the splash starts, so the initramfs has a copy
from when it was built, and the current one is read once the disk is mounted. Plymouth reads its own only from the disk
and lost it when `/var` came late (Plymouth 22).

## Errors

| What | How it is known | What is shown |
| --- | --- | --- |
| A unit failed | `JobRemoved` with `failed`, `timeout` or `dependency` | Its description, and the last lines of its journal |
| The login screen can't come up | A job it needs failed | The same, in place of the bar, until a key is pressed |
| Emergency or rescue mode | systemd starts that shell | The screen goes to the shell, with the list of what failed above it |
| Empty battery, other messages | Plymouth's protocol | The message |

A unit that fails without the login screen needing it is only counted: "1 service failed". The log has the rest.

## Plymouth's interface

Other programs talk to Plymouth: systemd itself (messages, fsck, the battery check), `emergency.service`, dracut, fwupd,
PackageKit, and the user's own compositor for the handoff. The splash therefore

- listens on Plymouth's socket and speaks its protocol, only with root,
- comes with a `plymouth` command: `--ping`, `--wait`, `ask-for-password`, `ask-question`, `display-message`,
  `hide-message`, `change-mode`, `system-update`, `deactivate`, `reactivate`, `quit --retain-splash`, `update-root-fs`. A
  client only gets its answer once the command was carried out (Plymouth 28),
- gives its units Plymouth's names as aliases, since `greetd.service` and others are ordered after them,
- creates `/run/plymouth/pid`, which keeps systemd's console prompt quiet.

## To the login screen

The picture stays until the next one is there: on `quit --retain-splash` the framebuffers are let go with
`DRM_IOCTL_MODE_CLOSEFB`, which leaves the last picture on the screen. `deactivate` drops the DRM master but keeps the
card open, so that the console doesn't come back either.

The login screen has the same background from the same config, so the last picture of the splash is the first one of the
login screen without its widgets.

## Shutting down

The same binary, started when systemd shuts down: "Shutting down", "Restarting" or "Installing updates", with the unit
that is being stopped and its time limit. It goes along into the shutdown initramfs if there is one.

## Security

- A signed initramfs (a unified kernel image under Secure Boot) covers the splash, the config, the pictures and the copy
  of the record. Nothing is read from the EFI partition.
- The protocol, the prompts' directory and the record only count if they belong to root.
- The splash never starts a shell, and Escape doesn't lead to one.
- The record has names of units and times, nothing else.

## In the initramfs

`greetlock-splash image-files` prints what the image needs: the config, the pictures it names, the fonts it resolves to,
the compiled keymap and the record. The mkinitcpio hook and the dracut module only copy these.

## Milestones

- [x] The config and the scene become a crate that the splash and the binary share
- [ ] Prompts: KMS, keyboards, the password agent, the console as the way out
- [ ] Steps, errors and the log
- [ ] Time left
- [ ] Plymouth's protocol, the handoff to greetd, shutting down
- [ ] Changing drivers, several cards, rotation, tiles
- [ ] mkinitcpio hook, Arch package, dracut module

Each one is tested by booting virtual machines: an encrypted disk with a password, with a TPM2 PIN (`swtpm`), a wrong one,
two disks, a display that appears late, a driver that replaces `simpledrm`, a unit that fails or hangs, a splash that
crashes at the prompt.

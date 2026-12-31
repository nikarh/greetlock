# The boot splash

`greetlock-splash` replaces Plymouth: it asks for the disk's password or PIN, shows what the boot is doing, what went
wrong and how long it still takes, and hands the screen to the login screen. It reads the same config as the lock and
login screens and draws with the same code.

What is left out on purpose is under [Not there](#not-there).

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

One process and one loop. Only reading pictures and asking for displays, which can take a while, have threads of their own.
It starts in the initramfs, goes along into the real system, and ends when the
login screen is there. It isn't started again from the real system: that would let go of the screen in between.

- `SurviveFinalKillSignal=yes` and `IgnoreOnIsolate=yes` keep it alive when systemd changes over.
- Just before that, `greetlock-splash-new-root.service` makes it change its root (`plymouth update-root-fs`), so that it
  sees the real `/run` and `/var` afterwards. `/dev` is held by a handle and stays. The connection to systemd ends there
  and is made again.

**If it dies, the machine still boots.** systemd's own prompt on the console runs behind the splash all the time and takes
an answer as well. The kernel drops the DRM master and the grabbed keyboards with the process, and the virtual terminal
was never changed, so all that is missing is the picture: nobody draws the text console again by itself.
`ExecStopPost=greetlock-splash --console` does that. A config that can't be read is no failure, it only means the default
look. Without a keymap the splash doesn't start, as nobody could type.

## The console's prompt

systemd also asks on the console (`systemd-ask-password-console`). Its text is the first thing that is written there,
and where the kernel had left the screen to the firmware until then (`quiet`), the console takes the screen over at that
moment: the firmware's logo gives way to a black screen before the splash has its first picture.

So the splash holds that prompt back, the way Plymouth does: it writes `/run/plymouth/pid` before it says that it is
ready, and the prompt's units are skipped while that file exists. Unlike Plymouth it gives the prompt back when it can't
ask any more. `greetlock-splash.service` removes the file and starts the prompt:

- when the splash ends, however it does, also with a crash,
- when it hangs: systemd's watchdog ends it after 30 seconds,
- when there is a question and no display to show it on for 5 seconds, which ends the splash.

A splash that doesn't start never writes the file.

`console_prompt = "always"` under `[splash]` leaves the console's prompt running behind the splash, where it can be
typed into as soon as the splash is gone, at the price of the black screen.

## The screen

Straight on KMS with dumb buffers, drawn by the CPU painter. No Mesa, no Wayland, no libinput.

- All displays of all graphics cards. Texts and the field have the same size in reality on each. The mode the firmware
  or the driver has set is kept, so that the picture doesn't go dark.
- A firmware framebuffer (`simpledrm`) is used at once, and the card's own driver when it takes over, also in the middle
  of a password. Plymouth waits up to 8 seconds for the driver instead, and on some machines the prompt then never appears
  (Plymouth 264, 310, 355, Omarchy 23459). There is no time limit here: whichever display appears, at any time, gets the
  current picture.
- The firmware's framebuffer doesn't know the size of its display. So the image knows which displays were plugged in when
  it was built, and nothing changes its size when the card's driver comes. A display of an unknown resolution gets a guess.
- The state of the splash doesn't belong to a display. Most crashes and hangs of Plymouth come from there (366, 368, 349,
  346, 285).
- `panel orientation` is followed: the picture is turned for a panel that is mounted on its side.
- Each buffer knows what it was painted with, and only the lines that differ are painted again, straight into it. Nothing
  is drawn while nothing changes.

The text console can't get in front: the kernel doesn't let it draw while somebody is the DRM master. So the virtual
terminal stays in text mode. Plymouth and Omarchy switch it to graphics mode and turn its keyboard off, and whoever
fails to restore both leaves a black screen that takes no keys (Plymouth 356, 360, Omarchy 22708).

## The keyboard

Read from `/dev/input`. New keyboards are found through the kernel's events.

They are grabbed (`EVIOCGRAB`), so that a password doesn't also go to the terminal behind it: all the time in the
initramfs, and from the change of the root on only while there is a question or its answer is checked. The kernel lets one
program at a time grab a keyboard, and what gives keys another meaning (keyd, kanata) starts while the splash is still
there, tries it once and otherwise leaves that keyboard as it is until it is restarted. Once such a program has a
keyboard, the splash reads the virtual one that it makes. What is typed without a question then also reaches the console,
as without a splash.

- The keymap is compiled when the initramfs is built, from `/etc/vconsole.conf` or `[splash]` in the config. The image
  then has one file instead of all of xkb's data, and a wrong layout shows when building and not at the prompt.
- Caps lock and num lock start as the keyboard's lights say.
- While the splash has grabbed the keyboards, SysRq doesn't work: the kernel gives a grabbed keyboard's keys to nobody else.
- With a grabbed keyboard, Ctrl+Alt+Del and the power key don't reach anybody else. The splash passes both on to
  systemd. Ctrl+Alt+Del as the kernel does it, so it starts `ctrl-alt-del.target`, or nothing if that is masked. The
  power key always turns the machine off here: `HandlePowerKey=` is an option of logind's, which isn't there yet.

Typed text lives only in `Secret`, and goes from there straight into the socket of who asked.

## Prompts

The splash is a [password agent](https://systemd.io/PASSWORD_AGENTS/): it watches `/run/systemd/ask-password`. Everything
that asks through systemd works without the splash knowing it: LUKS passwords, recovery keys, TPM2 PINs, FIDO2 and
PKCS#11 PINs.

- The question is shown as it was asked: "Please enter TPM2 PIN:".
- `Echo=`, `Silent=` and `NotAfter=` are followed, and a prompt disappears when its file does, for example because the disk
  was unlocked over SSH (Plymouth 126).
- **A wrong password** is known for certain: the process that got the answer asks the same again. The field then says so
  (Plymouth 169). Another question, such as for the passphrase after too many wrong PINs, isn't called wrong.
- Several questions come one after the other. One password for several disks is systemd's work: it remembers the last one
  for a while and only asks if it doesn't fit.
- Tab shows what was typed, for recovery keys (Plymouth 318). Only then is it outside of `Secret`, as text and as a
  picture, in a process that nobody can read or dump.

## Steps

systemd tells everybody who is connected to `/run/systemd/private` about every job that starts and ends, and what became of
it. The socket is there in the initramfs as well, before any D-Bus daemon.

- The step on the screen is the description of the job that the login screen waits for and that has been running the
  longest: "Mounting /home".
- After 5 seconds it has the time, and the limit if there is one: "Waiting for /dev/sdb1, 12 s of 90 s". The limit is
  systemd's.
- Escape shows the log instead (the journal, drawn by the splash), and Escape again the splash. Only the system's
  journal, not what the programs of users say, as anybody in front of the machine can read it. Without a journal on the
  disk (`Storage=volatile`) there is only one for everybody.

## Time left

The splash keeps a record of the last boots: when each unit was done that the login screen waited for, directly or through
others. The time in which a prompt waited for somebody is taken out.

- The bar moves on with the clock, but never past the next of these units that isn't done. So it never runs ahead of the
  boot, and never goes back.
- What is left is the recorded time from there to the end. If a unit takes longer than before, the number stops and the
  step says what it waits for.
- Of the last five boots, the median counts.
- Without a record (first boot, after a big change) there are only steps, and no number that would be made up.

The record is in `/var/lib/greetlock-splash/boots`, which only root can write. The disk is still locked when the splash starts, so the initramfs has a copy
from when it was built, and the current one is read once the disk is mounted. Plymouth reads its own only from the disk
and lost it when `/var` came late (Plymouth 22).

## Errors

| What | How it is known | What is shown |
| --- | --- | --- |
| A unit failed | `JobRemoved` with `failed` or `timeout` | "1 service failed", and the rest in the log |
| The login screen can't come up | The same for its job, or `dependency` | What failed, and the last lines of its journal |
| Emergency or rescue mode | systemd has a job for that shell | The console, with the shell |
| Empty battery, other messages | Plymouth's protocol | The message |

Without a login screen, Escape shows the log and Enter leads to a login on the console. The splash never opens a shell of
its own.

## Plymouth's interface

Other programs talk to Plymouth: systemd itself (messages, the battery check), `emergency.service`, dracut, fwupd,
PackageKit, and login managers for the handoff. The splash therefore

- listens on Plymouth's socket and speaks its protocol, only with root. Once it has let go of the screen, others can
  say that the login screen is there, and nothing else. Nobody gets more than a small part of its time, or takes the
  place of another user,
- comes with a `plymouth` command, which is a symlink to it: `--ping`, `--wait`, `ask-for-password`, `ask-question`,
  `display-message`, `hide-message`, `change-mode`, `system-update`, `deactivate`, `reactivate`, `quit --retain-splash`,
  `update-root-fs`. A client only gets its answer once the command was carried out (Plymouth 28). It waits 10 seconds for
  that, and as long as it takes for what somebody has to type,
- gives its units Plymouth's names as aliases, since `greetd.service` and others are ordered after them.

The address of the socket has no owner while no splash runs, so any program can take it. The command and the login
screen therefore only talk to a process of root's, and otherwise go on as if there was no splash. The splash itself then
starts without the socket.

## To the login screen

greetd first makes the splash let go of the screen (`greetd.service.d/greetlock-splash.conf`): the splash drops the DRM
master but keeps the card open, so its last picture stays and the console doesn't come back. When the login screen of
greetlock has its first picture on the screen, it says so on Plymouth's socket, and the splash ends. That is also the
end of the boot for the record. Whatever happens, after 20 seconds it ends by itself.

The login screen has the same background from the same config and draws in the same mode, so the last picture of the
splash is the first one of the login screen without its widgets. The display is set up once, by the first picture of the
splash, and never again until somebody logs in.

A compositor behind the splash may set another refresh rate than the display's preferred one, and the display is black
while it changes. To have the splash draw in that mode from the start, name it on the kernel's command line, such as
`video=DP-1:2560x1440@165`. That mode comes before any other, as with Plymouth.

A login screen inside a compositor doesn't have that: compositors start with a black picture. sway can keep the splash's
picture until an opaque surface covers it, which the login screen is once it has faded in: with `greeter_fade_in` at
0 ms and sway's `inherited_frame_fade 0`, one picture follows the other. `handover = false` under
`[splash]` ends the splash before greetd starts, for a login screen that needs the card for itself.

Other login managers get what they get from Plymouth: `plymouth-quit.service`, or `quit --retain-splash`.

## Shutting down

`greetlock-splash-shutdown.service` is the same program: "Shutting down" or "Restarting", with the unit that is being
stopped and its time limit. It is on the screen before the desktop is gone, and until the machine is off:

1. Sessions, login screens and users' services are ordered before `greetlock-splash-guard.service`, so when the machine
   shuts down, systemd stops that one first. Stopping it waits for the splash. (When only one of the others ends, nothing
   happens.)
2. The splash copies itself, its libraries, the pictures, the fonts and the keymap to `/run`, so that it keeps no file
   system busy. Only root can read that directory.
3. It goes to a virtual terminal that nobody uses (63), in graphics mode. logind then takes the card from the compositor,
   which is still running, so its last picture stays on the screen.
4. The splash draws its first picture over that, and only then says that it is ready. Now the sessions end.

If any of this takes longer than 5 seconds, the machine shuts down without it.

A background with a shader moves while the machine shuts down, as far as `animate` and `fps` of the config say. It gets
going within half a second, from the still picture that is there at once. The GPU draws it where the display scans it out,
so nothing is copied. It is loaded from the disk at that point: the initramfs and the boot don't have it, and the boot
splash stays still. Without a GPU that can, or on a panel that is mounted on its side, the picture stays still.
`journalctl -b -1 -u greetlock-splash-shutdown` says after how long it moved. The GPU's libraries aren't copied to `/run`,
so a file system with them on it is remounted read-only instead of unmounted.

For updates, PackageKit and others say how far they are through Plymouth's protocol, and the bar shows that.

## Security

- A signed initramfs (a unified kernel image under Secure Boot) covers the splash, the config, the pictures and the copy
  of the record. Nothing is read from the EFI partition.
- The protocol, the prompts' directory and the record only count if they belong to root.
- The config can name a picture in a directory that belongs to somebody else. Only what is a picture of up
  to 64 MiB is copied into the image or to `/run`, and only root can read the copy.
- The splash never starts a shell, and Escape doesn't lead to one.
- The record has names of units and times, nothing else.

## In the initramfs

`greetlock splash-image DIRECTORY` puts what the image needs into it: the config, already parsed and with its theme in it, the pictures it names, the faces of the fonts it
resolves to, the compiled keymap, the record and the time zone.

A background with a shader gets a still picture, as the splash draws without the GPU. `splash-image` has it drawn by a
process of its own, for 20 seconds at most: a driver that crashes or hangs costs only the picture. If the GPU can't, Mesa
draws it with the processor. The pictures are kept in `/var/lib/greetlock-splash/stills` until the shader or the displays
change, for a time when neither works: an update may just have replaced the driver. The splash at shutdown only takes what
is there (`--no-drawing`), as it has no time.

There is a picture for each display that was plugged in when an image was built or the machine was shut down, the last
eight of them. One that is new gets the picture of the closest shape, cut to fit, until the image is built again.

Many shaders only show more on a wider display, so one large picture is enough for several: its middle, or what is at its
left or right edge. Nobody has to say which shaders those are. Each display's own picture is drawn too and compared with
that part of the large one, in squares of a 90th of the height, and it is only left out if they are the same.
`index.toml` beside the pictures says for each display which file it uses, and by how much the two differ in the square
where they differ most, of 255. Up to 20 is the same picture, as edges come out a bit different in another size, if all
squares together differ by no more than 1 on average:

```toml
[[still]]
screen = [2560, 1440]
file = "…"
side = "left"
differs = 4.2
```

The hook for mkinitcpio and the module for dracut only
add the program and its units to that. After a change of the config the image has to be built again.

A console keymap that has no known counterpart in xkb is an error there, rather than a guess that shows when the password
doesn't fit. `layout` under `[splash]` says what it is.

## Tests

`e2e/boot.py` boots an Arch Linux with encrypted disks in virtual machines, types on its keyboard and films the screen:
that nothing comes between the splash and the login screen, or between the desktop and the shutdown; passwords and TPM2 PINs, wrong and right, several disks, a crash of the splash, a login screen that can't start, a broken
initramfs, the driver of the card taking over or coming late, two cards, a turned panel, the bar after an earlier boot,
and Plymouth's command.

## What still turns black

- **Before the splash**: firmware and boot loader draw what they want, and a menu usually leaves a black screen behind.
  With `quiet` on the kernel's command line the kernel then leaves the screen alone (Linux 4.19, with
  `CONFIG_FRAMEBUFFER_CONSOLE_DEFERRED_TAKEOVER`): what the firmware or the boot loader showed last stays until the splash
  has its first picture, about 0.3 seconds after systemd starts in the initramfs. That needs UEFI and `simpledrm`, which
  has to be built into the kernel. Without them the screen is black or has text on it until the card's own driver is
  there, so that belongs into the initramfs (`kms` in mkinitcpio, or the driver in `MODULES`).
- **When the card's driver takes over from the firmware**, some show garbage or nothing for a moment. The splash is there
  again with their first picture. `wait_for_driver` under `[splash]` makes it wait for them, so that this happens before
  the splash and not in the middle of it. A question that comes meanwhile shows up with the first picture, and what was
  typed for it until then counts.
- **From the login screen to the desktop**: most compositors start with a black picture. What was before that is
  [gone](design.md#to-the-desktop).
- **Between users**: compositors also show a black picture first when they get the displays back, sway for about 0.05
  seconds. What was before a second login screen is [gone](design.md#to-a-second-login-screen).
- **From the desktop to the login screen**: the text console for about a quarter of a second, and then the login screen
  fades in.
- **At the very end**: the kernel turns the card off just before the machine.

## Not there

- Displays that consist of several tiles show the splash on each tile.
- The progress of `fsck`: systemd offers it to one program at a time through a socket, and the step says that it runs.

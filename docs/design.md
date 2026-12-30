# Design

## Processes

```text
greetlock ── supervisor ─┬─ lock screen ── PAM ── one conversation with it
                         └─ watcher (only of `greetlock standby`)
```

- **greetlock** returns once the screen is locked and the displays show the lock screen without the desktop
  ([Locking](#locking)).
- **The supervisor** does nothing but start lock screens. When one dies while the screen is locked, the compositor keeps
  it locked but nothing is left to unlock it with, so the next one takes the lock over: at once, then without the GPU,
  then without the config, unless they last a minute. It never gives up on a screen that was locked, also not when the
  compositor can't be reached or refuses, until the compositor's process has ended. It only believes that the screen was
  locked or unlocked when the lock screen says so: an exit code can also come from some library.
- **The watcher** waits for the `Lock` signal of logind and then asks for the lock over the socket like everybody else.
  It is there all the time, so no request is lost while one lock screen ends and the next one starts.
- **The lock screen** is the Wayland client. One thread around one loop, other threads only for what may block.
- **PAM** has its own process: modules run arbitrary code, may block and may crash. It is forked before the lock screen
  has threads. It runs no modules itself and never sees a password, but forks another process for each conversation, which
  gets answers over a socket pair, one packet each. If the first one dies, so does the lock screen, and the supervisor
  starts both again. If a module crashes, that attempt has failed.

The login screen is started again in the same way. When it doesn't come up at all, it ends its compositor, and greetd
starts over.

`greetlock standby` is a supervisor whose lock screen has everything ready (fonts, images on the GPU, blurs) and waits for
a connection to `$XDG_RUNTIME_DIR/greetlock-<display>.sock`. `greetlock` connects, gets
an `A` when the request arrived and an `L` when the screen is locked. Without one of them in time it locks by itself. The
supervisor owns the socket, so that requests wait while a lock screen is replaced. `<display>` is `WAYLAND_DISPLAY` in
systemd's escaping, with the whole path if the compositor's socket is somewhere else, so two compositors never share one.

When the service is stopped or its supervisor dies while the screen is locked, the lock screen stays, and goes on taking
requests over the socket. A new supervisor waits for its end (a file lock that ends with the last process of the old one)
and then takes the socket over. Its watcher listens to logind from the start. If logind says that the screen is still
locked then, the old lock screen didn't end by unlocking, and the new one locks at once. The same when there was nobody to
wait for, as when all processes of the service were killed. logind only knows what it was told last, so this can lock once
more than needed. When another lock screen has the lock the compositor refuses, and after half a minute of that the
new one waits for requests like any other.

The compositor may have locked the screen before the lock screen hears of it. So one that crashes between its request and
the answer counts as one that crashed while the screen was locked: there is always another one, until the compositor
refuses, for as long as above, or is gone.

## Locking

1. Transparent layer surfaces tell the exact scale of each output. They ask for one frame callback after the other: the
   compositor draws a frame right before each, and shows it at the next refresh of the display before it draws another
   one. The first callback says nothing about when that is, since an idle compositor draws at once.
2. The desktop is captured for the fade. The compositor draws it into memory of the GPU that both use, if it can
   (`crates/gl/src/shared.rs`). Otherwise into memory of the processor, which takes several times as long: the GPU has to
   finish and send it there, and gets it back from us.
3. The first frame is the start of the fade, so it is just that picture: the compositor gets its own buffer back, and
   nothing has to be drawn before the lock. If the picture isn't on the GPU, or there is no fade, the first frame is drawn
   into surfaces without a role yet, and the GPU finishes it.
4. After a frame callback that isn't the first, in the first half of the time that a frame has, the lock is requested, so
   that the lock surfaces make it into the next frame and there is no black one. With `fade = "compositor"` nothing is
   waited for: such a compositor shows the desktop until the first frame is there, which is a transparent pixel. It
   says that it is one, and so does each frame until the fade is over: a compositor that shows the desktop behind it only
   says `locked` after that.
5. While the first frame is shown there is time to get the memory for those that are drawn, and to draw the first of them.
6. Passwords are checked only after `locked`. Then the compositor guarantees that nothing of the desktop is visible.

In standby the layer surfaces are there already, the images are on the GPU, and libgbm has opened it. There are no buffers
of the size of a display, which would take a lot of memory all day long and save little time. Nothing of the desktop is
captured before somebody asks for the lock, and nothing wakes up for this.

The picture of the desktop only exists from then on, in one buffer per display that only the compositor has a handle of.
It is used only once the compositor says that it has drawn all of it: one that fails or comes too late is never shown,
since nobody knows what the memory had in it before. It stays for as long as something needs it: the fade back when the
screen is unlocked, or a background that is made from it. After the last use it is overwritten (`Gl::wipe`), and so are its
blurs: right after fading in if nothing needs it later, else when the lock screen ends, also when it ends with an error,
or when the display is gone. One that is killed can't do that, then the kernel takes the memory back.

Outputs that appear later get a lock surface. Until then the compositor shows them blank.

The fade is drawn over a picture of the desktop, so frames of it have the desktop in them. An output that is turned off
in the middle doesn't ask for more frames, but shows the last one first when it is turned on again. So once the time of
the fade is over, every output gets a frame without the desktop whether it asked or not.

**Locked and shown are two things.** With `locked` the compositor guarantees that nobody sees the desktop, except in our own
fade. The lock screen counts as shown once each display has a frame without the desktop: `greetlock` returns then, so that
a machine that sleeps right after it wakes up with the lock screen, the switch to somebody else may begin, and the
displays may go off. What says so is `wp_presentation`: the page flip has happened, the frame before isn't on the display
any more. A frame callback says less, since a compositor sends it when it draws, or while it still does. The compositor is
asked about each such frame until one has got there. If another one took its place there is an answer for that one, and if
none did, another is drawn. There are two exceptions:

- A compositor without the protocol only has the frame callback, and that has to do.
- A display that is off shows nothing and gives no answer. 1.5 seconds after the time of the fade nothing is waited for any
  more, on any display. What such a display gets when it is on again is the last frame, which is one without the desktop.

## Backgrounds that move

A shader has a pace of its own (`Scene::pace`): the next frame is due a fixed time after the last one was, and only if
the compositor asked for it, which it doesn't for an output that is off. Its time (`Motion`) comes to rest on the
battery, over 1.5 seconds so that nothing stops with a jerk, and then nothing wakes the lock screen up. It gets going
again the same way, from where it was. The kernel tells when the machine is plugged in, over netlink, and
`/sys/class/power_supply` says what is true. Only the battery of the machine counts, not the one of a mouse. The thread
that listens only exists if a background needs it, or once the screen is locked, for the time until the displays go off.
Nothing waits for its first answer, which can take a battery 10 ms: the first picture is the same either way. In standby it was there long ago.

What is behind a shader that works, or behind a color or picture over all of the screen, isn't drawn, and a moving
background there doesn't ask for frames. The source is checked by the driver's compiler only; one that doesn't
compile is left out.

## Pictures of users

Everybody can choose their own, and all lock screens and the login screen show it. So it has less memory than others
(`avatar_memory`), and they are decoded one after the other. What is kept is a square of 512 pixels. If that is smaller
than the picture, a copy of it stays for the next time (`crates/scene/src/avatars.rs`):

- Every user has their own copies, in a directory that only they can write to, also the user of the login screen. root
  makes none for others.
- The name of a copy has the path of the picture, its device, inode and size, and when it was changed. The picture has to
  be there and readable each time, only then its copy counts. The next lock screen removes copies of those that are gone or
  have changed.
- A copy is written to another file first and then renamed. It is read like any other picture, and one that is broken is
  made again.
- All of them together have up to 64 MiB. Where there is no place for them everything works, but it takes longer.

## When PAM starts

`start_check` lets a conversation with PAM begin before there is a password (`src/auth/pam.rs`). It then waits at its first
question, and Enter answers that. What makes this safe:

- **A conversation without an answer ends by being killed, never by an error.** PAM has no other way to give up: a module
  that hears that there is no answer fails, `pam_unix` too, and in the usual list `pam_faillock authfail` comes next and
  counts a wrong password. So the process also ends itself when the lock screen is gone, before PAM gets to know.
- **It gets old after a minute.** Modules look at the world when they start: `pam_faillock preauth` whether the account is
  locked, sssd what its server wants. A minute is what `login` gives people to type (`LOGIN_TIMEOUT`), so modules cope
  with it. An older one is replaced with the next key, or with Enter. So there is no timer, and nothing wakes up. The clock is
  the one that goes on while the machine sleeps.
- **It is for the user on the screen, and for whoever is there now.** It ends when somebody else is selected and before the
  machine sleeps, and with `"key"` when the field is empty again. A new one waits until the old one is gone, as that may
  hold a reader.
- **If PAM is content without having asked anything**, that unlocks at once while the field is empty, which only
  `"lock"` gets to. If something is typed, it waits for Enter, and is worth nothing after the minute: otherwise the rest of
  the password would be typed into the desktop.
- **If PAM fails without having asked anything**, nobody typed a wrong password, so there is no error. The same process
  asks PAM again once there is an answer.
- **It isn't a check** in the sense of everything else here. It keeps neither the displays on nor the machine awake, and
  there is no password in it.

The first question isn't shown, since what is typed answers it whatever it is, with each value.

## What unlocks

Only `unlock` in `src/ui/mod.rs`, which is only called on a success of PAM and a match of fprintd, and only does
something while the lock is confirmed. The `Unlock` signal of logind is ignored on purpose, as is every signal: programs
of the user can send them.

Everybody on the system bus gets the results of all scans of fprintd. Only those count that come from the fprintd that
started the scan of this lock screen, from its reader, and after the answer to that start. So neither another user's
finger at a `su` that ran while the screen got locked, nor a program that says it is fprintd, unlocks.

## Memory

The processes are not dumpable: no ptrace, no `/proc/<pid>/mem`, no core dumps. This is lifted from the
connection to the compositor until its first answer, before anything was typed, since compositors may look into
`/proc/<pid>` for who is connecting. Typed text lives in `Secret`, a page of its own (locked, not dumped, not inherited
by children), and is wiped once it was handed over: to the process with PAM, or to greetd, which both have copies of
their own from then on. If the limit on locked memory (`ulimit -l`) is lower than that page it could be swapped out,
which the log says. That is no reason not to be able to unlock.

A process with such a page can't be forked, since the child would have something else in its place.

That is about the text. The keys come as numbers, in messages that the kernel, the compositor and libwayland keep in
buffers of their own until newer ones take their place, so the last ones can be found there also after the field
was emptied. libwayland's is in greetlock's process: closed to other programs of the user, but not to root, and it can be
swapped out or get into the picture of the memory when the machine hibernates. greetlock itself passes keys on without
the heap, where they would stay until something else needs the place.

If the machine can't hibernate, the page of the field comes from `memfd_secret` (Linux 6.5): the kernel takes it out of its
own page tables, so not even root can read it from outside. But the kernel doesn't hibernate while there is such a page,
and logind then refuses without telling anybody, so there is no moment to empty the field. Where logind says that the
machine can hibernate, the page is an ordinary one. There, as before any sleep, logind waits until the field is empty
(an inhibitor with `delay`), so that this page is empty when the memory is written to the disk. If the connection to the
system bus is lost, nobody would say when that is: the field is emptied at once, and greetlock connects again.

Until logind has given out that inhibitor, at the start as after a loss, the page comes from `memfd_secret` everywhere, and
the machine can't hibernate while something is typed. Then what is there moves to an ordinary page, and only after that
logind is asked whether the machine can hibernate, since the kernel denies it while there is such a page. If logind gives
out no inhibitor, greetlock goes on asking, and still empties the field when it hears that the machine sleeps. One gap is
left: without `memfd_secret` (an older kernel, or a limit on locked memory that is too low) and without an
inhibitor, the machine may be faster than that.

PAM's modules, and greetd, have copies in ordinary memory while they check it. The machine doesn't sleep before they are
done, for as long as logind waits for that: 5 seconds, unless `InhibitDelayMaxSec=` says something else. What greetd leaves
in its memory after that is out of reach.

The boot splash can show what is typed, with Tab. The text and its picture are wiped when that is over, or sent. The last
pictures of the whole screen are in the memory of the graphics card until others take their place.

## The login screen

Without `WAYLAND_DISPLAY` it draws on the displays itself, as the boot splash does and with the same code
(`crates/display`): in the mode that is set already, so nothing goes dark. A compositor would start with a black picture
of its own before the login screen could draw into it. It is also less that runs before anybody logged in.

- The graphics cards and the keyboards come from logind (`TakeControl`, `TakeDevice`), so it runs as `greeter` and not as
  root, and lets go of everything while another virtual terminal is on the screen.
- Keyboards, mice, touchpads and touchscreens are read through libinput. Ctrl+Alt+F1 to F12 change the virtual terminal,
  which is otherwise up to the compositor. No other key does more than on the lock screen.
- It uses the CPU: one picture for each change, and the pointer is part of the picture.

Inside a compositor it is a Wayland client. `src/ui/core.rs` has what both have in common, and the lock screen too: who is
selected, what was typed, what the answer was.

### To the desktop

greetd ends the login screen before it starts the session, and nobody draws in between. Three things would put the text
console on the displays then:

- The virtual terminal goes back to text mode, which logind does when the login screen is gone, and greetd once more. The
  kernel draws its console at that moment, whoever is the DRM master.
- Nobody has the graphics card open any more.
- The login screen closes its framebuffer. It leaves it to the kernel instead (`DRM_IOCTL_MODE_CLOSEFB`, Linux 6.8).

Only root can keep the first from happening, so there is a small service for it, `greetlock keep-picture`. The login
screen connects to its socket when somebody has typed a password, so that it has started by the time that is checked:

1. After the right password the login screen draws once more, without a trace of what was typed. Only when that picture is
   on all displays it goes on. Otherwise there is no picture to keep, and the console comes. Without a compositor the kernel
   says when it is there. With one the compositor does (`wp_presentation`), since a frame callback is no proof: it comes
   when the compositor draws, or while it still does, and the picture before is on the display until the next page flip. A
   compositor without that protocol only has the callback, and that has to do.
2. The service sets the terminal to text mode while the login screen is still the DRM master. For that moment it tells the
   kernel that there is no console on the displays (`drm_kms_helper.fbdev_emulation`). When logind and greetd set text mode
   afterwards, nothing changes any more. After a boot with `quiet` the kernel may not have put its console on the displays
   at all yet, and would with the first line that the session writes. So the service writes one character and deletes it
   again, for that to be over while nobody sees it.
3. It has the graphics cards open, only to look. It ends with the first picture of the session's compositor: the terminal
   is in graphics mode again, and another framebuffer is on a display. The kernel has no event for that, so it looks 50
   times a second.

The service never has a password, a keyboard or the DRM master, and doesn't draw. It does something only for the user of
the login screen, and only on the terminal on the screen while that belongs to them.

**No way ends with a picture that stays.** When the service ends, however it does, the kernel has its console back. It
ends when somebody switches to another terminal, and after 10 seconds in which the session drew nothing, as it may be one
that writes. If the session ends before that, the next login screen takes over from the picture of the last one, and
nothing else is seen in between. Without the service, or if it doesn't answer within half a second, the login goes on with
the console in between.

From the desktop back to the login screen the console is there for a moment: logind sets text mode as soon as the
compositor is gone, and nobody can know that before.

### To a second login screen

From the lock screen to a login screen for somebody else (see [Users](#users)) the picture of the lock screen stays until
the login screen draws. greetd would show its new terminal in text mode, and when that comes after a terminal where somebody
draws, the kernel puts its console on the displays. So `greetlock greetd-config`, which runs before greetd and as root,
shows the terminal itself (`src/next_terminal.rs`):

1. It chooses the next free terminal, writes it into greetd's config, and shows it in graphics mode, where the kernel draws
   nothing. The compositor of the lock screen lets go of the displays then, as for any other switch, but it is still
   there, and so is its last picture.
2. It waits until logind knows that. From then on nothing of that session draws or hears a key. And logind starts a getty on
   a terminal that comes to the screen and that nobody has open, so this has it open for as long.
3. It becomes the DRM master for a moment, and sets text mode while the kernel is told that there is no console, as above.
   So greetd finds its terminal on the screen and in text mode, and changes nothing.

**What stays is the picture of a lock screen, never of a desktop**, since somebody else may be in front of it:

- Only if logind says that the session is locked, asked again once it can't draw any more. Otherwise the console comes. The
  unit can also be started without the lock screen.
- The lock screen asks for the switch only once all displays show a frame without the desktop, also if somebody is faster
  than the fade. [Locking](#locking) says how it knows, and what the exceptions are.
- When it unlocks, logind knows that before the first picture of the fade back to the desktop.
- From then on nothing unlocks it until the other terminal is there: what unlocks fades back to the desktop. A finger that
  matches meanwhile counts if nobody comes within three seconds, and is forgotten otherwise. Nothing is typed there either: it
  is most likely meant for the login screen.

**No way ends with that picture.** A program that hangs would leave a lock screen that hears nobody. So whenever greetd
ends and its terminal is still on the screen, `greetlock greetd-ended` goes back to the real lock screen, and `greetlock
greetd-started` does the same if nothing but that picture was there for 15 seconds. It looks ten times a second and is
done for good as soon as there is another one, so a session that draws late, or only writes text, isn't touched. That
also helps if `greetd-config` was killed in the middle: the kernel lets nobody leave a terminal in graphics mode that no
program looks after. If the session isn't there any more, or isn't locked, the console comes. Ctrl+Alt+F1 works all the
time. A login screen that leaves for another session ends only once that is on the screen, so that this isn't taken for
an end.

A pointer that the compositor had on a plane of its own is taken away with the first picture of a login screen that draws
itself.

## Users

A user's password goes to a process of that user, or to the login screen, never to the lock screen of somebody else. So
switching never asks for it here:

- They have a session that is locked: logind shows it (`ActivateSession`), and its own lock screen asks.
- A login screen waits already: logind shows that.
- Otherwise `greetlock-greeter@<session>:<user>.service` starts, a second greetd on the next free virtual terminal with
  the config of the first. greetd itself only serves one terminal, with one session at a time. polkit allows starting
  this unit, and nothing else, to whoever is active at the machine. `greetlock greetd-config` makes its config, as root,
  and takes nothing but the id of the session on the screen and the name of an existing user, and only if no other login
  screen waits. logind only knows of one once it is there, so each that starts leaves a file in
  `/run/greetlock-greeter` until then (`greetlock greetd-started`), and they look one after the other. polkit can't tell
  starting a unit from making one up with the same name, which systemd only refuses if there is a file for it. So the rule
  checks for the file.

On the login screen, a user who has a session gets that instead of a second one. If it isn't locked, only after the
password was checked by greetd. Escape goes back without a password, so only to a session that is locked.

## Themes

A theme is a config, and the config is merged into it before anything reads it (`Config::parse`), so nothing else knows about
themes. What makes one work differently from another are the widgets: they can be there only at some stages (`when`). The
stages are in `src/ui/core.rs`, and it only goes to those that the theme has something for. In a theme without any, the
password is asked for all the time.

Whoever is clicked on is asked for the password wherever that has to happen (see above): on the lock screen that is
always somewhere else, so it goes there at once.

## Drawing

`crates/scene` turns widgets and state into a list of operations, `crates/gl` or `crates/render/src/cpu.rs` draws them. The second one
needs nothing but memory: for broken graphics drivers, the login screen and the boot splash.

Sizes are the same in reality on every display (`crates/scene/src/physical.rs`). Displays say how many centimeters they
have, and both the kernel and Wayland's `wl_output` pass that on, so the boot splash, the login screen and the lock screen
get the same result. The scale of the desktop only decides how large the buffer is. It counts for a display that doesn't
know its size, such as a virtual one. With `sizes = "screen"` the scale goes by the pixels of the shorter side instead. `zoom` in the config is a factor on top of either. `scale` takes the place of all of
it for one display, found by the name in its EDID (`crates/display/src/monitor.rs`), which is the same in the initramfs,
without a compositor and in one. The name of the output isn't: it says where a cable is, not what is at its other end.

Everything that a frame needs, for all displays together, has to fit into the time that a display with 90 Hz has for one
(11.1 ms), also after a pause, when the processor and the graphics card have slowed down. The displays are drawn one after
the other on the thread that also hears the keys, so nothing there may wait: files are read, commands run, and
displays, `systemd` and PAM asked on threads of their own, which put the answer into a mailbox (`crates/os/src/mailbox.rs`).
A still screen draws nothing.

Nothing goes on while nobody can see it: in standby, with all displays off, or while another session is on them. A display
that is off doesn't ask for another frame after the last one, and until one does no clock ticks, no command of a label runs
and no background moves. What was due meanwhile happens when the display asks again, or when somebody wants the lock. The
tests in the group `rest` of `e2e/tests.py` count how often greetlock is woken up in a minute, and its frames.

- The background is mixed on the graphics card. Without one it is worked out once per size, on several cores.
- Without a graphics card only what differs from the last picture in the same buffer is drawn again, row by row.
- The first picture of a display that is plugged in while the screen is locked is prepared before the compositor asks for it.
- A picture that was not read in time, as the disk was slow, goes to the graphics card part by part, is made ready for one
  display after the other, and only then it is shown.

`mise run bench` measures all of this with the same code as the lock screen, the login screen and the splash have, and fails
if a frame takes longer. The other end of the lock screen's connection is a part of a compositor
(`crates/bench/src/stub.rs`) that takes the pictures and shows them nowhere. CI only checks that the benchmarks run: how long
something takes there says nothing.

## Turning the displays off

`src/ui/displays.rs` decides when: one deadline of the loop, from the last sign of somebody. Whatever changes what there is
to read counts as one (`Core::stay_on`), so that no caller has to think of it. `wayland` and `direct` only follow. Turning
them off or on has nothing to do with the lock. They go off only once every display shows a frame without the desktop.

- **What was asked for outlives who asked**, at least in sway. So greetlock turns them on before it ends in any way of its
  own, and the next one does it after a crash (`App::light_displays`): on a screen that it takes over, and on the login
  screen, where nobody else could have wanted that. Without a compositor every first picture sets the mode anyway.
- **Unlocking doesn't wait for a frame**, which may never come from a display that is off. The fade ends by time.
- **An error is shown for its whole time.** That starts with the first frame after they were off.
- Displays that somebody else turned off before stay as they are, unless all of them were. If somebody else turns one on, it
  counts from the first frame on: compositors that do so for a key pass the key on before that, and it isn't typed.
- Some displays say that they are unplugged when they are turned off, and come back. One that was there before stays off, any
  other one turns all of them on.
- A key isn't typed once the compositor has said that all displays are off. One that comes after greetlock asked for that,
  but before the answer, was pressed in front of the picture.
- The pointer has to be somewhere else for a movement: compositors also say where it is when something below it changes.
- With both times `0` none of this happens, and greetlock doesn't even ask how a display is: another program may do it. Only
  when a finger unlocks the screen, all displays that are off are turned on if none is on (`App::light_if_dark`).
- While another session is on the displays they are left alone, and whoever comes back finds them on. logind says when
  that is.
  One gap is left in sway (1.12): a display that was off when another console came is taken away, and may come back
  without sway telling its clients about it. Then only `swaymsg output '*' power on` turns it on. A key that changes the
  console doesn't get there, it turns the displays on first.

## Limits

Programs that run as the user are not kept out by a lock screen: they can read the desktop, replace what the lock key
starts, or draw a fake. It protects against whoever sits in front of the machine.

logind lets a background session bring itself to the front. So a program that another user left running can put a fake
lock screen of theirs in front of yours: look at the name before typing.

PAM's `account` rules (expired accounts, times of day) aren't asked when unlocking: who is locked out of a session they
have open loses their work. They count for the login screen.

Closed memory relies on Yama (`kernel.yama.ptrace_scope` of at least 1, the default of most distributions) for the moment
in which the compositor may look who connects. Without it the compositor can't look.

## Crates

The binary is the package at the root: the processes, the lock and the users. Below it, in `crates/`:

| Crate | What it does | `unsafe` |
| --- | --- | --- |
| `os` | Forking, closed memory, shared memory, accounts, local time, keyboards, the text console, libraries that are loaded | yes |
| `secret` | The memory for typed passwords | yes |
| `pam` | One conversation with PAM | yes |
| `fontconfig` | Finding a font file | yes |
| `gl` | EGL and drawing with OpenGL ES | yes |
| `render` | The operations to draw, drawing them without a GPU, text and pictures | forbidden |
| `scene` | The config, and what is on the screen according to it | forbidden |
| `keys` | What the keys of a keyboard mean, over xkbcommon | forbidden |
| `bus` | Calls and signals on the system bus, over libdbus | forbidden |
| `bench` | What the benchmarks share, only built for them | forbidden |
| `display` | Drawing on the displays without a compositor, finding them, and what is on them | forbidden |
| `splash` | The boot splash, a program of its own: [boot-splash.md](boot-splash.md) | forbidden |

Each crate with `unsafe` can be read by itself: what it offers is safe to call, whatever the caller does. Everything that
decides about locking and unlocking is in the binary, where `unsafe` is forbidden. The boot splash needs neither
`pam` nor `gl`.

## Dependencies

What the system has anyway, and has to agree with the rest of the desktop, comes from the system: Wayland, EGL and the
driver, PAM, fontconfig, xkbcommon, libinput, libdbus, and the time zone from the C library. The rest is compiled in:

- The decoders for PNG, JPEG and WebP. They read files that users choose, such as their pictures, on the login screen, so they are in Rust. A
  picture that makes one panic is only a missing picture, which is why the release build still unwinds.
- Shaping and drawing text (cosmic-text). Pango would be another 24 libraries in the process that holds the password,
  and all of them would have to be in the initramfs for a boot screen.

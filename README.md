# greetlock

[![CI](https://github.com/nikarh/greetlock/actions/workflows/ci.yml/badge.svg)](https://github.com/nikarh/greetlock/actions/workflows/ci.yml)

A lock screen and a login screen for Wayland, and a boot splash in front of them, that look the same, from one config.

- **Lock screen** for every compositor with `ext-session-lock-v1`: sway, Hyprland, niri, labwc and others.
- **Login screen** for [greetd](https://sr.ht/~kennylevinsen/greetd/). It draws by itself and needs no compositor.
- **Boot splash** instead of Plymouth: asks for the disk's password or TPM2 PIN, and says what the boot is doing, what
  failed and how long it still takes.
- **One picture** from the splash to the login screen, and from the desktop to the shutdown: nothing turns black or
  flickers in between.
- **Several users**: switch to another one right from the lock screen. Your session stays locked.
- Password, fingerprint (fprintd), and whatever else PAM asks for, such as one-time codes.
- Drawn with OpenGL ES, or without a GPU when that doesn't work.

It is young: there is no release yet, and it was mostly run in the virtual machines of its tests. Keep a way in that
doesn't need it, such as another virtual terminal or SSH, while you try it.

## Lock

```sh
greetlock                # returns once the screen is locked, for example for swayidle's before-sleep
greetlock --foreground   # returns when it is unlocked
greetlock check          # is the config fine?
```

`systemctl --user enable --now greetlock-standby` keeps a lock screen ready in the background, so that `greetlock` and
`loginctl lock-session` lock without a noticeable delay.

On Hyprland set `misc:allow_session_lock_restore = true`. Without it a lock screen that crashed can't come back.

| Key | |
|---|---|
| Enter | check the password, or switch to the selected user |
| Up, Down | another user |
| Left, Right | another session, on the login screen |
| Escape, Ctrl+U, Ctrl+Backspace | delete everything |
| Escape on an empty field | back to your own lock screen or session |

## Install

**Arch Linux**: `greetlock-git` from [my package repository](https://github.com/nikarh/arch-repo#using-the-repository),
built every night from `main`.

**Anything else**: `cargo build --release`, which needs Rust 1.101, glibc 2.36 and the development files of fontconfig,
libdbus, libinput, PAM, udev, Wayland and libxkbcommon. The binary goes to `/usr/bin`, and these come from `dist/`:

| File | Goes to | For |
|---|---|---|
| `config.toml` | `/etc/greetlock/` | the look |
| `greetlock.pam` | `/etc/pam.d/greetlock` | how the lock screen checks the password |
| `greetlock-standby.service` | `/usr/lib/systemd/user/` | locking without a delay |
| `greetlock.tmpfiles` | `/usr/lib/tmpfiles.d/greetlock.conf` | remembering the last user and session |
| `greeter/` | `/usr/share/greetlock/greeter/` | only for a login screen in a compositor, see below |
| `greetlock-greeter@.service` | `/usr/lib/systemd/system/` | switching the user |
| `greetlock.rules` | `/usr/share/polkit-1/rules.d/50-greetlock.rules` | switching the user |

Never install the polkit rule without the unit. The boot splash is separate, see [below](#boot-splash).

## Log in

In `/etc/greetd/config.toml`:

```toml
[terminal]
vt = 1

[default_session]
command = "greetlock greeter"
user = "greeter"
```

It draws straight on the displays, in the resolution that they have already, and gets them from logind. The keyboard has
the layout of `[splash]` in the config, or else of `XKB_DEFAULT_LAYOUT`, or else of the console.

It can also run inside a compositor, for example to arrange several displays. The screen is black for a moment then, while
the compositor starts:

| | `command` |
|---|---|
| sway | `sway --config /usr/share/greetlock/greeter/sway.conf` |
| Hyprland | `Hyprland --config /usr/share/greetlock/greeter/hyprland.lua` |
| labwc | `labwc --config-dir /usr/share/greetlock/greeter/labwc` |
| cage | `cage -s -- greetlock greeter` |

Use these files, or copies of them for your monitors and keyboard, rather than your desktop's: whoever is in front of the
machine can use the key bindings of that compositor before they log in. labwc even starts a terminal by default, so its
`rc.xml` is needed.

The sessions are the ones in `/usr/share/wayland-sessions`.

## Boot splash

`greetlock-splash` takes the place of Plymouth, which has to be uninstalled. It needs an initramfs with systemd. Put both
programs into `/usr/bin`, run `dist/splash/install.sh`, and then:

- **mkinitcpio**: add `greetlock-splash` to the end of `HOOKS` in `/etc/mkinitcpio.conf`. `systemd`, `kms`, `keyboard`,
  `sd-vconsole` and, for an encrypted disk, `sd-encrypt` have to be there as well. Then `mkinitcpio -P`.
- **dracut**: `dracut --force`.

With `quiet` on the kernel's command line there is no text before it. Build the initramfs again after each change of
the config. `greetlock.splash=0` on the kernel's command line boots without the splash.

| Key | |
|---|---|
| Enter | answer |
| Tab | show what was typed |
| Escape, Ctrl+U | delete everything |
| Escape on an empty field, or without one | the log, and back |

The bar and the time that is left come from the last five boots, so the first one has none. If the splash ever fails,
systemd's own prompt is there, on the text console. How it works is in [docs/boot-splash.md](docs/boot-splash.md).

## Switch the user

Up and Down on the lock screen select somebody else, Enter goes there: to their locked session, or to a login screen if
they have none. Escape on that one goes back. Passwords are only ever typed into a program of the user they belong to,
or into the login screen: your lock screen never sees the ones of others.

It works by starting a second greetd on another virtual terminal, with the config of the first one. Set
`switch_user = false` in `[lock]` to turn it off, and leave the unit and the polkit rule out.

## Security

- The compositor keeps the screen locked, whatever happens to greetlock. When it crashes or is killed, another one takes
  over.
- Nothing but a success of PAM or a match of fprintd unlocks. There is no signal, socket or D-Bus call for it, since
  every program you run could use it.
- PAM and its modules run in a process of their own.
- Typed passwords stay in one page of memory that is not swapped, not dumped, not readable for other programs of yours,
  and wiped once checked. Where the machine can't hibernate, not even root can read it (`memfd_secret`, Linux 6.5).
  Otherwise that would keep it from hibernating, so there the field is emptied before the machine sleeps.
- The config belongs to root: it says what is shown and run while the screen is locked.

What it can't do: programs that run as you can still replace the `greetlock` in your `PATH` or your key bindings, talk to
the compositor, or draw something that looks like a lock screen. See [docs/design.md](docs/design.md).

## Config

`/etc/greetlock/config.toml`, both for the lock and the login screen. [dist/config.toml](dist/config.toml) is the
default and a good start. With a broken file greetlock logs the error and uses the default.

Sizes are fifths of a millimeter, so that `size = 20` is a text of 4 mm and a `width` of 500 is 10 cm on every display,
whatever resolution it has and whatever scale your desktop has for it. Or they are parts of the screen like `"12%"`.
Colors are `"#rrggbb"` or `"#rrggbbaa"`. A border color can be a gradient: `{ colors = ["#bd93f9", "#ff79c6"], angle =
45 }`.

### `[general]`

| Key | Default | |
|---|---|---|
| `font` | `"sans-serif"` | of all texts without one |
| `hide_cursor` | `true` | show the pointer only over what can be clicked |
| `ignore_empty` | `true` | Enter does nothing on an empty field |
| `hidden_users` | `[]` | not offered on the login screen or for switching |
| `fail_timeout` | `3000` | how long an error shows, in milliseconds |
| `renderer` | `"auto"` | `"gl"`, `"cpu"`, or the GPU if it works |
| `scale` | by the size of the display | pixels for each fifth of a millimeter, for some outputs, such as `{ "HDMI-A-1" = 2.0 }`. For a television far away, or a display that says a wrong size |

### `[lock]`

| Key | Default | |
|---|---|---|
| `pam_service` | `"greetlock"` | |
| `fingerprint` | `false` | also unlock with fprintd |
| `switch_user` | `true` | |
| `fade` | `"capture"` | from a picture of the desktop, `"compositor"` (alpha-modifier; others show black), or `"none"` |

### `[greeter]`

| Key | Default | |
|---|---|---|
| `state` | `"/var/lib/greetlock/state.toml"` | the last user and their sessions |
| `sessions` | `["/usr/local/share/wayland-sessions", "/usr/share/wayland-sessions"]` | |

### `[splash]`

| Key | Default | |
|---|---|---|
| `layout`, `variant`, `options` | of the console | the keyboard, by xkb's names, also on the login screen. Needed if `KEYMAP` in `/etc/vconsole.conf` is one that xkb doesn't have |
| `handover` | `true` | leave the last picture until the login screen is there |

### `[animation]`

`fade_in`, `fade_out`, `greeter_fade_in`, `dots` and `colors`, each `{ ms = 200, curve = [0.25, 0.1, 0.25, 1.0] }`. The
curve is a cubic Bézier as in CSS.

### Widgets

`[[background]]`, `[[shape]]`, `[[image]]`, `[[label]]`, `[[bar]]` and `[[input]]`, as many as you like. All of them have:

| Key | |
|---|---|
| `output` | only there: the name, or the start of the description |
| `mode` | only on the `"lock"`, `"greeter"` or `"splash"` screen |
| `z` | what is in front, higher is closer |

All but the background have `at = { anchor = "bottom", x = 0, y = "12%" }`: the distance from an edge (`top`, `bottom`,
`left`, `right`), a corner (`top-left`, …) or the `center`. And all but the background and the input can have `on_click`:
`next-user`, `previous-user`, `next-session`, `previous-session`, `suspend`, `reboot`, `power-off`.

- **background**: `color`, `path` (PNG, JPEG or WebP, or `"screenshot"` for the desktop), `blur = { passes, size, noise,
  contrast, brightness, vibrancy, vibrancy_darkness }`.
- **shape**: `width`, `height`, `color`, `radius` (or `"round"`), `border`, `border_color`, `shadow = { size, color, x, y }`.
- **image**: `path` (`{user}` is the login name), `size` of the shorter side, `radius`, `border`, `border_color`, `shadow`.
- **label**: `text`, or `command = ["program", "argument"]` every `interval` seconds, `font`, `size`, `weight`, `color`,
  `align`, `shadow`.
- **bar**: `width`, `height`, `radius`, `color`, `done_color`. How far the boot or an update is, only on the splash.
- **input**: `width`, `height`, `radius`, `border`, `color`, `border_color`, `check_color`, `fail_color`, `caps_color`,
  `text_color`, `font`, `font_size`, `weight`, `placeholder`, `check_text`, `fail_text`, `switch_text`, `dot_size`,
  `dot_spacing`, `hide_length`, `shadow`.

Texts can have variables: `{time:%H:%M}`, `{user}`, `{name}`, `{session}`, `{layout}`, `{other_layout}` (empty for the
first one), `{prompt}`, `{error}`, `{info}`, `{fingerprint}`, `{attempts}`, `{back}`, and on the splash `{step}`, `{left}` and `{failures}`. `{error:Sorry: %s}` shows the text
around `%s` only if there is an error.

## License

MIT or Apache 2.0, at your option. The blur shaders come from [hyprlock](https://github.com/hyprwm/hyprlock), under the
BSD 3-Clause license ([LICENSE-hyprlock](LICENSE-hyprlock)).

# greetlock

[![CI](https://github.com/nikarh/greetlock/actions/workflows/ci.yml/badge.svg)](https://github.com/nikarh/greetlock/actions/workflows/ci.yml)

A lock screen and a login screen for Wayland, and a boot splash in front of them, that look the same, from one config.

- **Lock screen** for every compositor with `ext-session-lock-v1`: sway, Hyprland, niri, labwc and others.
- **Login screen** for [greetd](https://sr.ht/~kennylevinsen/greetd/). It draws by itself and needs no compositor.
- **Boot splash** instead of Plymouth: asks for the disk's password or TPM2 PIN, and says what the boot is doing, what
  failed and how long it still takes.
- **One picture** from the splash to the login screen, and from the desktop to the shutdown. Between the login screen and
  the desktop there can still be [a black frame](#black-frames): that depends on the compositor.
- **Several users**: switch to another one right from the lock screen. Your session stays locked.
- **[Themes](#themes)**: ten of them, from a moving aurora to a poster of the fifties, or your own.
- Password, fingerprint (fprintd), and whatever else PAM asks for, such as one-time codes.
- Drawn with OpenGL ES, or without a GPU when that doesn't work.

<p align="center"><img src="docs/media/lock.webp" width="800" alt="Super+L locks a sway desktop: it fades into the lock screen with the clock, and the picture and name of Alice. A wrong password is refused, the right one brings the desktop back."></p>

<sub>The default theme, `aurora`. All pictures here are recorded in virtual machines, by [e2e/demo](e2e/demo), from what
is in this repository.</sub>

It is young, and it was mostly run in the virtual machines of its tests. Keep a way in that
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
| Left, Right | another session, on the login screen. In a row of users another user |
| Escape, Ctrl+U, Ctrl+Backspace | delete everything |
| Escape on an empty field | back to your own lock screen or session |

## Install

**Arch Linux**: `greetlock` from [my package repository](https://github.com/nikarh/arch-repo#using-the-repository), or
`greetlock-git`, built every night from `main`. The boot splash is `greetlock-splash` or `greetlock-splash-git`.

**Anything else**: an archive from the [releases](https://github.com/nikarh/greetlock/releases), for x86_64 and aarch64 with
glibc 2.39 or newer. Or `cargo build --release`, which needs Rust 1.101, glibc 2.36 and the development files of fontconfig,
libdbus, libinput, PAM, udev, Wayland and libxkbcommon. The binary goes to `/usr/bin`, and these come from `dist/`:

| File | Goes to | For |
|---|---|---|
| `config.toml` | `/etc/greetlock/` | the look. The themes are in the binary |
| `greetlock.pam` | `/etc/pam.d/greetlock` | how the lock screen checks the password |
| `greetlock-standby.service` | `/usr/lib/systemd/user/` | locking without a delay |
| `greetlock.tmpfiles` | `/usr/lib/tmpfiles.d/greetlock.conf` | remembering the last user and session, and the compiled shaders of the login screen |
| `greeter/` | `/usr/share/greetlock/greeter/` | only for a login screen in a compositor, see below |
| `themes/` | `/usr/share/greetlock/themes/` | only to copy one from, see [Themes](#themes) |
| `greetlock-handover.socket`, `greetlock-handover@.service` | `/usr/lib/systemd/system/` | no text console between the login screen and the desktop |
| `greetlock-greeter@.service` | `/usr/lib/systemd/system/` | switching the user |
| `greetlock.rules` | `/usr/share/polkit-1/rules.d/50-greetlock.rules` | switching the user |

`greetlock.pam` includes `system-auth`, which is there on Arch Linux and Fedora. On Debian and Ubuntu write `common-auth`
instead. Don't include `login`: it also has the rules for new sessions, and while those aren't allowed (`/etc/nologin`, or
the last minutes before a planned shutdown) nobody could unlock the one they have open. An update leaves a
`/etc/pam.d/greetlock` that you changed as it is, so look there if yours still includes `login`.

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

It draws straight on the displays, in the mode of `video=` on the kernel's command line or else the one that they
have already, and gets them from logind. The keyboard has
the layout of `[splash]` in the config, or else of `XKB_DEFAULT_LAYOUT`, or else of the console.

Without more, the text console is on the screen from there until the desktop's compositor starts. With
`systemctl enable --now greetlock-handover.socket` the login screen's last picture stays instead, without what was typed,
until the compositor draws. Most of them start with a black picture, which is then all that is left. It needs Linux 6.8. If
greetd runs the login screen as somebody else than `greeter`, that name also has to be the `SocketUser=` of the unit.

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

<p align="center"><img src="docs/media/login.webp" width="800" alt="The login screen in the theme aurora: the clock on top, below it Alice, Bob and Carol side by side with their pictures, the session in the corner on the left, and buttons to suspend, restart and turn off on the right."></p>

### Black frames

greetlock keeps its last picture on the screen until the compositor draws, but what the compositor draws first is not up
to it, and most start with a black picture. So there can be a short black flash between the login screen and the
desktop, and also when you switch to another user's session. In virtual machines it took:

| Compositor | Black before the desktop |
|---|---|
| [my fork of sway](https://github.com/nikarh/sway) | none: it takes over the last picture and fades from it to the desktop |
| sway 1.12, labwc | 0.05 to 0.15 s |
| Hyprland | 0.6 s |

The fork is the only one I know of without it at the moment. A login screen inside a compositor has the same flash once more, when
that compositor starts. What else can turn black, before the splash and after a logout, is in
[docs/boot-splash.md](docs/boot-splash.md#what-still-turns-black).

## Boot splash

<p align="center"><img src="docs/media/boot.webp" width="800" alt="A boot: the splash asks for the passphrase of a disk, a bar shows how long it still takes and what is starting, and then the pictures of the users appear on the same background. A click on Alice and her password lead to her desktop, which fades in."></p>

<sub>Recorded with [a fork of sway](https://github.com/nikarh/sway), the only compositor I know of without a
[black frame](#black-frames) before the desktop.</sub>

`greetlock-splash` takes the place of Plymouth, which has to be uninstalled. It needs an initramfs with systemd. Put both
programs into `/usr/bin`, run `dist/splash/install.sh`, and then:

- **mkinitcpio**: add `greetlock-splash` to the end of `HOOKS` in `/etc/mkinitcpio.conf`. `systemd`, `keyboard`,
  `sd-vconsole` and, for an encrypted disk, `sd-encrypt` have to be there as well, and the graphics card's driver:
  `kms`, except with NVIDIA's (below). Then `mkinitcpio -P`.
- **dracut**: `dracut --force`.

**With NVIDIA's own driver** leave `kms` out. It adds `nouveau`, the open driver for the same cards, with the firmware
of all their generations, which can more than double the size of the image. Name the driver you use instead, in
`/etc/mkinitcpio.conf`:

```sh
MODULES=(nvidia nvidia_modeset nvidia_uvm nvidia_drm)
```

That is for machines where the NVIDIA card is the only one with displays. With a second one, such as in many laptops,
its driver (`i915`, `amdgpu`) belongs into `MODULES` as well.

With `quiet` on the kernel's command line there is no text before it. Build the initramfs again after each change of
the config. `greetlock.splash=0` on the kernel's command line boots without the splash.

**If the splash starts in a low resolution** and then jumps to the right one: it draws on the firmware's framebuffer
until the graphics card's driver is there, and some firmware sets that up smaller than the display. Plymouth ignores that
framebuffer, so you may not have seen it before. To have the splash wait for the card's driver too, add
`initcall_blacklist=simpledrm_platform_driver_init` to the kernel's command line. The driver has to be in the initramfs
(mkinitcpio's `kms` hook or `MODULES`). The screen then has nothing from greetlock until the driver is loaded, and
without a working driver there is no splash at all.

**If the splash shows up, turns black for a moment and comes back**: that is the graphics card's driver taking the display
over from the firmware, and some do that with a black picture. With `wait_for_driver = 5` under `[splash]` the splash
waits for the driver, as Plymouth does, and what the firmware shows stays until then. It takes the firmware's framebuffer
after all if there is no other display within these 5 seconds.

| Key | |
|---|---|
| Enter | answer |
| Tab | show what was typed |
| Escape, Ctrl+U | delete everything |
| Escape on an empty field, or without one | the log, and back |

While it asks, systemd doesn't ask on the console as well, and does again if the splash fails: see
[The console's prompt](docs/boot-splash.md#the-consoles-prompt).

The bar and the time that is left come from the last five boots, so the first one has none. If the splash ever fails,
systemd's own prompt is there, on the text console. How it works is in [docs/boot-splash.md](docs/boot-splash.md).

## Switch the user

Up and Down on the lock screen select somebody else, Enter goes there: to their locked session, or to a login screen if
they have none. Escape on that one goes back. With the themes `aurora`, `dusk` and `orbit` a click on the picture shows everybody, and
a click on somebody goes there. Passwords are only ever typed into a program of the user they belong to,
or into the login screen: your lock screen never sees the ones of others.

<p align="center"><img src="docs/media/switch.webp" width="800" alt="On the lock screen of Alice a click on her picture shows everybody side by side. A click on Bob leads to a login screen in the same colors that asks for his password, and that fades to his own desktop."></p>

<sub>Recorded with [a fork of sway](https://github.com/nikarh/sway), the only compositor I know of without a
[black frame](#black-frames) before the desktop.</sub>

It works by starting a second greetd on another virtual terminal, with the config of the first one. The picture of your lock
screen stays until the login screen is there. If none comes, you are back on your lock screen. Set
`switch_user = false` in `[lock]` to turn it off, and leave the unit and the polkit rule out.

## Security

- The compositor keeps the screen locked, whatever happens to greetlock. When it crashes or is killed, another one takes
  over.
- Nothing but a success of PAM or a match of fprintd unlocks. There is no signal, socket or D-Bus call for it, since
  every program you run could use it.
- PAM and its modules run in a process of their own.
- The text of a typed password stays in one page of memory that is not dumped, not readable for other programs of yours,
  and wiped once it is handed to PAM or greetd. It is not swapped either, unless the limit on locked memory (`ulimit -l`)
  is lower than that page, and then the log says so. PAM and greetd have copies of their own while they check it. Where
  the machine can't hibernate, not even root can read the page (`memfd_secret`, Linux 6.5). Otherwise that would keep it
  from hibernating, so there the field is emptied before the machine sleeps, which waits for a check that still runs.
- The numbers of the last keys are a different matter: they stay in ordinary memory, in the buffers that the Wayland
  library, the compositor and the kernel received them in, until others take their place. No other program of yours can
  read the ones of greetlock, but root can, and they can get to the disk with swap or when the machine hibernates. Both
  are best encrypted.
- The config belongs to root: it says what is shown and run while the screen is locked.

What it can't do: programs that run as you can still replace the `greetlock` in your `PATH` or your key bindings, talk to
the compositor, or draw something that looks like a lock screen. See [docs/design.md](docs/design.md).

## Config

`/etc/greetlock/config.toml`, for the lock screen, the login screen and the boot splash. [dist/config.toml](dist/config.toml)
is the default, with the theme `aurora`. With a broken file greetlock logs the error and uses the default.

### Themes

```toml
[general]
theme = "dusk"

[[background]]
path = "/usr/share/backgrounds/wallpaper.png"
```

A theme is a config like this one, and yours comes on top of it: your widgets are drawn over those of the theme, and all
other keys replace what it says. So a wallpaper takes a few lines. A `[[background]]` that names nothing to show (no
`shader`, `path`, `color` or `glow`) changes the one of the theme: with `animate = "never"` alone it stands still. To change more, copy a theme from
`/usr/share/greetlock/themes` ([dist/themes](dist/themes)) and name the path of the copy:

```sh
sudo cp /usr/share/greetlock/themes/dusk.toml /etc/greetlock/theme.toml   # theme = "/etc/greetlock/theme.toml"
```

Without `theme` there is only what the config itself has.

### Fonts

| What is drawn | Font it asks for | Arch package |
|---|---|---|
| Themes `aurora`, `dusk`, `lagoon`, `orbit`, `poster`, `rain` | [Inter](https://rsms.me/inter/) | `inter-font` |
| Themes `arcade`, `dunes` | [Montserrat](https://github.com/JulietaUla/Montserrat) | `otf-montserrat` |
| Theme `ink` | [Cormorant](https://github.com/CatharsisFonts/Cormorant), and Inter | `ttf-cormorant` |
| Theme `terminal` | [JetBrains Mono](https://www.jetbrains.com/lp/mono/) | `ttf-jetbrains-mono` |
| Everything else without a `font` | `sans-serif`: whatever your fontconfig has for it | any TTF font |
| The boot splash's log, on Esc | `monospace`: whatever your fontconfig has for it | any TTF font |

Without them, a theme is drawn with the font that fontconfig gives instead. `font` under `[general]`, or `font` of a
widget, names another one. The initramfs gets only the faces that are drawn with, so after a change of fonts build it
again.

| `aurora`, the default | `poster` |
|---|---|
| <img src="docs/media/aurora.webp" width="400" alt="The theme aurora: a green and violet aurora over dark mountains and a lake, the clock on top, the picture and name of Alice below."> | <img src="docs/media/poster.webp" width="400" alt="The theme poster: a clock as large as the screen on red, and three discs."> |

| `ink` | `rain` |
|---|---|
| <img src="docs/media/ink.webp" width="400" alt="The theme ink: ink mountains and a red sun on paper."> | <img src="docs/media/rain.webp" width="400" alt="The theme rain: city lights behind a wet window, a card that blurs them."> |
| `orbit` | `arcade` |
| <img src="docs/media/orbit.webp" width="400" alt="The theme orbit: the sun behind the edge of a planet."> | <img src="docs/media/arcade.webp" width="400" alt="The theme arcade: a striped sun over a pink grid."> |
| `dunes` | `lagoon` |
| <img src="docs/media/dunes.webp" width="400" alt="The theme dunes: sand dunes in the evening, the clock on the right."> | <img src="docs/media/lagoon.webp" width="400" alt="The theme lagoon: sunlight in shallow water, a large thin clock."> |
| `terminal` | `dusk` |
| <img src="docs/media/terminal.webp" width="400" alt="The theme terminal: green text on a dark screen, with falling signs."> | <img src="docs/media/users.webp" width="400" alt="The theme dusk: seven of fourteen users side by side on a violet and orange sky."> |

`"default"` is another name for `aurora`. The backgrounds of all but `dusk` move while the machine is plugged in. The
boot splash and a login screen without a compositor show a [still picture](#backgrounds-that-move) of them.

With `aurora`, `dusk` and `orbit` the field appears with the first key or a click, and a click on the picture shows everybody
side by side, with a mark on who is logged in. More than seven, or than fit on the screen, scroll with the wheel, the keys or
the arrows at the ends. The login screen starts with them. In the others a click on the name, or Up and Down, goes to the
next one.

### Backgrounds that move

```toml
[[background]]       # without a shader: the theme's own
shader = "glow"      # or the name of a theme that has one, or the path of a file
animate = "ac"       # not on the battery. Or "always", "never"
fps = 30
resolution = 1.0     # of the display. 0.5 is a quarter of the pixels, and enough for soft pictures
```

A shader is a program that says for each pixel which color it has at a time. The
themes above each have one with their name, and `glow` is the background of `dusk` with its lights drifting around.
A file is GLSL (OpenGL ES 3.0) with a `mainImage`, as on [Shadertoy](https://www.shadertoy.com), and has `iTime` and `iResolution`:

```glsl
void mainImage(out vec4 color, in vec2 pixel) {
    vec2 at = pixel / iResolution.xy;
    color = vec4(0.5 + 0.5 * cos(iTime + at.xyx + vec3(0, 2, 4)), 1.0);
}
```

One from there works if it is a single "Image" without channels (textures, sound, other passes). `iMouse` is always 0, and
the other inputs don't exist. Shaders there have licenses of their own.

- With `overlay = true` and a high `z` a shader is on top of the texts, and the alpha of its color says how much it hides.
  `"crt"` is one for that: the lines and dark edges of an old screen, as in the theme `terminal`.
- On the battery it slowly comes to rest and stays as it is, and gets going again from there once the machine is plugged
  in. A display that is off costs nothing either.
- It needs the GPU. The boot splash and the login screen without a compositor draw without one, and show the shader's first
  picture. greetlock draws that one while the initramfs with the boot splash is built, with the GPU or else with Mesa's
  software renderer, in the shape of [each display](docs/boot-splash.md#in-the-initramfs) that was plugged in so far, and
  keeps it in `/var/lib/greetlock-splash/stills`. A `path` of the same background is shown instead.
- Without that picture (no boot splash is installed, or the shader doesn't work) there are the background's `color` and
  `glow`, or else what is behind it: the background of the theme.
- `fps` is a limit for each display by itself, and none draws more often than it shows pictures. With `fps = 144` a display
  with 90 Hz draws 90 times a second, and one with 60 Hz next to it 60 times. Movement is smoothest with the display's own
  rate or more. Below that, take a whole part of it, such as 45 or 30 for 90 Hz.
- A shader that is too much for the GPU also makes typing slow. Try a new one with `fps` and `resolution` in mind, and
  only take files that you trust: the file, and the folder it is in, should belong to root.

### Pictures of the users

Pictures of the users are PNG, JPEG or WebP files in `/var/lib/AccountsService/icons/`, by the login name and without an
extension. The settings of GNOME and KDE put them there, or you do:

```sh
sudo install -Dm644 picture.png /var/lib/AccountsService/icons/alice
```

Your own lock screen also takes `~/.face`, but the login screen can't read homes. Only the square in the middle is shown.
Who has none gets the first letters of their names. Of large pictures greetlock keeps small copies, so that it takes them
no longer than others: in `~/.cache/greetlock/avatars`, and in `/var/cache/greetlock` for the login screen.

### Sizes and colors

Sizes are fifths of a millimeter, so that `size = 20` is a text of 4 mm and a `width` of 500 is 10 cm on every display,
whatever resolution it has and whatever scale your desktop has for it. Or they are parts of the screen like `"12%"`, or both: `"12% + 40"`.
Colors are `"#rrggbb"` or `"#rrggbbaa"`. A border color can be a gradient: `{ colors = ["#bd93f9", "#ff79c6"], angle =
45 }`.

### `[general]`

| Key | Default | |
|---|---|---|
| `theme` | none | see above |
| `font` | `"sans-serif"` | of all texts without one |
| `hide_cursor` | `true` | show the pointer only over what can be clicked |
| `ignore_empty` | `true` | Enter does nothing on an empty field |
| `hidden_users` | `[]` | not offered on the login screen or for switching |
| `avatars` | `["/var/lib/AccountsService/icons/{user}", "~/.face"]` | where the pictures of the users are: the first one that is there. `~/` only counts for who locked the screen |
| `picture_memory` | `512` | how much memory the pixels of a picture may need, in MiB: 4 bytes for each. One that needs more isn't shown, and the log says so |
| `avatar_memory` | `64` | the same for the pictures of the users, who can change them by themselves: 4096×4096 pixels |
| `fail_timeout` | `3000` | how long an error shows, in milliseconds |
| `display_off` | `{ ac = 600, battery = 60 }` | after how many seconds without anybody there the displays are turned off, plugged in and on the battery. `0`: never. [More below](#displays-that-turn-off) |
| `renderer` | `"auto"` | `"gl"`, `"cpu"`, or the GPU if it works |
| `sizes` | `"physical"` | `"physical"`: as many millimeters on every display. `"screen"`: the same part of every display, so a small one looks like a large one from further away. The same on one with 27 inches |
| `scene` | `"whole"` | of backgrounds with a shader: `"whole"` shows all of it on every display. With `"zoom"` it gets larger with `zoom` and `scale` like everything else, and [a part of it is outside](#the-same-picture-on-every-display) |
| `zoom` | `1.0` | makes everything larger or smaller, on every display: `1.2` is a fifth larger. From `0.25` to `4` |
| `scale` | by the size of the display | pixels for each fifth of a millimeter on some displays, such as `{ "GSM LG ULTRAWIDE" = 1.2 }`. For a television far away, or a display that says a wrong size. `zoom` doesn't change it. [Which name](#names-of-displays) |

#### The same picture on every display

By default the clock has as many millimeters on a laptop as on a large monitor, and the background is all there on both. So
on the laptop the clock covers more of it. To have everything at the same place of the picture:

```toml
[general]
sizes = "screen"
zoom = 1.5          # if things are too small then
```

`scene = "zoom"` is about the background. All of it is on a display with 27 inches and without `zoom`. Where things are
larger in comparison with the display, the background is too, and only the part around the lower middle is seen:

| | `sizes = "physical"` | `sizes = "screen"` |
|---|---|---|
| `scene = "whole"` | sizes in millimeters, all of the background | the same picture everywhere, all of the background |
| `scene = "zoom"` | sizes in millimeters, also in the background | the same picture everywhere, `zoom` cuts off its edges |

A `[[background]]` can have a `scene` of its own, which counts more than the one in `[general]`. Those of `ink` and
`poster` are always whole. Pictures and colors always fill the display.

#### Names of displays

`greetlock displays` lists what is plugged in, and the scale that each display has now:

```
GSM LG ULTRAWIDE
  HDMI-A-1, 3440x1440, scale 0.86
```

The first line is what the display calls itself: maker, model and, if it has one, the serial number. A part of it is
enough for `scale`, so the model alone is for every display of that model. The name stays the same whatever the display is
plugged into, so the name of the output, `HDMI-A-1`, only counts for a display that says nothing about itself.

#### Displays that turn off

While the screen is locked, and on the login screen, the displays are turned off when nobody does anything. The time counts
from the last key, movement or touch. When the machine is unplugged the time for the battery counts from the same moment,
so after five minutes the displays go off at once.

- Any key, the mouse or a touch turns them on, and does nothing else: **that key isn't typed into the field**, since nobody
  could see where it went. So press any key first, and type the password when you see the field.
- They are also turned on when there is something to read, such as a finger that isn't recognized, and when a finger unlocks
  the screen.
- They stay on while a password is checked.
- In a compositor this needs the protocol wlr-output-power-management: sway, Hyprland and labwc have it. niri and cage
  don't, so there nothing happens, and the log says so. The login screen without a compositor needs nothing.

With this there is no need for swayidle or hypridle to turn them off while the screen is locked. If another program is to do
it, set both times to `0`. Then greetlock leaves the displays as they are, on or off, with one exception: if all of them are
off when a finger unlocks the screen, it turns them on, since that program can't hear a finger. It should turn them on for a
key as well, which greetlock then takes for one that is typed.

### `[lock]`

| Key | Default | |
|---|---|---|
| `pam_service` | `"greetlock"` | |
| `start_check` | `"key"` | when the check of the password starts: with `"enter"`, with the first `"key"`, or with the `"lock"`, see [below](#when-the-check-of-the-password-starts) |
| `fingerprint` | `false` | also unlock with a finger, through fprintd. greetlock does this itself, from the moment the screen is locked and **whatever `start_check` says**. It has nothing to do with `pam_fprintd` in the list of PAM, see [below](#a-finger-fingerprint-or-pam_fprintd) |
| `switch_user` | `true` | |
| `fade` | `"capture"` | what the lock screen fades from and back to: `"capture"`, `"compositor"` or `"none"`, see [below](#the-fade-of-the-lock-screen) |

#### The fade of the lock screen

| `fade` | |
|---|---|
| `"capture"` | greetlock takes a picture of the desktop right before it locks, fades from it, and back to it. Looks the same with every compositor that lets it take one. Waiting for the picture takes a frame or two of the display. It is overwritten once it isn't needed any more |
| `"compositor"` | greetlock only says how transparent it is, and the compositor shows the desktop itself behind it. **The fastest**, since nothing is waited for, and **greetlock never sees the desktop**. It needs a compositor that does its part |
| `"none"` | The lock screen is there at once, and gone at once. greetlock doesn't see the desktop either |

`"compositor"` needs two things. The compositor has to support `wp_alpha_modifier_v1`; without it there is no fade. And it has
to go on showing the desktop behind a lock screen that is still transparent, say that the screen is locked only once that is
over, and show the desktop again when it fades out. The protocol for lock screens doesn't ask for that. A compositor that doesn't
do it shows black there, as sway 1.12 does: the lock screen then fades from black and back to black. That is just as safe, it
only looks different. If you see black, take `"capture"`.

With `"compositor"` and `"none"` greetlock doesn't even ask for the protocols that pictures of the desktop are taken with. So a
compositor that has rules for its programs can refuse them to the lock screen. The exception is a background with
`path = "screenshot"`, which is a picture of the desktop.

#### When the check of the password starts

Checking a password takes a moment, and a part of that can be done before the password is there. `start_check` says when
that part is done. **What you type is never checked before you press Enter.**

The check is up to PAM, the part of Linux that every login goes through. `/etc/pam.d/greetlock` is its list of what to ask
and to check for the lock screen, and starting the check means that PAM begins to go through that list. It stops where it needs
the password, and waits.

| `start_check` | The check starts | From Enter to an accepted password | In practice |
|---|---|---|---|
| `"enter"` | when you press Enter | 39 ms | Nothing happens before Enter. The slowest, by one or two frames of the display |
| `"key"` (default) | with the first character you type | 21 ms | You type for longer than the first part takes, so it is over by then. If you delete everything, the check ends |
| `"lock"` | as soon as the screen is locked | 17 ms | As fast as `"key"`. The check waits while nobody is there. Only useful if something in the list of PAM is to work without a key, such as a fingerprint reader |

The times are medians of 20 unlocks each in a virtual machine with the PAM list of Arch Linux. Single
ones took between 15 and 50 ms, so the 4 ms between `"key"` and `"lock"` mean little. The 18 ms to `"enter"` are there if your list
has `nullok`, as Arch's does: PAM then first tries whether the user has no password at all, which takes as long as checking one.
Without it there is less to gain. The desktop is there after the fade, 0.2 seconds later.

**What it doesn't change**, with each value:

- PAM gets the password when you press Enter, and not before.
- A wrong password is refused, and counts as one wrong password. A check that ends without a password doesn't count, however
  it ends.
- `fingerprint = true` works on its own from the moment the screen is locked.
- A check that waits keeps neither the displays on nor the machine awake.

**What it does change:**

- **How old the count of wrong passwords can be.** Many systems refuse even the right password for a while after some wrong ones
  (`pam_faillock`: three, and ten minutes, unless `/etc/security/faillock.conf` says something else). It looks at that count when
  the check starts. Say you lock the screen at 22:00 and are back at 8:00, and at 7:55 somebody got your password wrong three
  times with `sudo`. A check from 22:00 wouldn't know. So greetlock never uses one that is older than **a minute**: it
  starts over, and you are refused for the ten minutes, with each value. For a check that is younger than that it is up to
  the list. The one of Arch looks at the count once more at the end, so wrong passwords from after the start count too.
  The other way round, if the ten minutes end while a check waits, it still refuses you. The next one doesn't.
  This concerns `"key"` and `"lock"`.
- **A fingerprint reader or a security key in the list starts by itself**, if it comes before the password. `pam_fprintd`
  waits for a finger for 30 seconds and then gives up, `pam_u2f` waits for a touch of the key.
  - With `"lock"` that begins when the screen is locked, whether somebody is there or not. A finger unlocks right away, unless
    you have begun to type. After the 30 seconds the reader is off. The first key that comes more than a minute after the
    start turns it on again.
  - With `"key"` it begins with the first character. After your finger was recognized, **press Enter**. It doesn't unlock by
    itself, since you may be typing the password, and the rest of it would go into a window of your desktop.
  - With `"enter"`, type anything and press Enter, and then touch the reader.
  - A password only counts once the reader has given up, with each value. That is how PAM works: one after the other.
- **A list that never asks for anything** unlocks the screen without a password: a user who has none, or a token that only has
  to be plugged in. With `"lock"` that is **at once, so the screen doesn't stay locked**. With `"key"` and `"enter"` somebody has
  to type something and press Enter.
- **Passwords that are checked over the network.** What happens before the password depends on the module. The one of sssd
  can ask its server first how you may log in, so with `"lock"` that is done each time the screen is locked, and with
  `"key"` when somebody types. An answer from before is never older than a minute.

**A check starts over**, without a message and without counting, when the next key or Enter comes more than a minute after it
started. It ends when you select another user or the machine goes to sleep, and with `"key"` when the field is empty again.
With `"lock"` the next one begins once you are back at your own name, when the machine wakes up, and after a wrong password. Nothing
runs in between: greetlock only looks at the time when you press a key.

**Which one to take:**

- `"key"` if you type a password. It is as fast as `"lock"`, and nothing waits while you are away. That is why it is the default.
- `"lock"` if your list has a reader or a security key that should work without touching the keyboard. For fingerprints
  `fingerprint = true` is better, since it doesn't give up after 30 seconds. Don't take it if your list can be content without
  asking you for anything.
- `"enter"` if something in the list must not start before you mean it, or doesn't work well with the others.

#### A finger: `fingerprint` or `pam_fprintd`

There are two ways to unlock with a finger. They use the same reader, so take one of them:

| | `fingerprint = true` | `pam_fprintd` in `/etc/pam.d/greetlock` |
|---|---|---|
| Who asks the reader | greetlock | PAM, as a part of its list |
| When it works | from the lock on, until the screen is unlocked or four fingers were wrong | when `start_check` says, and for 30 seconds |
| `start_check` | makes no difference | decides when it starts, see above |
| The password | works at the same time | has to wait until the reader has given up |

### `[greeter]`

| Key | Default | |
|---|---|---|
| `state` | `"/var/lib/greetlock/state.toml"` | the last user and their sessions |
| `sessions` | `["/usr/local/share/wayland-sessions", "/usr/share/wayland-sessions"]` | |

### `[splash]`

| Key | Default | |
|---|---|---|
| `theme` | that of `[general]` | another look only for the boot splash, see [Themes](#themes) for what there is |
| `wait_for_driver` | `0` | for how many seconds at most, up to 30, the firmware's picture stays until the graphics card's driver is there, see [above](#boot-splash) |
| `layout`, `variant`, `options` | of the console | the keyboard, by xkb's names, also on the login screen. Needed if `KEYMAP` in `/etc/vconsole.conf` is one that xkb doesn't have |
| `handover` | `true` | leave the last picture until the login screen is there |
| `console_prompt` | `"on-failure"` | when systemd asks on the console as well: once the splash has failed, or `"always"`, see [there](docs/boot-splash.md#the-consoles-prompt) |

With a `theme` of its own, the splash has only those widgets of the config that name it: `mode = "splash"`. The others belong
to the look of the lock and login screens. The login screen then begins with another picture than the splash ends with,
so give it a `greeter_fade_in`.

### `[animation]`

`fade_in`, `fade_out`, `greeter_fade_in`, `dots`, `colors`, `stages` (see `when` below) and `shake`, each `{ ms = 200, curve = [0.25, 0.1, 0.25, 1.0] }`. The
curve is a cubic Bézier as in CSS.

### Widgets

`[[background]]`, `[[shape]]`, `[[image]]`, `[[avatar]]`, `[[users]]`, `[[button]]`, `[[label]]`, `[[bar]]` and `[[input]]`,
as many as you like. All of them have:

| Key | |
|---|---|
| `output` | only there: the name of the output, the start of the compositor's description, or a part of [the display's name](#names-of-displays) |
| `mode` | only on the `"lock"`, `"greeter"` or `"splash"` screen, or on some of them: `["lock", "greeter"]` |
| `z` | what is in front, higher is closer |
| `when` | only while nobody does anything (`"idle"`), the password is asked for (`"asking"`) or everybody is shown (`"choosing"`), or some of them: `["idle", "asking"]`. The boot splash is `"asking"` while there is a question. Not for the background and the bar |

There is an idle stage only if the `[[input]]` isn't shown then, and one to choose only if there is a `[[users]]` for `"choosing"`.

All but the background have `at = { anchor = "bottom", x = 0, y = "12%" }`: the distance from an edge (`top`, `bottom`,
`left`, `right`), a corner (`top-left`, …) or the `center`. Shapes, images, avatars, buttons and labels can have
`on_click`: `next-user`, `previous-user`, `choose-user` (shows everybody), `ask` (shows the field), `submit`, `next-session`,
`previous-session`, `suspend`, `reboot`, `power-off`.

- **background**: `color`, also a gradient, `glow = [{ x, y, size, color }]`, lights on it with places and sizes in percent, `path` (PNG, JPEG or WebP, or `"screenshot"` for the desktop), `blur = { passes, size, noise,
  contrast, brightness, vibrancy, vibrancy_darkness }`. `shader`, `animate`, `fps`, `resolution`, `scene` and `overlay` are for one that
  [moves](#backgrounds-that-move).
- **shape**: `width`, `height`, `color`, `radius` (or `"round"`), `border`, `border_color`, `shadow = { size, color, x, y }`, `blur`
  as of the background, for what is behind a color that lets it through. Without a GPU there is only the color.
- **image**: `path` (`{user}` is the login name), `size` of the shorter side, `radius`, `border`, `border_color`, `shadow`.
- **avatar**: the picture of the selected user in a circle. `size`, `border`, `border_color`, `font`, `shadow`.
- **users**: who logs in, and everybody side by side while that is chosen. `size` of the pictures, `step` from one to
  the next, `columns` (how many are shown at once, at most), `selected_color`, `hover_color`, `mark_color` (who is logged
  in), `font`, `font_size`, `weight`, `color`, `shadow`.
- **button**: `icon` (`power-off`, `reboot`, `suspend`, `submit`, `caps-lock`, `check`, `previous`, `next`, `lock`, `keyboard`) in a circle, `size`, `icon_color`,
  `color`, `hover_color`.
- **label**: `text`, or `command = ["program", "argument"]` every `interval` seconds while somebody can see it (0: once), `font`, `size`, `weight`, `color`,
  `align`, `shadow`.
- **bar**: `width`, `height`, `radius`, `color`, `done_color`. How far the boot or an update is, only on the splash.
- **input**: `width`, `height`, `radius`, `border`, `color`, `border_color`, `check_color`, `fail_color`, `caps_color`,
  `text_color`, `font`, `font_size`, `weight`, `placeholder`, `prompt_text` (while there is a question, such as for a one-time code: `"{prompt}"`), `check_text`, `fail_text`, `switch_text`, `dot` (a character for each typed one, such as `"*"`, instead of a dot), `cursor` (a block after it that blinks, on the battery only for 10 seconds after a key, and a line that turns while the password is checked), `dot_size`,
  `dot_spacing`, `hide_length`, `align`, `submit` (a button once something was typed), `caps_icon`, `shake` (how far it
  moves after a wrong password), `shadow`.

Texts can have variables: `{time:%H:%M}`, `{user}`, `{name}`, `{session}`, `{layout}`, `{other_layout}` (empty for the
first one), `{prompt}`, `{error}`, `{info}`, `{fingerprint}`, `{attempts}`, `{back}`, and on the splash `{step}`, `{left}` and `{failures}`. `{error:Sorry: %s}` shows the text
around `%s` only if there is an error, and `{error|info|"Hello"}` the first of them that isn't empty.

## License

MIT or Apache 2.0, at your option. The blur shaders come from [hyprlock](https://github.com/hyprwm/hyprlock), under the
BSD 3-Clause license ([LICENSE-hyprlock](LICENSE-hyprlock)).

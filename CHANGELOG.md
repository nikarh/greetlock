# Changelog

All notable changes to this project are documented in this file. The format is based on
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), versions follow [Semantic Versioning](https://semver.org).

## [0.1.2] - 2026-12-30

### Features

- A background without a shader changes the one of the theme (#56) by @nikarh in #56

## [0.1.1] - 2026-12-29

### Fixes

- The signs of the terminal shader don't run out after an hour (#53) by @nikarh in #53
- What is typed appears evenly while a key is held down (#54) by @nikarh in #54

### Documentation

- The latest pre-release is on (#52) by @nikarh in #52

## [0.1.0] - 2026-12-29

### Features

- Read the config by @nikarh
- Keep typed passwords and the memory of the process closed by @nikarh
- Check passwords with PAM or greetd, and fingerprints with fprintd by @nikarh
- Know the users and their sessions, and switch between them by @nikarh
- Draw with OpenGL ES or the CPU by @nikarh
- Lock the screen and log in by @nikarh
- Compositor configs for the login screen that offer nothing else by @nikarh
- Keep typed passwords in memory that not even root can read by @nikarh
- A boot splash in place of Plymouth (#3) by @nikarh in #3
- Texts and the field have the same size in centimeters on every display (#4) by @nikarh in #4
- Themes, and one that looks and works like on a Mac (#5) by @nikarh in #5
- The boot asks in the theme mac like the login screen does (#6) by @nikarh in #6
- Shake on a wrong password in both themes, and a keyboard icon (#10) by @nikarh in #10
- Backgrounds drawn by a shader, which don't move on the battery (#11) by @nikarh in #11
- Moving backgrounds come to rest on the battery, and get going again, without a jerk (#16) by @nikarh in #16
- Large pictures of users are decoded once, and small copies kept (#18) by @nikarh in #18
- The theme "mac" is called "faces" (#21) by @nikarh in #21
- The theme "faces" is called "dusk", and packages install the themes (#22) by @nikarh in #22
- Turn the displays off when nobody is there (#26) by @nikarh in #26
- The login screen stays until the desktop draws (#27) by @nikarh in #27
- Only asks to see the desktop when it has to (#28) by @nikarh in #28
- The check of the password can start before Enter (#30) by @nikarh in #30
- **splash:** Hold back the console's password prompt while the splash asks (#42) by @nikarh in #42
- Backgrounds move while the machine shuts down (#45) by @nikarh in #45
- A smaller initramfs: compiled config, and only the font faces that are used (#46) by @nikarh in #46
- Aurora is the default theme (#47) by @nikarh in #47
- Eight more themes, and shapes that blur what is behind them (#48) by @nikarh in #48
- Zoom, sizes by the display, scales by its name, and a still picture for each display (#49) by @nikarh in #49
- Shaders on top of the texts, and a better terminal, lagoon and orbit (#50) by @nikarh in #50

### Fixes

- Write errors of the lock screen to the journal by @nikarh
- Report the lock as shown only once the desktop is covered by @nikarh
- Unlock only for a fingerprint of the own scan by @nikarh
- Offer the fingerprint only for the user it unlocks by @nikarh
- A polkit rule that is worth nothing without the unit by @nikarh
- Draw nothing for an image that is too large for the GPU by @nikarh
- Keep the memory closed where Yama doesn't guard it by @nikarh
- Leave no picture of the desktop on a monitor that goes off by @nikarh
- Lose no request to lock, outlast every crash and bound the login screens by @nikarh
- Return as soon as the lock screen is shown by @nikarh
- Let the login screen sleep with a monitor off by @nikarh
- A half-typed password doesn't keep the machine from hibernating (#2) by @nikarh in #2
- A compositor that looks who connects sees it from the start (#7) by @nikarh in #7
- No black picture between the desktop and the lock screen (#9) by @nikarh in #9
- A locked screen stays locked, and one that can be unlocked (#13) by @nikarh in #13
- Typed passwords are wiped earlier, and logind is told and heard more reliably (#14) by @nikarh in #14
- The splash trusts only root, and nobody can hold it up (#15) by @nikarh in #15
- What is typed, who can unlock and pictures of users are safer when something goes wrong (#17) by @nikarh in #17
- A child started meanwhile doesn't keep the copies of pictures locked (#19) by @nikarh in #19
- Standby says that it waits (#23) by @nikarh in #23
- **bench:** The picture of the desktop is made before anybody waits for it (#29) by @nikarh in #29
- The step on the boot splash stays away while an answer is checked (#34) by @nikarh in #34
- The lock screen stays until the second login screen draws (#33) by @nikarh in #33
- **splash:** Draw in the mode of video= from the start (#38) by @nikarh in #38
- The login screen ends only once its last picture is on the display (#41) by @nikarh in #41
- The login screen's backgrounds set off after a second, and ease smoothly (#40) by @nikarh in #40
- The lock screen counts as shown once the displays have it (#43) by @nikarh in #43
- The login screen says that it is opaque, and its backgrounds set off at once (#44) by @nikarh in #44

### Performance

- Wait and draw less by @nikarh
- Draw a frame without the heap, take the time from the C library by @nikarh
- No copies of pictures by @nikarh
- Don't sleep after handling events by @nikarh
- A moving background doesn't delay the lock (#12) by @nikarh in #12
- Every frame fits into the time of one at 90 Hz (#20) by @nikarh in #20
- Nothing goes on while nobody can see it (#24) by @nikarh in #24
- Locking from standby waits for one frame of the display, not several (#25) by @nikarh in #25

### Documentation

- Explain what it does and how by @nikarh
- How to report vulnerabilities, and what fingerprints count by @nikarh
- Watcher, fades and what a lock screen can't prevent by @nikarh
- What comes from the system and what is compiled in by @nikarh
- The Arch package, and how changes get to main by @nikarh
- Show the lock screen, the login screen and the boot in the README (#8) by @nikarh in #8
- Animations without a console or a black picture (#36) by @nikarh in #36
- The console's password prompt behind the boot splash (#39) by @nikarh in #39

[0.1.2]: https://github.com/nikarh/greetlock/compare/v0.1.1..v0.1.2
[0.1.1]: https://github.com/nikarh/greetlock/compare/v0.1.0..v0.1.1

<!-- generated by git-cliff -->

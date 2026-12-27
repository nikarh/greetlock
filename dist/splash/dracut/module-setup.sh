#!/bin/bash
# The boot splash of greetlock, for dracut.

check() {
  require_binaries greetlock greetlock-splash || return 1
}

depends() {
  # drm has the drivers of the displays
  echo systemd drm
}

install() {
  # shellcheck disable=SC2154 # both are dracut's
  local units=$systemdsystemunitdir image=$initdir
  inst_multiple greetlock-splash
  ln -sfn greetlock-splash "$image/usr/bin/plymouth"
  inst_simple "$units/greetlock-splash.service"
  inst_simple "$units/greetlock-splash-new-root.service"
  mkdir -p "$image$units/sysinit.target.wants" "$image$units/initrd-switch-root.target.wants"
  ln -sfn ../greetlock-splash.service "$image$units/sysinit.target.wants/"
  ln -sfn ../greetlock-splash-new-root.service "$image$units/initrd-switch-root.target.wants/"
  # The config, pictures, fonts and the keymap
  greetlock splash-image "$image" || dfatal "the boot splash has no config, fonts or keymap"
}

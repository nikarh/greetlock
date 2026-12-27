#!/bin/sh
# Installs the units of the boot splash, the names of Plymouth that others know it by, and what builds it into an
# initramfs: `dist/splash/install.sh [DIRECTORY]`, for a package the one that it is made from. The programs greetlock and
# greetlock-splash belong into /usr/bin, and Plymouth can't be installed as well.
set -eu
to=${1:-}
cd "$(dirname "$0")"
units=$to/usr/lib/systemd/system

mkdir -p "$to/usr/bin"
ln -sfn greetlock-splash "$to/usr/bin/plymouth"
install -Dm644 -t "$units" ./*.service
for dropin in */greetlock-splash.conf; do
  install -Dm644 "$dropin" "$units/$dropin"
done

# The units of others are ordered after these
ln -sfn greetlock-splash.service "$units/plymouth-start.service"
ln -sfn greetlock-splash-quit.service "$units/plymouth-quit.service"
ln -sfn greetlock-splash-quit.service "$units/plymouth-quit-wait.service"
want() { # target, unit
  mkdir -p "$units/$1.target.wants"
  ln -sfn "../$2" "$units/$1.target.wants/$2"
}
want multi-user greetlock-splash-quit.service
want multi-user greetlock-splash-guard.service
for target in poweroff reboot halt kexec; do
  want "$target" greetlock-splash-shutdown.service
done

install -Dm644 mkinitcpio "$to/usr/lib/initcpio/install/greetlock-splash"
install -Dm755 dracut/module-setup.sh "$to/usr/lib/dracut/modules.d/90greetlock-splash/module-setup.sh"

#!/usr/bin/env bash
# Prepares GitHub's runners for the tests: QEMU, and KVM for the runner's user.
set -euo pipefail
echo 'KERNEL=="kvm", GROUP="kvm", MODE="0666", OPTIONS+="static_node=kvm"' | sudo tee /etc/udev/rules.d/99-kvm.rules
sudo udevadm control --reload-rules
sudo udevadm trigger --name-match=kvm
# The mirrors sometimes stop in the middle of an answer. apt would wait for as long as the job may take
apt() { sudo timeout 120 apt-get -o Acquire::Retries=3 -o Acquire::http::Timeout=15 -o Acquire::https::Timeout=15 "$@"; }
# Nobody reads manuals here, and their index takes longer than the packages
sudo rm -f /var/lib/man-db/auto-update
apt update -qq || apt update -qq
apt install -y -qq --no-install-recommends qemu-system-x86 qemu-utils genisoimage libpam0g-dev \
  swtpm imagemagick fonts-dejavu-core

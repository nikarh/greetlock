#!/usr/bin/env bash
# Prepares GitHub's runners for the tests: QEMU, and KVM for the runner's user.
set -euo pipefail
echo 'KERNEL=="kvm", GROUP="kvm", MODE="0666", OPTIONS+="static_node=kvm"' | sudo tee /etc/udev/rules.d/99-kvm.rules
sudo udevadm control --reload-rules
sudo udevadm trigger --name-match=kvm
sudo apt-get update -qq
sudo apt-get install -y -qq --no-install-recommends qemu-system-x86 qemu-utils genisoimage libpam0g-dev \
  swtpm imagemagick fonts-dejavu-core

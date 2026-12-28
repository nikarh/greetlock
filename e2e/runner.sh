#!/usr/bin/env bash
# Prepares GitHub's runners for the tests: QEMU, and KVM for the runner's user. `runner.sh fetch` gets the packages, which
# then are in the cache with the image: of ten jobs one often had a mirror that doesn't answer.
set -euo pipefail
packages=(qemu-system-x86 qemu-utils genisoimage libpam0g-dev swtpm imagemagick fonts-dejavu-core)
debs=~/.cache/greetlock-e2e/debs
echo 'KERNEL=="kvm", GROUP="kvm", MODE="0666", OPTIONS+="static_node=kvm"' | sudo tee /etc/udev/rules.d/99-kvm.rules
sudo udevadm control --reload-rules
sudo udevadm trigger --name-match=kvm
# Pages of 2 MB for the memory of the machines, at most 12 GB of them
sudo sysctl -q vm.nr_overcommit_hugepages=6000
# Nobody reads manuals here, and their index takes longer than the packages
sudo rm -f /var/lib/man-db/auto-update
# A mirror sometimes stops in the middle of an answer. apt would wait for as long as the job may take
apt() {
  sudo timeout -k 5 120 apt-get -o Acquire::Retries=3 -o Acquire::http::Timeout=15 -o Acquire::https::Timeout=15 "$@"
}
if [[ ${1:-} == fetch ]]; then
  mkdir -p "$debs/partial"
  apt update -qq || apt update -qq
  apt install -y -qq --no-install-recommends --download-only -o Dir::Cache::archives="$debs" "${packages[@]}"
  sudo rm -rf "$debs/partial" "$debs/lock"
  sudo chown -R "$USER": "$debs"
fi
# The runner may have changed since then
if ! said=$(sudo dpkg -i "$debs"/*.deb 2>&1); then
  grep -B1 -A6 '^dpkg:' <<<"$said"
  apt update -qq || apt update -qq
  apt --fix-broken install -y -qq
  apt install -y -qq --no-install-recommends "${packages[@]}"
fi

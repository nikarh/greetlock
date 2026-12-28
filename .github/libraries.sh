#!/usr/bin/env bash
# What greetlock links, and a font for the tests, on GitHub's runners.
set -euo pipefail
# The mirrors sometimes stop in the middle of an answer. apt would wait for as long as the job may take
apt() { sudo timeout 120 apt-get -o Acquire::Retries=3 -o Acquire::http::Timeout=15 -o Acquire::https::Timeout=15 "$@"; }
# Nobody reads manuals here, and their index takes longer than the packages
sudo rm -f /var/lib/man-db/auto-update
apt update -qq || apt update -qq
apt install -y -qq --no-install-recommends pkg-config libdbus-1-dev libfontconfig-dev libinput-dev \
  libpam0g-dev libudev-dev libwayland-dev libxkbcommon-dev fontconfig fonts-dejavu-core

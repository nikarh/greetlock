#!/usr/bin/env bash
# What greetlock links, and a font for the tests, on GitHub's runners.
set -euo pipefail
sudo apt-get update -qq
sudo apt-get install -y -qq --no-install-recommends pkg-config libdbus-1-dev libfontconfig-dev libinput-dev \
  libpam0g-dev libudev-dev libwayland-dev libxkbcommon-dev fontconfig fonts-dejavu-core

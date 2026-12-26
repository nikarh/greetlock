#!/usr/bin/env bash
# Arch splits QEMU's virtio graphics card into packages of their own. Without them installed, this unpacks the ones
# that match the installed QEMU into the tests' cache, where e2e/vm.py finds them. Nothing on the system changes.
set -euo pipefail
cache="${GREETLOCK_VM_DIR:-${XDG_CACHE_HOME:-${HOME}/.cache}/greetlock-e2e}"
tmp=$(mktemp -d)
trap 'rm -rf "${tmp}"' EXIT
rm -rf "${cache}/modules"
mkdir -p "${cache}/modules"
for package in qemu-hw-display-virtio-gpu qemu-hw-display-virtio-gpu-pci; do
  url=$(pacman -Sp "${package}" | tail -1)
  file="${tmp}/${url##*/}"
  curl -fsL -o "${file}" "${url}"
  curl -fsL -o "${file}.sig" "${url}.sig"
  pacman-key --verify "${file}.sig" >/dev/null 2>&1 || { echo "bad signature: ${url}" >&2; exit 1; }
  bsdtar -xf "${file}" -C "${cache}/modules" --strip-components 3 usr/lib/qemu
done

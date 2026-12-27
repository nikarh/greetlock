#!/usr/bin/env bash
# Arch splits QEMU's virtio graphics card into packages of their own. Without them installed, this unpacks the ones
# that match the installed QEMU into the tests' cache, where e2e/vm.py finds them, and swtpm for the tests with a TPM.
# Nothing on the system changes.
set -euo pipefail
cache="${GREETLOCK_VM_DIR:-${XDG_CACHE_HOME:-${HOME}/.cache}/greetlock-e2e}"
tmp=$(mktemp -d)
trap 'rm -rf "${tmp}"' EXIT
unpack() { # package, where to, parts of the paths to leave out, what
  local url file
  url=$(pacman -Sp "$1" --print-format '%n %l' | sed -n "s/^$1 //p")
  file="${tmp}/${url##*/}"
  curl -fsL -o "${file}" "${url}"
  curl -fsL -o "${file}.sig" "${url}.sig"
  pacman-key --verify "${file}.sig" >/dev/null 2>&1 || { echo "bad signature: ${url}" >&2; exit 1; }
  bsdtar -xf "${file}" -C "$2" --strip-components "$3" "$4"
}

rm -rf "${cache}/modules" "${cache}/swtpm"
mkdir -p "${cache}/modules" "${cache}/swtpm"
for package in qemu-hw-display-virtio-gpu qemu-hw-display-virtio-gpu-pci; do
  unpack "${package}" "${cache}/modules" 3 usr/lib/qemu
done
unpack swtpm "${cache}/swtpm" 1 usr
unpack libtpms "${cache}/swtpm" 1 usr

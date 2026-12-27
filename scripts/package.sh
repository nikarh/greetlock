#!/usr/bin/env bash
# The release files of this machine's architecture, in out/: greetlock-<arch>-linux-gnu.tar.gz and its SBOM,
# <archive>.spdx.json. The archive is flat: greetlock, greetlock-splash, the README, the changelog, the licenses, and dist/ with the
# files that a package installs.
#
# greetlock links the system's libraries, which it has to share with the rest of the desktop (docs/design.md), so there is
# no static build, and the glibc it needs is at most the one of the machine that builds it, checked here. The binary
# carries the list of crates it was built from (cargo-auditable's .dep-v0 section), which `cargo audit bin`, Syft, Trivy
# and Grype read; the SBOM is Syft's reading of it.
#
# Needs cargo-auditable and syft (mise run package installs them), and jq.
set -euo pipefail
cd "$(dirname "$0")/.."
# Ubuntu 24.04, Debian 13, Fedora 40, RHEL 10
glibc=2.39
libraries='libc.so.6 libm.so.6 libgcc_s.so.1 libdbus-1.so.3 libfontconfig.so.1 libinput.so.10 libpam.so.0 libudev.so.1
  libwayland-client.so.0 libwayland-egl.so.1 libxkbcommon.so.0'
arch=$(uname -m)
version=$(cargo pkgid | sed 's/.*[#@]//')${GREETLOCK_VERSION_SUFFIX:-}
mtime=$(git log -1 --format=%ct 2>/dev/null || echo 0)
name=greetlock-${arch}-linux-gnu
binaries=(greetlock greetlock-splash)
stage=target/package/${name}

cargo auditable build --locked --release --workspace
rm -rf out target/package
mkdir -p out "${stage}"

for program in "${binaries[@]}"; do
  binary=target/release/${program}
  newest=$(objdump -T "${binary}" | grep -oE 'GLIBC_[0-9.]+' | sed 's/GLIBC_//' | sort -uV | tail -1)
  if [[ $(printf '%s\n' "${newest}" "${glibc}" | sort -V | tail -1) != "${glibc}" ]]; then
    echo "${binary} needs glibc ${newest}, newer than ${glibc}" >&2
    # To try the packaging on a newer system
    [[ -n ${GREETLOCK_ANY_GLIBC:-} ]] || exit 1
  fi
  while IFS= read -r library; do
    if ! grep -qxF "${library}" < <(tr -s ' ' '\n' <<<"${libraries}") && [[ ${library} != ld-linux* ]]; then
      echo "${binary} links ${library}, which isn't in the list of ${0}" >&2
      exit 1
    fi
  done < <(readelf -dW "${binary}" | sed -n 's/.*(NEEDED).*\[\(.*\)\]$/\1/p')
  grep -q ' \.dep-v0 ' < <(readelf -SW "${binary}") || { echo "${binary} has no dependency list" >&2; exit 1; }
  reported=$("${binary}" --version)
  [[ ${reported} == "${program} ${version}" ]] || { echo "it is ${reported}, expected ${program} ${version}" >&2; exit 1; }
done

if [[ -f CHANGELOG.md ]]; then cp CHANGELOG.md "${stage}/"; else git cliff --offline -o "${stage}/CHANGELOG.md"; fi
install -m 0755 "${binaries[@]/#/target/release/}" "${stage}/"
install -m 0644 README.md LICENSE-MIT LICENSE-APACHE LICENSE-hyprlock "${stage}/"
cp -R dist "${stage}/dist"
chmod -R u=rwX,go=rX "${stage}/dist"
# The same files give the same archive: no owner, times or order of the machine it was made on.
tar -C "${stage}" --owner=0 --group=0 --numeric-owner --sort=name --mtime="@${mtime}" -c "${binaries[@]}" README.md \
  CHANGELOG.md LICENSE-MIT LICENSE-APACHE LICENSE-hyprlock dist | gzip -9n >"out/${name}.tar.gz"
sbom=out/${name}.tar.gz.spdx.json
SYFT_CHECK_FOR_APP_UPDATE=false syft scan -q "out/${name}.tar.gz" -o "spdx-json=${sbom}"
jq -e '[.packages[] | select(.name == "greetlock" or .name == "greetlock-splash")] | length == 2' "${sbom}" >/dev/null ||
  { echo "${sbom} doesn't list the crates of both programs" >&2; exit 1; }
ls -l out

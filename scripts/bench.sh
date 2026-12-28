#!/usr/bin/env bash
# How long frames take on this machine. With --trial: only whether the benchmarks still work, a few frames of each and no
# limits, also without a GPU.
#
# There is nothing in the environment that leads to the session of whoever runs it.
set -euo pipefail
cd "$(dirname "$0")/.."

profile=(--release)
if [[ ${1:-} == --trial ]]; then
  profile=()
  export GREETLOCK_BENCH_TRIAL=1
fi
nobody=unix:path=/dev/null/nobody
exec env -u MESA_SHADER_CACHE_DIR -u WAYLAND_DISPLAY -u WAYLAND_SOCKET -u XDG_RUNTIME_DIR -u GREETD_SOCK -u XDG_SESSION_ID \
  DBUS_SYSTEM_BUS_ADDRESS=$nobody DBUS_SESSION_BUS_ADDRESS=$nobody XDG_CACHE_HOME="$PWD/target/bench/cache" \
  cargo test "${profile[@]}" --locked --no-fail-fast -p greetlock -p greetlock-splash -p greetlock-gl --lib --bins -- \
  --ignored --nocapture --test-threads 1 bench

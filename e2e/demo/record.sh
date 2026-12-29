#!/bin/sh
# Records the pictures and animations of the README again: e2e/demo/record.sh [lock] [switch] [boot] [stills] [themes]
#
# record.py films in the VMs of the end-to-end tests, compose.py makes docs/media/ of it, in a container. Look at them
# before you commit them. Needs what e2e/ needs, python-pillow and podman, and `mise run build` before.
set -e
cd "$(dirname "$0")/../.."
[ $# -gt 0 ] || set -- lock switch boot stills themes
python3 -B e2e/demo/record.py "$@"
podman build -q --network=host --security-opt label=disable -t greetlock-demo e2e/demo
mkdir -p docs/media
podman run --rm --network=none --security-opt label=disable -v "$PWD/e2e/demo":/src:ro -v "$PWD/docs/media":/out \
	-v "${GREETLOCK_VM_DIR:-$HOME/.cache/greetlock-e2e}/demo":/work:ro greetlock-demo python3 -B /src/compose.py "$@"

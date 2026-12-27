#!/bin/sh
# Try Sashlight on a real desktop in a container, without touching the one in use:
#     cargo build && tests/desktop/run.sh gnome
# The desktops are gnome, kde, xfce, mate, lxqt and cinnamon. Pictures and logs end up in target/desktop/<name>.
set -eu
cd "$(dirname "$0")/../.."
desktop=${1:?which desktop?}
program=$(realpath "${2:-${CARGO_TARGET_DIR:-target}/debug/sashlight}")
out=$PWD/target/desktop/$desktop
docker=${DOCKER:-docker}
rm -rf "$out"
mkdir -p "$out"
chmod 777 "$out"
$docker build -q --build-arg "DESKTOP=$desktop" -t "sashlight-test-$desktop" - < tests/desktop/Containerfile > /dev/null
exec $docker run --rm --init --network none --shm-size 256m --label sashlight-test \
    -v "$PWD/tests/desktop:/tests:ro" -v "$PWD/assets:/assets:ro" -v "$program:/usr/local/bin/sashlight:ro" -v "$out:/out" \
    "sashlight-test-$desktop"

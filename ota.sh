#!/bin/sh
# Build an app image and upload it to a SmallTV already running this project.
# Usage: ./ota.sh [device-ip] or ./ota.sh --build-only
set -eu
umask 077
cd "$(dirname "$0")"
ip=${1:-10.0.3.250}
config=${GEEKMAGIC_ENV_FILE:-"$PWD/.env"}
case "$config" in /*) ;; *) config="$PWD/$config" ;; esac
[ -f "$config" ] || { echo "Missing device configuration file" >&2; exit 1; }
if [ -f "$HOME/export-esp.sh" ]; then
  . "$HOME/export-esp.sh"
fi
GEEKMAGIC_ENV_FILE="$config" cargo build --release --locked
mkdir -p dist
espflash save-image --chip esp32 --flash-size 8mb \
  target/xtensa-esp32-none-elf/release/geekmagic-tokens dist/geekmagic-tokens.bin
[ "$ip" = --build-only ] && exit 0
. "$config"
: "${DEVICE_TOKEN:?set DEVICE_TOKEN in .env}"
curl -sS --fail-with-body --max-time 180 -H "Expect:" -H "X-Device-Token: $DEVICE_TOKEN" \
  --data-binary @dist/geekmagic-tokens.bin "http://$ip/update"

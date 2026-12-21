#!/bin/sh
set -eu
here=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
root=$(CDPATH= cd -- "$here/.." && pwd)
version=$(cat "$root/current-version")
PI_MANAGED_INSTALL_ROOT="$root"
export PI_MANAGED_INSTALL_ROOT
exec "$root/releases/$version/node_modules/.bin/pi" "$@"

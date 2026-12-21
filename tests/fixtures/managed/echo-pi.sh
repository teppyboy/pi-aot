#!/bin/sh
set -eu
: "${HOME:?}"
mkdir -p "$HOME/.pi-fixture"
printf 'echo %s\n' "$*" > "$HOME/.pi-fixture/echo.out"
printf '%s\n' "$PWD" > "$HOME/.pi-fixture/echo.cwd"
printf '%s\n' "$PI_MANAGED_INSTALL_ROOT" > "$HOME/.pi-fixture/echo.root"
printf 'echo %s\n' "$*"
exit 42

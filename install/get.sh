#!/bin/sh
set -eu

# Keep the call last so a truncated pipe can't start an incomplete install.
main() {
    case $(uname -s) in
        Linux) os=linux ;;
        Darwin) os=darwin ;;
        *) echo 'Expected Linux or macOS' >&2; exit 1 ;;
    esac
    case $(uname -m) in
        x86_64|amd64) arch=x64 ;;
        aarch64|arm64) arch=arm64 ;;
        *) echo 'Expected x64 or ARM64' >&2; exit 1 ;;
    esac
    target="$os-$arch"
    if [ "$target" = linux-x64 ]; then
        set --
    else
        if [ "${1:-}" != --experimental ]; then
            printf 'Install the experimental %s build? [y/N] ' "$target" >&2
            if ! IFS= read -r answer </dev/tty; then
                echo 'No terminal. Pass --experimental to opt in.' >&2
                exit 1
            fi
            case "$answer" in
                [Yy]|[Yy][Ee][Ss]) ;;
                *) echo 'Installation cancelled.' >&2; exit 1 ;;
            esac
        fi
        set -- --experimental
    fi
    python3 -I -c 'import sys; sys.exit(0 if sys.version_info >= (3, 11) else "Python 3.11+ required")'
    prefix="${HOME:?}/.local/opt/pi-aot"
    tmp=$(mktemp -d)
    trap 'rm -rf -- "$tmp"' EXIT
    src=https://raw.githubusercontent.com/teppyboy/pi-aot/8f3cafd2350d29e93576416d8bd042abc53e784b
    url=https://github.com/teppyboy/pi-aot/releases/download/v0.1.0/pi-aot-$target.zip
    mkdir "$tmp/install" "$tmp/release"
    for file in install/install.sh release/targets.json; do
        curl --proto '=https' -fsSL "$src/$file" -o "$tmp/$file"
    done
    (cd "$tmp" && python3 -I -c '
import hashlib, pathlib, sys
for line in sys.stdin:
    expected, file = line.split()
    if hashlib.sha256(pathlib.Path(file).read_bytes()).hexdigest() != expected:
        sys.exit(f"Checksum mismatch: {file}")
' <<'HASHES'
2b5a5591849523ffa66d17d053cb8ad3250cde600d620fd477d6d1811e52be77  install/install.sh
60da2a5f058ec8a8e7d68a69378f2d81bd91358f72045d380faa5bbeaffe5b5d  release/targets.json
HASHES
    )
    for asset in "$url" "$url.sha256"; do
        curl --proto '=https' -fsSL "$asset" -o "$tmp/${asset##*/}"
    done
    sh "$tmp/install/install.sh" --prefix "$prefix" --assets "$tmp" "$@"
}
main "$@"

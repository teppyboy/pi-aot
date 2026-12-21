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
    src=https://raw.githubusercontent.com/teppyboy/pi-aot/e507322330af7db6ceaea84d6e0faf837446d0ec
    url=https://github.com/teppyboy/pi-aot/releases/download/v0.1.1/pi-aot-$target.zip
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
a4b33d9105731cc89f433a350035c6fdf004401252eedefda284752da549acef  release/targets.json
HASHES
    )
    for asset in "$url" "$url.sha256"; do
        curl --proto '=https' -fsSL "$asset" -o "$tmp/${asset##*/}"
    done
    sh "$tmp/install/install.sh" --prefix "$prefix" --assets "$tmp" "$@"
    setup_path
}

setup_path() {
    shell=${SHELL:-sh}
    entry='case ":${PATH-}:" in
    *:"$HOME/.local/opt/pi-aot/bin":*) ;;
    *) export PATH="$HOME/.local/opt/pi-aot/bin${PATH:+:$PATH}" ;;
esac'
    case ${shell##*/} in
        bash)
            rc=$HOME/.bashrc
            if [ "$os" = darwin ]; then
                rc=$HOME/.bash_profile
                for profile in .bash_profile .bash_login .profile; do
                    if [ -f "$HOME/$profile" ]; then rc=$HOME/$profile; break; fi
                done
            fi ;;
        zsh) rc=${ZDOTDIR:-$HOME}/.zshrc ;;
        fish)
            rc=${XDG_CONFIG_HOME:-$HOME/.config}/fish/config.fish
            entry='fish_add_path "$HOME/.local/opt/pi-aot/bin"' ;;
        sh|dash) rc=$HOME/.profile ;;
        *) printf 'Add %s/bin to PATH in your shell configuration.\n' "$prefix"; return ;;
    esac
    marker='# pi-aot PATH'
    if [ -L "$rc" ] || { [ -e "$rc" ] && [ ! -f "$rc" ]; }; then
        printf 'Skipped %s. Add %s/bin to PATH manually.\n' "$rc" "$prefix"
        return
    fi
    mkdir -p "${rc%/*}"
    if [ ! -f "$rc" ] || ! grep -Fqx "$marker" "$rc"; then
        printf '\n%s\n%s\n' "$marker" "$entry" >> "$rc"
    fi
    printf 'PATH configured in %s. Open a new terminal to use pi-aot.\n' "$rc"
}
main "$@"

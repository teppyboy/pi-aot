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
    curl --proto '=https' -fsSL https://api.github.com/repos/teppyboy/pi-aot/releases/latest -o "$tmp/latest"
    tag=$(python3 -I -c '
import json, re, sys
release = json.load(open(sys.argv[1]))
tag = release["tag_name"]
if release["draft"] is not False or release["prerelease"] is not False or not re.fullmatch(r"v[0-9]+\.[0-9]+\.[0-9]+", tag):
    sys.exit("Invalid stable release")
print(tag)
' "$tmp/latest")
    src=https://raw.githubusercontent.com/teppyboy/pi-aot/$tag
    url=https://github.com/teppyboy/pi-aot/releases/download/$tag/pi-aot-$target.zip
    mkdir "$tmp/install" "$tmp/release"
    for file in install/install.sh release/targets.json; do
        curl --proto '=https' -fsSL "$src/$file" -o "$tmp/$file"
    done
    (cd "$tmp" && python3 -I -c '
import hashlib, json, pathlib, re, sys
if hashlib.sha256(pathlib.Path("install/install.sh").read_bytes()).hexdigest() != "2b5a5591849523ffa66d17d053cb8ad3250cde600d620fd477d6d1811e52be77":
    sys.exit("Checksum mismatch: install/install.sh")
target = sys.argv[1]
assets = json.loads(pathlib.Path("latest").read_bytes())["assets"]
digest, = [a["digest"] for a in assets if a["name"] == f"pi-aot-{target}.zip"]
expected = json.loads(pathlib.Path("release/targets.json").read_bytes())["targets"][target]["sha256"]
if not re.fullmatch(r"[a-f0-9]{64}", expected) or digest != "sha256:" + expected:
    sys.exit("Release asset does not match registry")
' "$target")
    for asset in "$url" "$url.sha256"; do
        curl --proto '=https' -fsSL "$asset" -o "$tmp/${asset##*/}"
    done
    sh "$tmp/install/install.sh" --prefix "$prefix" --assets "$tmp" "$@"
    setup_path
}

setup_path() {
    case ":${PATH-}:" in *:"$prefix/bin":*) return ;; esac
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
        sh|dash|ash|ksh|mksh) rc=$HOME/.profile ;;
        *) printf 'Add %s/bin to PATH in your shell configuration.\n' "$prefix"; return ;;
    esac
    marker='# pi-aot PATH'
    # Appending keeps a link to a dotfiles checkout intact. A broken link has nowhere to write.
    if { [ -L "$rc" ] || [ -e "$rc" ]; } && { [ ! -f "$rc" ] || [ ! -w "$rc" ]; } ||
        ! mkdir -p "${rc%/*}"; then
        printf 'Skipped %s. Add %s/bin to PATH manually.\n' "$rc" "$prefix"
        return
    fi
    if [ ! -f "$rc" ] || ! grep -Fqx "$marker" "$rc"; then
        printf '\n%s\n%s\n' "$marker" "$entry" >> "$rc"
        printf 'Added pi-aot to PATH in %s. Open a new terminal to use it.\n' "$rc"
    fi
}
main "$@"

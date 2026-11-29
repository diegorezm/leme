#!/usr/bin/env sh
# Installs (or uninstalls) Leme for the current user on Linux.
# Works from an extracted release tarball or from a git checkout after
# `cargo build --release`.
#
# Usage:
#   ./install.sh                # install to $HOME/.local (override with PREFIX=...)
#   ./install.sh --uninstall    # remove installed files (keeps ~/.config/leme)
set -eu

PREFIX="${PREFIX:-$HOME/.local}"
lib_dir="$PREFIX/lib/leme"
bin_dir="$PREFIX/bin"
apps_dir="$PREFIX/share/applications"
icon_dir="$PREFIX/share/icons/hicolor/scalable/apps"

refresh_desktop() {
    if command -v update-desktop-database >/dev/null 2>&1; then
        update-desktop-database "$apps_dir" >/dev/null 2>&1 || true
    fi
    if command -v gtk-update-icon-cache >/dev/null 2>&1; then
        gtk-update-icon-cache -q -t -f "$PREFIX/share/icons/hicolor" >/dev/null 2>&1 || true
    fi
}

case "${1:-}" in
    --uninstall)
        rm -f "$bin_dir/leme" "$apps_dir/leme.desktop" "$icon_dir/leme.svg"
        rm -rf "$lib_dir"
        refresh_desktop
        printf 'Uninstalled Leme from %s\n' "$PREFIX"
        printf 'User data in %s/leme was kept.\n' "${XDG_CONFIG_HOME:-$HOME/.config}"
        exit 0
        ;;
    -h|--help)
        sed -n '2,8p' "$0" | sed 's/^# \{0,1\}//'
        exit 0
        ;;
    "")
        ;;
    *)
        printf 'Unknown option: %s\n' "$1" >&2
        exit 1
        ;;
esac

script_dir=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)

if [ -f "$script_dir/leme" ]; then
    # Extracted release tarball layout.
    bin_src="$script_dir/leme"
    pdfium_src="$script_dir/libpdfium.so"
    icon_src="$script_dir/icon.svg"
    desktop_src="$script_dir/leme.desktop"
elif [ -f "$script_dir/../target/release/leme" ]; then
    # Repository checkout layout after `cargo build --release`.
    bin_src="$script_dir/../target/release/leme"
    pdfium_src="$script_dir/../target/release/libpdfium.so"
    icon_src="$script_dir/../assets/icon.svg"
    desktop_src="$script_dir/leme.desktop"
else
    printf 'Error: leme binary not found. Run `cargo build --release` first.\n' >&2
    exit 1
fi

for required in "$bin_src" "$pdfium_src" "$icon_src" "$desktop_src"; do
    if [ ! -f "$required" ]; then
        printf 'Error: missing %s\n' "$required" >&2
        exit 1
    fi
done

mkdir -p "$lib_dir" "$bin_dir" "$apps_dir" "$icon_dir"

# Keep libpdfium.so next to the binary: Leme resolves current_exe() and loads it there.
install -m755 "$bin_src" "$lib_dir/leme"
install -m755 "$pdfium_src" "$lib_dir/libpdfium.so"
ln -sf "$lib_dir/leme" "$bin_dir/leme"

install -m644 "$icon_src" "$icon_dir/leme.svg"

# Point Exec at the installed path so desktop launchers find it even if ~/.local/bin isn't in their PATH.
escaped_bin=$(printf '%s' "$bin_dir/leme" | sed 's/[&|\\]/\\&/g')
sed "s|^Exec=leme |Exec=${escaped_bin} |" "$desktop_src" > "$apps_dir/leme.desktop"
chmod 644 "$apps_dir/leme.desktop"

refresh_desktop

printf 'Installed Leme to %s\n' "$bin_dir/leme"
case ":${PATH:-}:" in
    *":$bin_dir:"*) ;;
    *)
        printf 'Note: add %s to your PATH to run `leme` from a terminal.\n' "$bin_dir"
        ;;
esac

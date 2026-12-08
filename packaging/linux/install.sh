#!/bin/sh
# Installs RustCord for you only (no root needed): the program in ~/.local/bin,
# plus its entry and icon in the app menu. Run it again to update.
# `./install.sh --uninstall` removes it again.
set -eu

here=$(cd "$(dirname "$0")" && pwd)
bin="${XDG_BIN_HOME:-$HOME/.local/bin}"
data="${XDG_DATA_HOME:-$HOME/.local/share}"
icon="$data/icons/hicolor/256x256/apps/rustcord.png"
entry="$data/applications/rustcord.desktop"

if [ "${1:-}" = "--uninstall" ]; then
    rm -f "$bin/rustcord" "$entry" "$icon"
    echo "RustCord is uninstalled. Your settings and login stay in ~/.config/rustcord,"
    echo "~/.cache/rustcord and your keyring until you delete them."
    exit 0
fi

# The names on the session bus, running and startable. Prints nothing when
# there is no session bus to ask (over SSH, under sudo) or nothing to ask it with.
bus_names() {
    [ -n "${DBUS_SESSION_BUS_ADDRESS:-}" ] || [ -S "${XDG_RUNTIME_DIR:-}/bus" ] || return 0
    for method in ListNames ListActivatableNames; do
        if command -v dbus-send >/dev/null 2>&1; then
            dbus-send --session --print-reply --dest=org.freedesktop.DBus /org/freedesktop/DBus "org.freedesktop.DBus.$method" 2>/dev/null || true
        elif command -v gdbus >/dev/null 2>&1; then
            gdbus call --session --dest org.freedesktop.DBus --object-path /org/freedesktop/DBus --method "org.freedesktop.DBus.$method" 2>/dev/null || true
        fi
    done
}

# Desktops whose app menu only watches folders that existed when you logged
# in (LXQt's, for one) show a new menu folder's entries after the next login.
new_menu_folder=
[ -d "$(dirname "$entry")" ] || new_menu_folder=1

mkdir -p "$bin" "$(dirname "$icon")" "$(dirname "$entry")"
install -m 755 "$here/rustcord" "$bin/rustcord"
install -m 644 "$here/rustcord.png" "$icon"
sed "s|^Exec=.*|Exec=\"$bin/rustcord\"|" "$here/rustcord.desktop" > "$entry"
chmod 644 "$entry"
command -v update-desktop-database >/dev/null 2>&1 && update-desktop-database -q "$(dirname "$entry")" || true

echo "RustCord is installed: find it in your app menu, or run $bin/rustcord"
if [ -n "$new_menu_folder" ]; then
    echo "If it isn't in your app menu yet, log out and back in."
fi

# RustCord keeps the login in the desktop's keyring (the Secret Service, which
# GNOME Keyring and KDE Wallet provide). Without one, every start asks for a login.
names=$(bus_names)
if [ -n "$names" ] && ! printf '%s\n' "$names" | grep -q 'org\.freedesktop\.secrets'; then
    echo
    echo "No keyring is running, so RustCord can't save your login and will ask you to"
    echo "log in every time it starts. Install one, then log out and back in:"
    echo
    if command -v apt-get >/dev/null 2>&1; then
        echo "    sudo apt install gnome-keyring libpam-gnome-keyring"
    else
        echo "    GNOME Keyring (gnome-keyring) or KDE Wallet, from your package manager"
    fi
fi

#!/bin/sh
# Usage: cargo build --release && sudo packaging/install.sh [--uninstall]
# DESTDIR is only for testing the file layout in a temporary root.
set -eu
cd "$(dirname "$0")/.."
ROOT="${DESTDIR:-}"

files="/usr/local/bin/deckpaneld /usr/local/bin/deckpanelctl /usr/local/bin/deckpanel-ui /usr/local/bin/deckpanel-agent
/etc/systemd/user/deckpanel-agent.service
/etc/dbus-1/system.d/io.github.deckpanel.conf
/usr/share/polkit-1/actions/io.github.deckpanel.policy
/etc/systemd/system/deckpaneld.service
/usr/local/share/applications/deckpanel.desktop"

if [ "${1:-}" = "--uninstall" ]; then
    if [ -z "$ROOT" ]; then
        systemctl --global disable deckpanel-agent.service || true
        systemctl disable --now deckpaneld.service || true
    fi
    for file in $files; do
        rm -f "$ROOT$file"
    done
    if [ -z "$ROOT" ]; then
        systemctl daemon-reload
        systemctl reload dbus.service || true
    fi
    exit 0
fi

for bin in deckpaneld deckpanelctl deckpanel-ui deckpanel-agent; do
    install -Dm755 "target/release/$bin" "$ROOT/usr/local/bin/$bin"
done
install -Dm644 packaging/io.github.deckpanel.conf "$ROOT/etc/dbus-1/system.d/io.github.deckpanel.conf"
install -Dm644 packaging/io.github.deckpanel.policy "$ROOT/usr/share/polkit-1/actions/io.github.deckpanel.policy"
install -Dm644 packaging/deckpaneld.service "$ROOT/etc/systemd/system/deckpaneld.service"
install -Dm644 packaging/deckpanel-agent.service "$ROOT/etc/systemd/user/deckpanel-agent.service"
install -Dm644 packaging/deckpanel.desktop "$ROOT/usr/local/share/applications/deckpanel.desktop"
if [ -n "$ROOT" ]; then
    exit 0
fi
systemctl daemon-reload
systemctl reload dbus.service
systemctl reenable deckpaneld.service
systemctl restart deckpaneld.service
# Each user's session starts it at login.
systemctl --global enable deckpanel-agent.service

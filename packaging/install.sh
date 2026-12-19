#!/bin/sh
# Usage: cargo build --release && sudo packaging/install.sh [--uninstall]
set -eu
cd "$(dirname "$0")/.."

files="/usr/local/bin/deckpaneld /usr/local/bin/deckpanelctl /usr/local/bin/deckpanel-ui /usr/local/bin/deckpanel-agent
/etc/systemd/user/deckpanel-agent.service
/etc/dbus-1/system.d/io.github.deckpanel.conf
/usr/share/polkit-1/actions/io.github.deckpanel.policy
/etc/systemd/system/deckpaneld.service
/usr/local/share/applications/deckpanel.desktop"

if [ "${1:-}" = "--uninstall" ]; then
    systemctl --global disable deckpanel-agent.service || true
    systemctl disable --now deckpaneld.service || true
    rm -f $files
    systemctl daemon-reload
    systemctl reload dbus.service || true
    exit 0
fi

for bin in deckpaneld deckpanelctl deckpanel-ui deckpanel-agent; do
    install -Dm755 "target/release/$bin" "/usr/local/bin/$bin"
done
install -Dm644 packaging/io.github.deckpanel.conf /etc/dbus-1/system.d/io.github.deckpanel.conf
install -Dm644 packaging/io.github.deckpanel.policy /usr/share/polkit-1/actions/io.github.deckpanel.policy
install -Dm644 packaging/deckpaneld.service /etc/systemd/system/deckpaneld.service
install -Dm644 packaging/deckpanel-agent.service /etc/systemd/user/deckpanel-agent.service
install -Dm644 packaging/deckpanel.desktop /usr/local/share/applications/deckpanel.desktop
systemctl daemon-reload
systemctl reload dbus.service
systemctl reenable deckpaneld.service
systemctl restart deckpaneld.service
# Each user's session starts it at login.
systemctl --global enable deckpanel-agent.service

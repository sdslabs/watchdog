#!/bin/bash
set -euo pipefail

if [ "$EUID" -ne 0 ]; then
    echo "run as root" >&2
    exit 1
fi

BIN_DST="/opt/watchdog/bin/watchdog"
PIN_DIR="/sys/fs/bpf/watchdog"

if command -v systemctl >/dev/null 2>&1; then
    systemctl disable --now watchdog-drain.timer >/dev/null 2>&1 || true
    systemctl disable --now watchdog-init.service >/dev/null 2>&1 || true
    rm -f /etc/systemd/system/watchdog-init.service \
          /etc/systemd/system/watchdog-drain.service \
          /etc/systemd/system/watchdog-drain.timer
    systemctl daemon-reload >/dev/null 2>&1 || true
fi

if [ -x "$BIN_DST" ]; then
    "$BIN_DST" ebpf teardown || true
else
    rm -rf "$PIN_DIR"
fi

remove_pam_hook() {
    local pam_file="$1"
    [ -f "$pam_file" ] || return 0

    local tmp_file
    tmp_file="$(mktemp)"
    awk '
        $0 == "# SDSLabs Watchdog configuration START" { skip = 1; next }
        $0 == "# SDSLabs Watchdog configuration END"   { skip = 0; next }
        !skip { print }
    ' "$pam_file" > "$tmp_file"
    mv "$tmp_file" "$pam_file"
    chmod 644 "$pam_file"
}

remove_pam_hook "/etc/pam.d/sudo"
remove_pam_hook "/etc/pam.d/su"

rm -f /run/watchdog-ebpf.lock
echo "uninstalled watchdog eBPF hooks"

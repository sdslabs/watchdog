#!/bin/bash
set -euo pipefail

if [ "$EUID" -ne 0 ]; then
    echo "run as root" >&2
    exit 1
fi

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_DIR="$(cd "$SCRIPT_DIR/.." && pwd)"
BIN_DST="/opt/watchdog/bin/watchdog"
BIN_SRC="${WATCHDOG_BIN_SRC:-$REPO_DIR/target/release/watchdog}"

mkdir -p /opt/watchdog/bin /opt/watchdog/custom-logs
if [ -x "$BIN_SRC" ]; then
    install -m 700 "$BIN_SRC" "$BIN_DST"
elif [ ! -x "$BIN_DST" ]; then
    echo "$BIN_SRC not found (build it or set WATCHDOG_BIN_SRC)" >&2
    exit 1
fi

if ! mountpoint -q /sys/fs/bpf; then
    mount -t bpf bpffs /sys/fs/bpf
fi

"$BIN_DST" ebpf init --force

add_pam_hook() {
    local pam_file="$1"
    [ -f "$pam_file" ] || return 0
    if [ ! -f "${pam_file}.watchdog.bak" ]; then
        cp "$pam_file" "${pam_file}.watchdog.bak"
    fi

    local tmp_file
    tmp_file="$(mktemp)"
    awk '
        $0 == "# SDSLabs Watchdog configuration START" { skip = 1; next }
        $0 == "# SDSLabs Watchdog configuration END"   { skip = 0; next }
        !skip { print }
    ' "$pam_file" > "$tmp_file"

    cat >> "$tmp_file" <<EOF

# SDSLabs Watchdog configuration START
auth    optional pam_exec.so seteuid quiet $BIN_DST drain
session optional pam_exec.so seteuid quiet $BIN_DST drain
# SDSLabs Watchdog configuration END
EOF
    mv "$tmp_file" "$pam_file"
    chmod 644 "$pam_file"
}

add_pam_hook "/etc/pam.d/sudo"
add_pam_hook "/etc/pam.d/su"

if command -v systemctl >/dev/null 2>&1 && [ -d /etc/systemd/system ]; then
    install -m 644 "$SCRIPT_DIR/systemd/watchdog-init.service" /etc/systemd/system/watchdog-init.service
    install -m 644 "$SCRIPT_DIR/systemd/watchdog-drain.service" /etc/systemd/system/watchdog-drain.service
    install -m 644 "$SCRIPT_DIR/systemd/watchdog-drain.timer" /etc/systemd/system/watchdog-drain.timer
    systemctl daemon-reload
    systemctl enable watchdog-init.service >/dev/null 2>&1 || true
    systemctl enable --now watchdog-drain.timer >/dev/null 2>&1 || true
fi

echo "installed $BIN_DST"

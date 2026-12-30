#!/bin/bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
cd "$SCRIPT_DIR"

CONFIG_PATH="/opt/watchdog/config.toml"
USE_EBPF="false"
if [ -f "$CONFIG_PATH" ]; then
    USE_EBPF="$(python3 - "$CONFIG_PATH" <<'PY'
import re, sys
text = open(sys.argv[1]).read()
try:
    import tomllib
    print("true" if tomllib.loads(text).get("use_ebpf") is True else "false")
except ImportError:
    m = re.search(r'^\s*use_ebpf\s*=\s*(true|false)\b', text, re.M)
    print(m.group(1) if m else "false")
PY
)"
fi

# edit `sshd_config` file
cp /etc/ssh/sshd_config /etc/ssh/sshd_config.watchdog.bak
python3 edit-sshd-config.py
cp watchdog_tmp_sshd_config /etc/ssh/sshd_config
rm watchdog_tmp_sshd_config
service sshd restart

# installing ssh pam_exec line
python3 pam-install-ssh.py
cp watchdog_tmp_ssh /etc/pam.d/sshd
rm watchdog_tmp_ssh

# configure sudo/su monitoring based on use_ebpf in config.toml
if [ "$USE_EBPF" = "true" ]; then
    "$SCRIPT_DIR/install-ebpf.sh"
else
    "$SCRIPT_DIR/uninstall-ebpf.sh"
    python3 pam-install-sudo.py
    python3 pam-install-su.py
    cp watchdog_tmp_sudo /etc/pam.d/sudo
    cp watchdog_tmp_su /etc/pam.d/su
    rm watchdog_tmp_sudo watchdog_tmp_su
fi

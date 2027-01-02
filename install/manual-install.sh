#!/bin/bash

set -e

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
cd "$SCRIPT_DIR"

# Install all the files at right place
mkdir -p /opt/watchdog/bin
mkdir -p /opt/watchdog/logs
touch /opt/watchdog/logs/sudo.logs
touch /opt/watchdog/logs/su.logs
touch /opt/watchdog/logs/ssh.logs
mkdir -p /opt/watchdog/custom-logs
touch /opt/watchdog/custom-logs/ssh.logs
touch /opt/watchdog/custom-logs/sudo.logs
touch /opt/watchdog/custom-logs/su.logs
touch /opt/watchdog/custom-logs/auth.logs
touch /opt/watchdog/custom-logs/ebpf.logs

# binary must exist before copying
if [[ ! -x ../target/release/watchdog ]]; then
	echo "Error: ../target/release/watchdog not found."
	echo "Build the watchdog binary first (cargo build --release, or see README.md for the Docker build)."
	exit 1
fi

cp ../target/release/watchdog /opt/watchdog/bin/watchdog
chown root /opt/watchdog/bin/watchdog
chgrp root /opt/watchdog/bin/watchdog
chmod  700 /opt/watchdog/bin/watchdog

cp ../config.toml /opt/watchdog/config.toml
chmod 700 /opt/watchdog/config.toml

# edit `sshd_config` file
cp /etc/ssh/sshd_config /etc/ssh/sshd_config.watchdog.bak
python3 edit-sshd-config.py
cp watchdog_tmp_sshd_config /etc/ssh/sshd_config
rm watchdog_tmp_sshd_config
service sshd restart || echo "warning: sshd restart failed"

# installing ssh pam_exec line
python3 pam-install-ssh.py
cp watchdog_tmp_ssh /etc/pam.d/sshd
rm watchdog_tmp_ssh

# configure sudo/su monitoring based on use_ebpf in config.toml
USE_EBPF="$(python3 "$SCRIPT_DIR/check-ebpf.py" /opt/watchdog/config.toml)"
if [[ "$USE_EBPF" == "true" ]]; then
	"$SCRIPT_DIR/install-ebpf.sh"
else
	"$SCRIPT_DIR/uninstall-ebpf.sh"
	python3 pam-install-sudo.py
	python3 pam-install-su.py
	cp watchdog_tmp_sudo /etc/pam.d/sudo
	cp watchdog_tmp_su /etc/pam.d/su
	rm watchdog_tmp_sudo
	rm watchdog_tmp_su
fi

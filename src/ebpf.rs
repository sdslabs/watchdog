use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

use lib::config::read_config;
use lib::constants::LOG_PATH;
use lib::ebpf::{event, probe};
use lib::errors::*;
use lib::logger::LogTarget;
use lib::notifier::{post_ebpf_alerts, EbpfAlert};
use log::{error, info};
use nix::unistd::{fork, ForkResult};

fn default_log_file() -> String {
    format!("{}/ebpf.logs", LOG_PATH)
}

fn append_lines(log_file: &str, lines: &[String]) -> Result<()> {
    if lines.is_empty() {
        return Ok(());
    }
    if let Some(parent) = Path::new(log_file).parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    let mut f = OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(log_file)?;
    for line in lines {
        writeln!(f, "{}", line)?;
    }
    Ok(())
}

fn dispatch_alerts(alerts: Vec<EbpfAlert>) {
    if alerts.is_empty() {
        return;
    }
    let config = match read_config() {
        Ok(c) => c,
        Err(e) => {
            error!(
                target: LogTarget::EBPF.as_str(),
                "Skipping Slack alert (failed to read config): {}",
                e
            );
            return;
        }
    };

    match fork() {
        Ok(ForkResult::Parent { .. }) => {}
        Ok(ForkResult::Child) => {
            unsafe {
                libc::setsid();
            }
            if let Err(e) = post_ebpf_alerts(&config, &alerts) {
                error!(
                    target: LogTarget::EBPF.as_str(),
                    "Failed to post eBPF Slack alerts: {}",
                    e
                );
            }
            unsafe {
                libc::_exit(0);
            }
        }
        Err(e) => {
            error!(
                target: LogTarget::EBPF.as_str(),
                "Fork failed before Slack notification: {}",
                e
            );
        }
    }
}

fn ebpf_disabled() -> bool {
    matches!(read_config(), Ok(c) if !c.use_ebpf)
}

pub fn handle_ebpf_init(force: bool) -> Result<()> {
    if ebpf_disabled() {
        println!("use_ebpf is false; skipping init");
        return Ok(());
    }
    if probe::load_and_pin(force)? {
        info!(target: LogTarget::EBPF.as_str(), "pinned to {}", probe::PIN_DIR);
        println!("pinned to {}", probe::PIN_DIR);
    } else {
        println!("already pinned at {}", probe::PIN_DIR);
    }
    Ok(())
}

pub fn handle_ebpf_drain() -> Result<()> {
    if ebpf_disabled() || !probe::is_pinned() {
        return Ok(());
    }
    let _lock = probe::acquire_drain_lock()?;
    let mut ring = match probe::open_pinned_ringbuf()? {
        Some(r) => r,
        None => return Ok(()),
    };

    let mut lines = Vec::new();
    let mut alerts = Vec::new();
    while let Some(item) = ring.next() {
        if let Some(evt) = event::read_event(&item) {
            let (line, alert) = event::format_event(&evt);
            lines.push(line);
            if let Some(a) = alert {
                alerts.push(a);
            }
        }
    }

    if !lines.is_empty() {
        append_lines(&default_log_file(), &lines)?;
        dispatch_alerts(alerts);
    }

    Ok(())
}

pub fn handle_ebpf_status() -> Result<()> {
    let entries = probe::list_pins()?;
    println!("{}: {}", probe::PIN_DIR, entries.join(", "));
    Ok(())
}

pub fn handle_ebpf_teardown() -> Result<()> {
    if probe::remove_pins()? {
        println!("removed {}", probe::PIN_DIR);
    }
    Ok(())
}

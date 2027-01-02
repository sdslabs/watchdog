extern crate reqwest;
extern crate serde_json;

use crate::config::Config;
use crate::errors::*;
use crate::logger::LogTarget;
use log::info;
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::io::AsRawFd;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

const THREAD_STATE_FILE: &str = "/run/watchdog-ebpf-threads.json";
const NOTIFY_LOCK_FILE: &str = "/run/watchdog-ebpf-notify.lock";
const THREAD_TTL_SECS: u64 = 24 * 60 * 60;

/// eBPF event kind
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EbpfAlertKind {
    PrivExec,
    SessionExec,
    PrivFail,
    PrivExit,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct ThreadEntry {
    thread_ts: String,
    parent_cmd: String,
    created_at: u64,
}

fn unix_now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn acquire_notify_lock(lock_path: &Path) -> Option<fs::File> {
    if let Some(parent) = lock_path.parent() {
        if !parent.as_os_str().is_empty() {
            let _ = fs::create_dir_all(parent);
        }
    }
    let fh = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .mode(0o600)
        .open(lock_path)
        .ok()?;
    unsafe {
        libc::flock(fh.as_raw_fd(), libc::LOCK_EX);
    }
    Some(fh)
}

fn load_thread_state(path: &Path, now_secs: u64) -> HashMap<u32, ThreadEntry> {
    let raw = match fs::read_to_string(path) {
        Ok(s) => s,
        Err(_) => return HashMap::new(),
    };
    let mut map: HashMap<u32, ThreadEntry> = serde_json::from_str(&raw).unwrap_or_default();
    map.retain(|_, entry| now_secs.saturating_sub(entry.created_at) <= THREAD_TTL_SECS);
    map
}

fn save_thread_state(path: &Path, state: &HashMap<u32, ThreadEntry>) -> Result<()> {
    if state.is_empty() {
        let _ = fs::remove_file(path);
        return Ok(());
    }
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    let tmp_path = path.with_extension(format!("json.tmp.{}", std::process::id()));
    let body = serde_json::to_string(state)?;
    let mut f = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .mode(0o600)
        .open(&tmp_path)?;
    f.write_all(body.as_bytes())?;
    f.sync_all()?;
    drop(f);
    fs::rename(&tmp_path, path)?;
    Ok(())
}

/// eBPF alert payload from `watchdog drain`
#[derive(Clone, Debug)]
pub struct EbpfAlert {
    pub kind: EbpfAlertKind,
    pub auid_user: String,
    pub uid_user: String,
    pub euid_user: String,
    pub pid: u32,
    pub root_pid: u32,
    pub exit_code: i32,
    pub bin: String,
    pub filename: String,
    pub cmdline: String,
    pub comm: String,
}

/// Notifier is an abstract trait to post messages to webhook
///
/// This trait can be implemented for various webhook based applications
/// like Slack, Discord etc.
pub trait Notifier {
    /// Returns corresponding `Notifier` from watchdog config
    fn new(conf: &Config) -> Option<Self>
    where
        Self: Sized;
    /// Post summary for sudo attempts
    fn post_sudo_summary(
        &self,
        conf: &Config,
        pam_ruser: String,
        pwd: String,
        cmd: String,
    ) -> Result<()>;
    /// Post summary for su attempts
    fn post_su_summary(&self, conf: &Config, from: String, to: String) -> Result<()>;
    /// Post summary for ssh attempts
    fn post_ssh_summary(
        &self,
        conf: &Config,
        success: bool,
        user: String,
        pam_user: String,
    ) -> Result<()>;
    /// Post alerts drained from the eBPF ring buffer
    fn post_ebpf_alerts(&self, conf: &Config, alerts: &[EbpfAlert]) -> Result<()>;
}

struct GlobalNotifier(Vec<Box<dyn Notifier>>);

/// Post summary for sudo attempts
pub fn post_sudo_summary(conf: &Config, pam_ruser: String, pwd: String, cmd: String) -> Result<()> {
    let global_notifier = setup(conf);
    for notif in &global_notifier.0 {
        notif.post_sudo_summary(conf, pam_ruser.clone(), pwd.clone(), cmd.clone())?
    }
    Ok(())
}

/// Post summary for su attempts
pub fn post_su_summary(conf: &Config, from: String, to: String) -> Result<()> {
    let global_notifier = setup(conf);
    for notif in &global_notifier.0 {
        notif.post_su_summary(conf, from.clone(), to.clone())?;
    }
    Ok(())
}

/// Post summary for ssh attempts
pub fn post_ssh_summary(conf: &Config, success: bool, user: &str, pam_user: &str) -> Result<()> {
    let global_notifier = setup(conf);
    for notif in &global_notifier.0 {
        notif.post_ssh_summary(conf, success, user.to_string(), pam_user.to_string())?;
    }
    Ok(())
}

/// Post alerts drained from the pinned eBPF ring buffer
pub fn post_ebpf_alerts(conf: &Config, alerts: &[EbpfAlert]) -> Result<()> {
    if alerts.is_empty() {
        return Ok(());
    }
    let global_notifier = setup(conf);
    for notif in &global_notifier.0 {
        notif.post_ebpf_alerts(conf, alerts)?;
    }
    Ok(())
}

fn setup(conf: &Config) -> GlobalNotifier {
    let mut register: Vec<Box<dyn Notifier>> = Vec::new();
    if let Some(slack) = Slack::new(conf) {
        register.push(Box::new(slack));
    }
    GlobalNotifier(register)
}

/// Implements `Notifier` trait for slack
#[derive(Debug)]
pub struct Slack {
    token: String,
    channel: String,
    client: Client,
}

impl Slack {
    fn post_message(&self, text: &str, thread_ts: Option<&str>) -> Result<String> {
        let mut payload = json!({
            "channel": self.channel,
            "text": text
        });
        if let Some(ts) = thread_ts {
            payload["thread_ts"] = json!(ts);
        }
        info!(target: LogTarget::WATCHDOG.as_str(), "Slack payload: {:?}", payload);
        let mut res = self
            .client
            .post("https://slack.com/api/chat.postMessage")
            .header(AUTHORIZATION, format!("Bearer {}", self.token))
            .header(CONTENT_TYPE, "application/json")
            .json(&payload)
            .send()
            .chain_err(|| "Failed to send Slack message")?;

        let body: serde_json::Value = res.json().chain_err(|| "Invalid JSON from Slack")?;
        if !body["ok"].as_bool().unwrap_or(false) {
            return Err(format!(
                "Slack API error: {}",
                body["error"].as_str().unwrap_or("unknown")
            )
            .into());
        }

        let ts = body["ts"].as_str().unwrap_or("").to_string();
        Ok(ts)
    }
}

impl Notifier for Slack {
    fn new(conf: &Config) -> Option<Slack> {
        let token = conf.notifiers.token.trim();
        let channel = conf.notifiers.channel.trim();

        if token.is_empty() || channel.is_empty() || token == "bot_token" {
            return None;
        }

        Some(Slack {
            token: token.to_string(),
            channel: channel.to_string(),
            client: Client::new(),
        })
    }

    fn post_sudo_summary(
        &self,
        conf: &Config,
        pam_ruser: String,
        pwd: String,
        cmd: String,
    ) -> Result<()> {
        let parent_text = format!("{} attempted sudo on {}", pam_ruser, conf.hostname);
        let thread_ts = self.post_message(&parent_text, None)?;
        info!(target: LogTarget::WATCHDOG.as_str(), "Posted parent message: {:?} (ts={})", parent_text, thread_ts);

        let thread_ref = if thread_ts.is_empty() {
            None
        } else {
            Some(thread_ts.as_str())
        };

        let pwd_text = format!("Attempted in :{pwd} ");
        self.post_message(&pwd_text, thread_ref)?;

        let cmd_text = format!("Command :{cmd} ");
        self.post_message(&cmd_text, thread_ref)?;

        Ok(())
    }

    fn post_su_summary(&self, conf: &Config, from: String, to: String) -> Result<()> {
        let text = format!(
            "Switched user from *{}* to *{}* on {}",
            from, to, conf.hostname
        );
        self.post_message(&text, None)?;
        Ok(())
    }

    fn post_ssh_summary(
        &self,
        conf: &Config,
        success: bool,
        user: String,
        pam_user: String,
    ) -> Result<()> {
        let text = if success {
            format!("{} logged in on {}@{}", user, pam_user, conf.hostname)
        } else {
            format!("{} tried to log in on {}@{}", user, pam_user, conf.hostname)
        };
        self.post_message(&text, None)?;
        Ok(())
    }

    fn post_ebpf_alerts(&self, conf: &Config, alerts: &[EbpfAlert]) -> Result<()> {
        let _lock = acquire_notify_lock(Path::new(NOTIFY_LOCK_FILE));
        let state_path = Path::new(THREAD_STATE_FILE);
        let now_secs = unix_now_secs();
        dispatch_ebpf_alerts_with_state(
            &conf.hostname,
            alerts,
            state_path,
            now_secs,
            |text, thread_ts| self.post_message(text, thread_ts),
        )
    }
}

fn dispatch_ebpf_alerts_with_state<F>(
    hostname: &str,
    alerts: &[EbpfAlert],
    state_path: &Path,
    now_secs: u64,
    mut post: F,
) -> Result<()>
where
    F: FnMut(&str, Option<&str>) -> Result<String>,
{
    let mut state = load_thread_state(state_path, now_secs);
    let initial_len = state.len();
    let mut state_dirty = false;
    let mut session_entries: HashMap<u32, Vec<(&str, &str)>> = HashMap::new();
    let mut exited_pids: Vec<u32> = Vec::new();

    for ev in alerts {
        match ev.kind {
            EbpfAlertKind::PrivExec => {
                let parent = format!("{} ran {} on {}", ev.auid_user, ev.bin, hostname);
                let ts = post(&parent, None)?;
                if !ts.is_empty() {
                    let detail = format!("Command: {}", ev.cmdline);
                    let _ = post(&detail, Some(&ts));
                }
                state.insert(
                    ev.pid,
                    ThreadEntry {
                        thread_ts: ts,
                        parent_cmd: ev.cmdline.clone(),
                        created_at: now_secs,
                    },
                );
                state_dirty = true;
            }
            EbpfAlertKind::SessionExec => {
                session_entries
                    .entry(ev.root_pid)
                    .or_default()
                    .push((ev.cmdline.as_str(), ev.euid_user.as_str()));
            }
            EbpfAlertKind::PrivFail => {
                let msg = format!(
                    "{} failed {} on {} (pid={}, exit={})",
                    ev.auid_user, ev.comm, hostname, ev.pid, ev.exit_code
                );
                let thread_ref = state
                    .get(&ev.root_pid)
                    .map(|e| e.thread_ts.as_str())
                    .filter(|s| !s.is_empty());
                let _ = post(&msg, thread_ref);
                exited_pids.push(ev.pid);
            }
            EbpfAlertKind::PrivExit => {
                exited_pids.push(ev.pid);
            }
        }
    }

    // batch SESSION_EXEC lines per root_pid before cleaning up exited sessions
    const MAX_SUMMARY_LINES: usize = 15;
    for (root_pid, entries) in session_entries {
        let entry = state.get(&root_pid);
        if entries.len() == 1 {
            if let Some(e) = entry {
                if is_redundant_single_exec(&e.parent_cmd, entries[0].0) {
                    continue;
                }
            }
        }

        let total = entries.len();
        let mut body = entries
            .iter()
            .take(MAX_SUMMARY_LINES)
            .map(|(cmd, euid)| format!("• {} ({})", cmd, euid))
            .collect::<Vec<_>>()
            .join("\n");
        if total > MAX_SUMMARY_LINES {
            body.push_str(&format!("\n... and {} more", total - MAX_SUMMARY_LINES));
        }
        let text = format!(
            "Session commands (pid={}) on {}:\n{}",
            root_pid, hostname, body
        );
        let thread_ref = entry
            .map(|e| e.thread_ts.as_str())
            .filter(|s| !s.is_empty());
        let _ = post(&text, thread_ref);
    }

    for pid in exited_pids {
        if state.remove(&pid).is_some() {
            state_dirty = true;
        }
    }

    if state_dirty || (initial_len != state.len()) {
        if let Err(e) = save_thread_state(state_path, &state) {
            info!(target: LogTarget::WATCHDOG.as_str(), "Failed to persist eBPF thread state: {}", e);
        }
    }

    Ok(())
}

fn is_redundant_single_exec(parent_cmdline: &str, child_cmdline: &str) -> bool {
    let parent = parent_cmdline.trim();
    let child = child_cmdline.trim();
    if child.is_empty() {
        return false;
    }
    let parent_rest = parent
        .split_once(char::is_whitespace)
        .map(|(_, rest)| rest.trim())
        .unwrap_or("");
    parent_rest == child || parent == child
}

#[cfg(test)]
mod tests {
    use super::is_redundant_single_exec;

    #[test]
    fn dedupes_matching_one_shot_exec() {
        assert!(is_redundant_single_exec("sudo ls /root/", "ls /root/"));
        assert!(is_redundant_single_exec("sudo whoami", "whoami"));
        assert!(!is_redundant_single_exec("sudo -i", "-bash"));
        assert!(!is_redundant_single_exec("su -", "-bash"));
        assert!(!is_redundant_single_exec("sudo -u alice whoami", "whoami"));
        assert!(!is_redundant_single_exec("sudo ls", ""));
    }
}

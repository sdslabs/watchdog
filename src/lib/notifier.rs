extern crate reqwest;
extern crate serde_json;

use crate::config::Config;
use crate::errors::*;
use crate::logger::LogTarget;
use log::info;
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE};
use reqwest::Client;
use serde_json::json;
use std::collections::HashMap;

/// eBPF event kind
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EbpfAlertKind {
    PrivExec,
    SessionExec,
    PrivFail,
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
        let mut session_threads: HashMap<u32, String> = HashMap::new();
        let mut parent_cmds: HashMap<u32, String> = HashMap::new();
        let mut session_entries: HashMap<u32, Vec<(&str, &str)>> = HashMap::new();

        for ev in alerts {
            match ev.kind {
                EbpfAlertKind::PrivExec => {
                    parent_cmds.insert(ev.pid, ev.cmdline.clone());
                    let parent = format!("{} ran {} on {}", ev.auid_user, ev.bin, conf.hostname);
                    let ts = self.post_message(&parent, None)?;
                    if !ts.is_empty() {
                        let detail = format!("Command: {}", ev.cmdline);
                        let _ = self.post_message(&detail, Some(&ts));
                        session_threads.insert(ev.pid, ts);
                    }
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
                        ev.auid_user, ev.comm, conf.hostname, ev.pid, ev.exit_code
                    );
                    let thread_ref = session_threads.get(&ev.root_pid).map(|s| s.as_str());
                    let _ = self.post_message(&msg, thread_ref);
                }
            }
        }

        // batch SESSION_EXEC lines per root_pid
        const MAX_SUMMARY_LINES: usize = 15;
        for (root_pid, entries) in session_entries {
            if entries.len() == 1 {
                if let Some(parent_cmd) = parent_cmds.get(&root_pid) {
                    if is_redundant_single_exec(parent_cmd, entries[0].0) {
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
                root_pid, conf.hostname, body
            );
            let thread_ref = session_threads.get(&root_pid).map(|s| s.as_str());
            let _ = self.post_message(&text, thread_ref);
        }

        Ok(())
    }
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

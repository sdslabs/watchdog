use std::ffi::CStr;
use std::path::Path;

use crate::config::read_config;
use crate::notifier::{EbpfAlert, EbpfAlertKind};
use crate::utils::parse_offset;

const MAX_FILENAME_LEN: usize = 128;
const MAX_ARG_LEN: usize = 128;
const MAX_ARGS: usize = 12;
const TASK_COMM_LEN: usize = 16;

const EVENT_EXEC: u32 = 1;
const EVENT_EXIT: u32 = 2;
const UNSET_UID: u32 = u32::MAX;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct WatchdogEvent {
    timestamp_ns: u64,
    event_type: u32,
    pid: u32,
    ppid: u32,
    root_pid: u32,
    uid: u32,
    euid: u32,
    auid: u32,
    exit_code: i32,
    is_sudo_or_su: u8,
    in_session: u8,
    spawned_child: u8,
    argc: u8,
    comm: [u8; TASK_COMM_LEN],
    filename: [u8; MAX_FILENAME_LEN],
    args: [[u8; MAX_ARG_LEN]; MAX_ARGS],
}

const _: () = assert!(std::mem::size_of::<WatchdogEvent>() == 1728);

pub fn read_event(data: &[u8]) -> Option<WatchdogEvent> {
    if data.len() < std::mem::size_of::<WatchdogEvent>() {
        return None;
    }
    let evt = unsafe { std::ptr::read_unaligned(data.as_ptr() as *const WatchdogEvent) };
    Some(evt)
}

fn resolve_uid(uid: u32) -> String {
    if uid == UNSET_UID {
        return "unset".to_string();
    }
    let mut buf = vec![0u8; 4096];
    let mut pwd: libc::passwd = unsafe { std::mem::zeroed() };
    let mut result: *mut libc::passwd = std::ptr::null_mut();
    let rc = unsafe {
        libc::getpwuid_r(
            uid,
            &mut pwd,
            buf.as_mut_ptr() as *mut libc::c_char,
            buf.len(),
            &mut result,
        )
    };
    if rc == 0 && !result.is_null() && !pwd.pw_name.is_null() {
        return unsafe { CStr::from_ptr(pwd.pw_name) }
            .to_string_lossy()
            .into_owned();
    }
    uid.to_string()
}

fn decode_cstr(bytes: &[u8]) -> String {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[..end]).into_owned()
}

fn configured_offset() -> Option<chrono::FixedOffset> {
    lazy_static::lazy_static! {
        static ref OFFSET: Option<chrono::FixedOffset> = read_config()
            .ok()
            .and_then(|cfg| parse_offset(&cfg.logging.offset).ok());
    }
    *OFFSET
}

fn timestamp_now() -> String {
    match configured_offset() {
        Some(offset) => chrono::Utc::now()
            .with_timezone(&offset)
            .format("%Y-%m-%d %H:%M:%S")
            .to_string(),
        None => chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string(),
    }
}

pub fn format_event(evt: &WatchdogEvent) -> (String, Option<EbpfAlert>) {
    let ts = timestamp_now();
    let uid_user = resolve_uid(evt.uid);
    let euid_user = resolve_uid(evt.euid);
    let auid_user = resolve_uid(evt.auid);
    let comm = decode_cstr(&evt.comm);
    let filename = decode_cstr(&evt.filename);

    let argc = (evt.argc as usize).min(MAX_ARGS);
    let mut args = Vec::with_capacity(argc);
    for arg in evt.args.iter().take(argc) {
        let a = decode_cstr(arg);
        if !a.is_empty() {
            args.push(a);
        }
    }
    let cmdline = if args.is_empty() {
        filename.clone()
    } else {
        args.join(" ")
    };

    if evt.event_type == EVENT_EXEC {
        let bin = Path::new(&filename)
            .file_name()
            .and_then(|s| s.to_str())
            .filter(|s| !s.is_empty())
            .unwrap_or(&comm)
            .to_string();
        let (tag, kind) = if evt.is_sudo_or_su == 1 {
            ("PRIV_EXEC".to_string(), EbpfAlertKind::PrivExec)
        } else {
            (
                format!("SESSION_EXEC root_pid={}", evt.root_pid),
                EbpfAlertKind::SessionExec,
            )
        };
        let line = format!(
            "{} [INFO] [ebpf] [{}] auid={}({}) uid={}({}) euid={}({}) pid={} ppid={} bin={} cmd={}",
            ts,
            tag,
            auid_user,
            evt.auid,
            uid_user,
            evt.uid,
            euid_user,
            evt.euid,
            evt.pid,
            evt.ppid,
            filename,
            cmdline
        );
        let alert = EbpfAlert {
            kind,
            auid_user,
            uid_user,
            euid_user,
            pid: evt.pid,
            root_pid: evt.root_pid,
            exit_code: 0,
            bin,
            filename,
            cmdline,
            comm,
        };
        (line, Some(alert))
    } else if evt.event_type == EVENT_EXIT {
        if evt.exit_code != 0 && evt.spawned_child == 0 {
            let line = format!(
                "{} [WARN] [ebpf] [AUTH_FAILED_OR_DENIED exit={}] auid={}({}) uid={}({}) pid={} comm={} spawned_child={}",
                ts, evt.exit_code, auid_user, evt.auid, uid_user, evt.uid, evt.pid, comm,
                evt.spawned_child
            );
            let alert = EbpfAlert {
                kind: EbpfAlertKind::PrivFail,
                auid_user,
                uid_user,
                euid_user,
                pid: evt.pid,
                root_pid: evt.root_pid,
                exit_code: evt.exit_code,
                bin: comm.clone(),
                filename,
                cmdline,
                comm,
            };
            (line, Some(alert))
        } else {
            let line = format!(
                "{} [INFO] [ebpf] [PRIV_EXIT exit={}] auid={}({}) uid={}({}) pid={} comm={} spawned_child={}",
                ts,
                evt.exit_code,
                auid_user,
                evt.auid,
                uid_user,
                evt.uid,
                evt.pid,
                comm,
                evt.spawned_child
            );
            let alert = EbpfAlert {
                kind: EbpfAlertKind::PrivExit,
                auid_user,
                uid_user,
                euid_user,
                pid: evt.pid,
                root_pid: evt.root_pid,
                exit_code: evt.exit_code,
                bin: comm.clone(),
                filename,
                cmdline,
                comm,
            };
            (line, Some(alert))
        }
    } else {
        (
            format!(
                "{} [WARN] [ebpf] [UNKNOWN type={}] pid={}",
                ts, evt.event_type, evt.pid
            ),
            None,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base_event() -> WatchdogEvent {
        WatchdogEvent {
            timestamp_ns: 0,
            event_type: EVENT_EXEC,
            pid: 1234,
            ppid: 1000,
            root_pid: 1234,
            uid: UNSET_UID,
            euid: 0,
            auid: UNSET_UID,
            exit_code: 0,
            is_sudo_or_su: 1,
            in_session: 0,
            spawned_child: 0,
            argc: 0,
            comm: [0; TASK_COMM_LEN],
            filename: [0; MAX_FILENAME_LEN],
            args: [[0; MAX_ARG_LEN]; MAX_ARGS],
        }
    }

    #[test]
    fn watchdog_event_layout_matches_c() {
        assert_eq!(std::mem::size_of::<WatchdogEvent>(), 1728);
        assert_eq!(std::mem::align_of::<WatchdogEvent>(), 8);
    }

    #[test]
    fn decode_cstr_stops_at_nul() {
        assert_eq!(decode_cstr(b"sudo\0garbage"), "sudo");
        assert_eq!(decode_cstr(b"bash"), "bash");
    }

    #[test]
    fn format_priv_exec_and_fail_events() {
        let mut exec = base_event();
        exec.comm[..4].copy_from_slice(b"bash");
        exec.filename[..13].copy_from_slice(b"/usr/bin/sudo");
        exec.argc = 2;
        exec.args[0][..4].copy_from_slice(b"sudo");
        exec.args[1][..2].copy_from_slice(b"-i");

        let (line, alert) = format_event(&exec);
        let alert = alert.expect("PrivExec should emit alert");
        assert_eq!(alert.kind, EbpfAlertKind::PrivExec);
        assert!(!line.starts_with('['));
        assert!(line.contains(" [INFO] [ebpf] [PRIV_EXEC]"));
        assert!(line.contains("bin=/usr/bin/sudo"));
        assert!(line.contains("cmd=sudo -i"));

        let mut fail = base_event();
        fail.event_type = EVENT_EXIT;
        fail.exit_code = 1;
        fail.spawned_child = 0;
        fail.comm[..2].copy_from_slice(b"su");

        let (fail_line, fail_alert) = format_event(&fail);
        let fail_alert = fail_alert.expect("PrivFail should emit alert");
        assert_eq!(fail_alert.kind, EbpfAlertKind::PrivFail);
        assert!(!fail_line.starts_with('['));
        assert!(fail_line.contains(" [WARN] [ebpf] [AUTH_FAILED_OR_DENIED exit=1]"));
    }
}

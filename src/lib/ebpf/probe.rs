use std::convert::{TryFrom, TryInto};
use std::fs::{self, File, OpenOptions};
use std::os::unix::io::AsRawFd;
use std::path::Path;

use crate::errors::*;
use aya::maps::{Map, MapData, RingBuf};
use aya::programs::links::FdLink;
use aya::programs::TracePoint;
use aya::{include_bytes_aligned, Ebpf};

pub const PIN_DIR: &str = "/sys/fs/bpf/watchdog";
const LOCK_FILE: &str = "/run/watchdog-ebpf.lock";

const EMBEDDED_BPF: &[u8] =
    include_bytes_aligned!(concat!(env!("OUT_DIR"), "/watchdog_ebpf.bpf.o"));

const PROGS: &[(&str, &str, &str, &str)] = &[
    (
        "handle_execve",
        "syscalls",
        "sys_enter_execve",
        "link_execve",
    ),
    (
        "handle_execveat",
        "syscalls",
        "sys_enter_execveat",
        "link_execveat",
    ),
    ("handle_fork", "sched", "sched_process_fork", "link_fork"),
    ("handle_exit", "sched", "sched_process_exit", "link_exit"),
];

const MAPS: &[&str] = &["events", "tracked_sessions"];

pub fn load_and_pin(force: bool) -> Result<bool> {
    let dir = Path::new(PIN_DIR);
    if dir.exists() {
        if force {
            fs::remove_dir_all(dir)?;
        } else if fs::read_dir(dir)?.next().is_some() {
            return Ok(false);
        }
    }
    fs::create_dir_all(dir)?;

    let mut ebpf =
        Ebpf::load(EMBEDDED_BPF).map_err(|e| format!("load embedded eBPF object: {}", e))?;

    for &(prog_name, category, name, link_pin) in PROGS {
        let prog: &mut TracePoint = ebpf
            .program_mut(prog_name)
            .ok_or_else(|| format!("missing program: {}", prog_name))?
            .try_into()
            .map_err(|e| format!("{}: {:?}", prog_name, e))?;
        prog.load()
            .map_err(|e| format!("load {}: {}", prog_name, e))?;
        let link_id = prog
            .attach(category, name)
            .map_err(|e| format!("attach {}/{}: {}", category, name, e))?;
        let link = prog
            .take_link(link_id)
            .map_err(|e| format!("take_link {}: {}", prog_name, e))?;
        let fd_link: FdLink = link
            .try_into()
            .map_err(|e| format!("pin {} (needs Linux >= 5.15): {:?}", prog_name, e))?;
        fd_link
            .pin(dir.join(link_pin))
            .map_err(|e| format!("pin {}: {}", link_pin, e))?;
    }

    for &map_name in MAPS {
        let map = ebpf
            .map(map_name)
            .ok_or_else(|| format!("missing map: {}", map_name))?;
        map.pin(dir.join(map_name))
            .map_err(|e| format!("pin {}: {}", map_name, e))?;
    }

    Ok(true)
}

pub fn is_pinned() -> bool {
    Path::new(PIN_DIR).join("events").exists()
}

pub fn acquire_drain_lock() -> Result<File> {
    if let Some(parent) = Path::new(LOCK_FILE).parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    let lock_fh = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(LOCK_FILE)?;
    unsafe {
        libc::flock(lock_fh.as_raw_fd(), libc::LOCK_EX);
    }
    Ok(lock_fh)
}

pub fn open_pinned_ringbuf() -> Result<Option<RingBuf<MapData>>> {
    let events_pin = Path::new(PIN_DIR).join("events");
    if !events_pin.exists() {
        return Ok(None);
    }
    let map_data = MapData::from_pin(&events_pin)
        .map_err(|e| format!("open {}: {}", events_pin.display(), e))?;
    let ring =
        RingBuf::try_from(Map::RingBuf(map_data)).map_err(|e| format!("open ringbuf: {}", e))?;
    Ok(Some(ring))
}

pub fn list_pins() -> Result<Vec<String>> {
    let dir = Path::new(PIN_DIR);
    if !dir.exists() {
        return Err(format!("not pinned: {}", PIN_DIR).into());
    }
    let mut entries: Vec<String> = fs::read_dir(dir)?
        .filter_map(|e| e.ok().map(|x| x.file_name().to_string_lossy().into_owned()))
        .collect();
    entries.sort();
    Ok(entries)
}

pub fn remove_pins() -> Result<bool> {
    let dir = Path::new(PIN_DIR);
    if !dir.exists() {
        return Ok(false);
    }
    fs::remove_dir_all(dir)?;
    Ok(true)
}

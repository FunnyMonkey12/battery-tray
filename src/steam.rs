//! Steam Controller (2026) battery while Steam is running.
//!
//! As soon as someone opens the controller's hidraw node, the hid-steam driver
//! removes its own gamepad and battery. So nodes are only opened if Steam has
//! them open anyway; otherwise the battery comes from the kernel via UPower.
//! Report layout from SDL (steam/controller_structs.h, TritonBatteryStatus_t):
//!   43 <charge state> <percent> ...   sent about every 3.5 s

use crate::{Battery, Reading, hidraw};
use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Read};
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;
use std::time::{Duration, Instant};

pub const NAME: &str = "Steam Controller";

// Cable and Puck
const HID_IDS: [&str; 2] = ["0003:000028DE:00001302", "0003:000028DE:00001304"];

const REPORT_BATTERY: u8 = 0x43;
const CHARGE_STATE_CHARGING: u8 = 2;

// A connected controller sends input reports all the time (~260/s), an empty
// slot of the Puck sends nothing
const PRESENCE_TIMEOUT: Duration = Duration::from_millis(300);
const BATTERY_TIMEOUT: Duration = Duration::from_secs(5);

/// Last battery report per node.
#[derive(Default)]
pub struct Cache(HashMap<PathBuf, (Battery, Instant)>);

/// Everything the Steam client has open.
fn opened_by_steam() -> HashSet<PathBuf> {
    let Ok(procs) = fs::read_dir("/proc") else { return HashSet::new() };
    procs
        .flatten()
        .filter(|p| fs::read_to_string(p.path().join("comm")).is_ok_and(|c| c.trim() == "steam"))
        .filter_map(|p| fs::read_dir(p.path().join("fd")).ok())
        .flat_map(|fds| fds.flatten())
        .filter_map(|fd| fs::read_link(fd.path()).ok())
        .collect()
}

fn parse(report: &[u8]) -> Option<Battery> {
    match report {
        [REPORT_BATTERY, state, percent, ..] if *percent <= 100 => {
            Some(Battery { percent: *percent, charging: *state == CHARGE_STATE_CHARGING })
        }
        _ => None,
    }
}

/// Whether a Puck or a controller on the cable is there, also if it is off.
pub fn connected() -> bool {
    hidraw::find(&HID_IDS).is_ok_and(|paths| !paths.is_empty())
}

/// Nodes of all controller slots, if Steam has them open.
pub fn nodes() -> Result<Vec<PathBuf>, String> {
    let mut paths = hidraw::find(&HID_IDS)?;
    if !paths.is_empty() {
        let opened = opened_by_steam();
        paths.retain(|p| opened.contains(p));
    }
    Ok(paths)
}

/// Reuses battery reports up to `max_age` old; waiting for a new one takes seconds.
pub fn read(cache: &mut Cache, max_age: Duration) -> Result<Vec<Reading>, String> {
    let paths = nodes()?;
    cache.0.retain(|p, _| paths.contains(p));

    let mut nodes: Vec<(PathBuf, File)> = Vec::new();
    for path in paths {
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_CLOEXEC | libc::O_NONBLOCK)
            .open(&path)
            .map_err(|e| format!("{}: {e}", path.display()))?;
        nodes.push((path, file));
    }

    let started = Instant::now();
    let mut active: HashSet<PathBuf> = HashSet::new();
    while !nodes.is_empty() {
        let waiting = active.iter().any(|p| cache.0.get(p).is_none_or(|(_, at)| started.saturating_duration_since(*at) > max_age));
        let limit = if waiting { BATTERY_TIMEOUT } else { PRESENCE_TIMEOUT };
        let remaining = limit.saturating_sub(started.elapsed());
        if remaining.is_zero() {
            break;
        }
        let mut fds: Vec<libc::pollfd> = nodes
            .iter()
            .map(|(_, f)| libc::pollfd { fd: f.as_raw_fd(), events: libc::POLLIN, revents: 0 })
            .collect();
        // SAFETY: fds is a valid array of fds.len() pollfds
        let n = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as _, remaining.as_millis().max(1) as i32) };
        if n < 0 {
            let err = std::io::Error::last_os_error();
            if err.kind() == ErrorKind::Interrupted {
                continue;
            }
            return Err(format!("poll: {err}"));
        }
        let mut ready = fds.iter().map(|p| p.revents != 0);
        nodes.retain_mut(|(path, file)| {
            if !ready.next().unwrap_or(false) {
                return true;
            }
            let mut report = [0u8; 64];
            match file.read(&mut report) {
                Ok(n) if n > 0 => {
                    active.insert(path.clone());
                    if let Some(battery) = parse(&report[..n]) {
                        cache.0.insert(path.clone(), (battery, Instant::now()));
                    }
                    true
                }
                Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) => true,
                // Unplugged
                _ => {
                    active.remove(path);
                    false
                }
            }
        });
    }

    Ok(nodes
        .into_iter()
        .map(|(path, _)| Reading {
            id: path.to_string_lossy().into_owned(),
            name: NAME.into(),
            battery: active.contains(&path).then(|| cache.0.get(&path).map(|(b, _)| *b)).flatten(),
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn battery_report() {
        // Captured from a docked, full controller
        let full = [0x43, 0x04, 0x64, 0x59, 0x10, 0xa4, 0x10, 0x74, 0x13, 0, 0, 0x85, 0, 0x5f, 0x62];
        assert_eq!(parse(&full), Some(Battery { percent: 100, charging: false }));
        assert_eq!(parse(&[0x43, 2, 50]), Some(Battery { percent: 50, charging: true }));
        assert_eq!(parse(&[0x43, 1, 200]), None);
        assert_eq!(parse(&[0x42, 2, 50]), None);
    }
}

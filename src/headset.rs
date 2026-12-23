//! BlackShark V2 Pro battery over its 2.4 GHz dongle (1532:0555, hidraw).
//!
//! Protocol from OpenRazer PR #2862 (razerblackshark_driver.c), which was
//! decoded from Razer Synapse captures of this dongle. 64-byte reports, ID 0x02:
//!   remote mode: 02 80 07 00 00 50 41 0e 00 02 e1 <on>
//!   query:       02 80 08 00 00 50 41 08 00 03 <cmd> 00 00
//!   reply:       [12] = cmd, [13] = 0x01 (ack), [14] = length, [15..] = data
//! Synapse wraps every query in remote mode on/off. The first frame into an
//! idle link only wakes it, so a throwaway "remote on" goes first.

use crate::{Battery, Reading, hidraw};
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::thread::sleep;
use std::time::{Duration, Instant};

const HID_ID: &str = "0003:00001532:00000555";

const REPORT_SIZE: usize = 64;
const REPORT_ID: u8 = 0x02;
const CMD_BATTERY: u8 = 0x21; // 0..=100
const CMD_CHARGING: u8 = 0x2a; // 0 = on battery, nonzero = on cable

const REMOTE_SETTLE: Duration = Duration::from_millis(35);
// A live headset answers in ~10 ms; stay below the link's ~0.3 s doze time
const REPLY_TIMEOUT: Duration = Duration::from_millis(150);
const ATTEMPTS: usize = 3;

struct Dongle {
    file: File,
}

impl Dongle {
    fn open(path: &Path) -> Result<Self, String> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_CLOEXEC)
            .open(path)
            .map_err(|e| format!("{}: {e}", path.display()))?;
        // Two processes talking to the dongle at once break each other's
        // sequence; the lock is released when the file is closed.
        // SAFETY: valid open fd
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) } != 0 {
            return Err(format!("Sperre: {}", std::io::Error::last_os_error()));
        }
        Ok(Self { file })
    }

    fn send(&mut self, frame: &[u8; REPORT_SIZE]) -> Result<(), String> {
        self.file.write_all(frame).map_err(|e| format!("Schreiben: {e}"))
    }

    fn set_remote(&mut self, on: bool) -> Result<(), String> {
        let mut f = [0u8; REPORT_SIZE];
        f[..12].copy_from_slice(&[REPORT_ID, 0x80, 0x07, 0, 0, 0x50, 0x41, 0x0e, 0, 0x02, 0xe1, on as u8]);
        self.send(&f)?;
        sleep(REMOTE_SETTLE);
        Ok(())
    }

    /// One attempt; `None` on timeout.
    fn query_once(&mut self, cmd: u8) -> Result<Option<u8>, String> {
        let mut f = [0u8; REPORT_SIZE];
        f[..11].copy_from_slice(&[REPORT_ID, 0x80, 0x08, 0, 0, 0x50, 0x41, 0x08, 0, 0x03, cmd]);
        self.send(&f)?;

        let deadline = Instant::now() + REPLY_TIMEOUT;
        let mut r = [0u8; REPORT_SIZE];
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Ok(None);
            }
            let n = self.read_timeout(&mut r, remaining)?;
            if n > 15 && r[0] == REPORT_ID && r[12] == cmd && r[13] == 0x01 && r[14] >= 1 {
                return Ok(Some(r[15]));
            }
        }
    }

    /// Re-asserts remote mode before each attempt, like Synapse does.
    fn query(&mut self, cmd: u8) -> Result<Option<u8>, String> {
        for _ in 0..ATTEMPTS {
            self.set_remote(true)?;
            if let Some(v) = self.query_once(cmd)? {
                return Ok(Some(v));
            }
        }
        Ok(None)
    }

    /// Returns 0 on timeout.
    fn read_timeout(&mut self, buf: &mut [u8], timeout: Duration) -> Result<usize, String> {
        let mut pfd = libc::pollfd { fd: self.file.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        let ms = timeout.as_millis().clamp(1, i32::MAX as u128) as i32;
        // SAFETY: pfd is a single valid pollfd
        let r = unsafe { libc::poll(&mut pfd, 1, ms) };
        if r < 0 {
            let err = std::io::Error::last_os_error();
            return if err.kind() == std::io::ErrorKind::Interrupted { Ok(0) } else { Err(format!("poll: {err}")) };
        }
        if r == 0 {
            return Ok(0);
        }
        if pfd.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
            return Err("Dongle getrennt".into());
        }
        // SAFETY: buf is valid for buf.len() bytes
        let n = unsafe { libc::read(self.file.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len()) };
        if n < 0 {
            return Err(format!("Lesen: {}", std::io::Error::last_os_error()));
        }
        Ok(n as usize)
    }
}

pub fn read() -> Result<Vec<Reading>, String> {
    hidraw::find(&[HID_ID])?
        .into_iter()
        .map(|path| {
            Ok(Reading {
                id: path.to_string_lossy().into_owned(),
                name: "Razer BlackShark V2 Pro".into(),
                battery: read_battery(&path)?,
            })
        })
        .collect()
}

/// `None` if the headset does not answer (off or out of range).
fn read_battery(path: &Path) -> Result<Option<Battery>, String> {
    let mut d = Dongle::open(path)?;
    d.set_remote(true)?; // wake an idle link; this frame may be dropped

    let result = (|| -> Result<Option<Battery>, String> {
        let Some(percent) = d.query(CMD_BATTERY)? else {
            return Ok(None);
        };
        let charging = d.query(CMD_CHARGING)?.is_some_and(|s| s != 0);
        Ok(Some(Battery { percent: percent.min(100), charging }))
    })();

    // Always hand control back to the dongle
    let restored = d.set_remote(false);
    let reading = result?;
    restored?;
    Ok(reading)
}

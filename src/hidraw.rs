//! Finding hidraw nodes by their HID ID (`bus:vendor:product` as in uevent)
//! and exchanging feature reports with them.

use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

pub fn find(hid_ids: &[&str]) -> Result<Vec<PathBuf>, String> {
    let entries = match fs::read_dir("/sys/class/hidraw") {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(format!("/sys/class/hidraw: {e}")),
    };
    Ok(entries
        .flatten()
        .filter(|e| {
            let uevent = fs::read_to_string(e.path().join("device/uevent")).unwrap_or_default();
            uevent
                .lines()
                .filter_map(|l| l.strip_prefix("HID_ID="))
                .any(|id| hid_ids.iter().any(|want| want.eq_ignore_ascii_case(id)))
        })
        .map(|e| PathBuf::from("/dev").join(e.file_name()))
        .collect())
}

pub fn open(path: &Path) -> io::Result<File> {
    OpenOptions::new().read(true).write(true).custom_flags(libc::O_CLOEXEC).open(path)
}

/// HIDIOCSFEATURE; the first byte is the report number.
pub fn set_feature(file: &File, report: &mut [u8]) -> io::Result<()> {
    feature(file, 0x06, report)
}

/// HIDIOCGFEATURE; the first byte is the report number.
pub fn get_feature(file: &File, report: &mut [u8]) -> io::Result<()> {
    feature(file, 0x07, report)
}

fn feature(file: &File, number: u32, report: &mut [u8]) -> io::Result<()> {
    let request = (3u32 << 30) | ((report.len() as u32) << 16) | (u32::from(b'H') << 8) | number;
    // SAFETY: valid fd; the kernel uses report.len() bytes, as encoded in the request
    if unsafe { libc::ioctl(file.as_raw_fd(), request as _, report.as_mut_ptr()) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

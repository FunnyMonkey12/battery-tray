//! Batteries of all devices bound to the OpenRazer kernel drivers (sysfs).

use crate::text::tr;
use crate::{Battery, Reading};
use std::fs;
use std::path::Path;
use std::sync::{Mutex, MutexGuard, PoisonError};

/// Held while a request and its answer are on the way. The driver only locks
/// against itself, not against commands from led_mouse.rs.
static CHANNEL: Mutex<()> = Mutex::new(());
static NEXT: Mutex<()> = Mutex::new(());

/// Waits for the channel. Whoever waits holds `NEXT`, so a loop that sends all
/// the time cannot take the channel again before them.
pub fn channel() -> MutexGuard<'static, ()> {
    let _next = NEXT.lock().unwrap_or_else(PoisonError::into_inner);
    CHANNEL.lock().unwrap_or_else(PoisonError::into_inner)
}

const DRIVER_DIRS: [&str; 4] = [
    "/sys/bus/hid/drivers/razermouse",
    "/sys/bus/hid/drivers/razerkbd",
    "/sys/bus/hid/drivers/razerkraken",
    "/sys/bus/hid/drivers/razeraccessory",
];

pub fn read() -> Result<Vec<Reading>, String> {
    let mut readings = Vec::new();
    for entry in DRIVER_DIRS.iter().filter_map(|d| fs::read_dir(d).ok()).flatten().flatten() {
        let dir = entry.path();
        // A driver binds several interfaces per device; only one has `charge_level`
        if !dir.join("charge_level").is_file() {
            continue;
        }
        let kind = fs::read_to_string(dir.join("device_type")).unwrap_or_default();
        let name = kind.trim().trim_end_matches(" (Wireless)").trim_end_matches(" (Wired)");
        readings.push(Reading {
            id: dir.to_string_lossy().into_owned(),
            name: if name.is_empty() { tr("Razer-Gerät", "Razer device").into() } else { name.into() },
            battery: read_battery(&dir)?,
        });
    }
    Ok(readings)
}

/// `None` if the device does not answer (asleep, off or link not up yet).
fn read_battery(dir: &Path) -> Result<Option<Battery>, String> {
    let _lock = channel();
    let raw = fs::read_to_string(dir.join("charge_level")).map_err(|e| e.to_string())?;
    let level: u32 = raw.trim().parse().map_err(|_| format!("invalid value {raw:?}"))?;
    if level > 255 {
        return Err(format!("invalid value {level}"));
    }
    // The driver reports 0 when the wireless link times out (e.g. right after
    // boot); a device that is really at 0 % cannot answer either
    if level == 0 {
        return Ok(None);
    }
    // Missing or unreadable status just means "not charging"
    let charging = fs::read_to_string(dir.join("charge_status"))
        .map(|s| s.trim() == "1")
        .unwrap_or(false);
    // charge_level is 0..=255
    Ok(Some(Battery { percent: ((level * 100 + 127) / 255) as u8, charging }))
}

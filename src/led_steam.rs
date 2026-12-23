//! LED of the Steam Controller (2026).
//!
//! Commands read from Valve's firmware 6B19C043, they are not documented:
//!   feature report 01, C5 04 <r g b w>    LED color, each 0..=100 (percent)
//!   feature report 01, 87 03 25 <u16 on>  show that color instead of the status
//! Both only live in the controller's RAM, so they are sent again regularly.
//! Only done while Steam has the controller open, see steam.rs.

use crate::led::{Light, REFRESH_INTERVAL};
use crate::{hidraw, steam};
use std::fs::File;
use std::path::PathBuf;
use std::time::Duration;

const SET_COLOR: u8 = 0xc5;
const SET_SETTINGS: u8 = 0x87;
const SETTING_LED_OVERRIDE: u8 = 37;

// The firmware looks at the color every 100 ms; sending twice as often keeps
// its steps even
const FRAME_INTERVAL: Duration = Duration::from_millis(50);

struct Pad {
    path: PathBuf,
    file: File,
}

impl Pad {
    fn open(path: PathBuf) -> std::io::Result<Self> {
        let file = hidraw::open(&path)?;
        Ok(Self { path, file })
    }

    fn send(&self, command: u8, payload: &[u8]) -> std::io::Result<()> {
        let mut report = [0u8; 64];
        report[..3].copy_from_slice(&[0x01, command, payload.len() as u8]);
        report[3..3 + payload.len()].copy_from_slice(payload);
        hidraw::set_feature(&self.file, &mut report)
    }

    fn set_color(&self, [r, g, b]: [u8; 3]) -> std::io::Result<()> {
        self.send(SET_COLOR, &[r, g, b, 0])
    }

    fn set_override(&self, on: bool) -> std::io::Result<()> {
        self.send(SET_SETTINGS, &[SETTING_LED_OVERRIDE, on.into(), 0])
    }
}

/// All connected controllers.
#[derive(Default)]
pub struct Pads(Vec<Pad>);

/// Gives the LEDs back to the firmware. Fails if the controller is off, which
/// has the same effect.
fn release(pads: Vec<Pad>) {
    for pad in pads {
        let _ = pad.set_override(false);
    }
}

impl Light for Pads {
    fn refresh(&mut self, color: [u8; 3]) -> Result<(), String> {
        let paths = steam::nodes()?;
        // Steam is closed or the Puck unplugged: let go, or the kernel gamepad stays away
        let (gone, kept) = self.0.drain(..).partition(|p| !paths.contains(&p.path));
        release(gone);
        self.0 = kept;

        let mut error = None;
        for path in paths {
            if self.0.iter().any(|p| p.path == path) {
                continue;
            }
            match Pad::open(path.clone()) {
                Ok(pad) => self.0.push(pad),
                Err(e) => error = Some(format!("{}: {e}", path.display())),
            }
        }
        // Color first, so no old one flashes up. Slots without a controller fail
        // here and are tried again next time.
        self.0.retain(|p| p.set_color(color).and_then(|()| p.set_override(true)).is_ok());
        error.map_or(Ok(()), Err)
    }

    fn show(&mut self, color: [u8; 3]) {
        for pad in &self.0 {
            // A lost frame does not matter, the next one or a refresh follows
            let _ = pad.set_color(color);
        }
    }

    fn pause(&self, animated: bool) -> Duration {
        if animated && !self.0.is_empty() { FRAME_INTERVAL } else { REFRESH_INTERVAL }
    }

    fn release(&mut self) {
        release(std::mem::take(&mut self.0));
    }
}

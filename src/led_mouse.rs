//! LED of the Razer Viper V3 Pro, on its cable only.
//!
//! The mouse has no LED command, but a factory test that switches the LED. Read
//! from Razer's firmware 1.14, tried on 1.11; class/command [arguments]:
//!   00/84         read the device mode
//!   00/04 [m 0]   set it: 0 normal, 2 factory test, 3 driver
//!                 (1 is the bootloader and must never be sent)
//!   FE/33 [0 r g b]   00 or FF each: red, green, blue, white or off
//! Nothing is stored in the mouse, and unplugging the cable ends the test mode.
//!
//! Other colors are made by switching between those five about 330 times per
//! second, which is as fast as the mouse takes commands.

use crate::led::{Light, REFRESH_INTERVAL};
use crate::{hidraw, razer};
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::sync::PoisonError;
use std::thread::sleep;
use std::time::{Duration, Instant};

const HID_ID: &str = "0003:00001532:000000C0";

const REPLY_TIMEOUT: Duration = Duration::from_millis(500);
const REPLY_INTERVAL: Duration = Duration::from_micros(500);
const STATUS_BUSY: u8 = 1;
const STATUS_OK: u8 = 2;
// Between two changes of the color
const FRAME_INTERVAL: Duration = Duration::from_millis(50);

/// What the LED can show at one time: r, g, b, white, off.
const STATES: [[u8; 3]; 5] = [[0xff, 0, 0], [0, 0xff, 0], [0, 0, 0xff], [0xff; 3], [0; 3]];
const OFF: usize = 4;
/// A color is a repeating pattern of this many states. More would give finer
/// colors, but rare states then flicker visibly (330 / 6 = 55 per second).
const PATTERN: i32 = 6;

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Normal = 0,
    FactoryTest = 2,
    Driver = 3,
}

/// How often each of `STATES` appears in the pattern for a color in percent.
fn pattern(color: [u8; 3]) -> [i32; 5] {
    let white = color.into_iter().min().unwrap_or(0);
    let [r, g, b] = color.map(|c| i32::from(c - white));
    let mut wanted = [r, g, b, white.into(), 0];
    let lit: i32 = wanted.iter().sum();
    // Only one state at a time: two full channels get half of the time each
    let total = lit.max(100);
    wanted[OFF] = total - lit;

    let mut counts = wanted.map(|w| w * PATTERN / total);
    while counts.iter().sum::<i32>() < PATTERN {
        // The one furthest below its share; the first if there are several
        let missing = |i: &usize| wanted[*i] * PATTERN - counts[*i] * total;
        let next = (0..5).rev().max_by_key(missing).unwrap_or(OFF);
        counts[next] += 1;
    }
    // Dark, but not off
    if lit > 0 && counts[OFF] == PATTERN {
        let main = (0..OFF).rev().max_by_key(|i| wanted[*i]).unwrap_or(OFF);
        counts[main] += 1;
        counts[OFF] -= 1;
    }
    counts
}

fn request(class: u8, command: u8, args: &[u8]) -> [u8; 91] {
    // Report number 0, then the 90 bytes of Razer's protocol
    let mut report = [0u8; 91];
    report[2] = 0x1f;
    report[6..9].copy_from_slice(&[args.len() as u8, class, command]);
    report[9..9 + args.len()].copy_from_slice(args);
    report[89] = report[3..89].iter().fold(0, |sum, b| sum ^ b);
    report
}

struct Link(File);

impl Link {
    fn send(&self, class: u8, command: u8, args: &[u8]) -> std::io::Result<()> {
        // The battery is asked for over the same channel
        let _lock = razer::CHANNEL.lock().unwrap_or_else(PoisonError::into_inner);
        hidraw::set_feature(&self.0, &mut request(class, command, args))
    }

    /// Sends a command and returns the first byte of the answer.
    fn ask(&self, class: u8, command: u8, args: &[u8]) -> Result<u8, String> {
        let _lock = razer::CHANNEL.lock().unwrap_or_else(PoisonError::into_inner);
        hidraw::set_feature(&self.0, &mut request(class, command, args)).map_err(|e| e.to_string())?;
        let started = Instant::now();
        while started.elapsed() < REPLY_TIMEOUT {
            sleep(REPLY_INTERVAL);
            let mut reply = [0u8; 91];
            hidraw::get_feature(&self.0, &mut reply).map_err(|e| e.to_string())?;
            if reply[1] <= STATUS_BUSY || reply[7..9] != [class, command] {
                continue;
            }
            if reply[1] != STATUS_OK {
                return Err(format!("Befehl {class:02x}/{command:02x} abgelehnt (Status {})", reply[1]));
            }
            return Ok(reply[9]);
        }
        Err(format!("keine Antwort auf {class:02x}/{command:02x}"))
    }

    fn mode(&self) -> Result<u8, String> {
        self.ask(0x00, 0x84, &[0, 0])
    }

    fn set_mode(&self, mode: Mode) -> Result<(), String> {
        self.ask(0x00, 0x04, &[mode as u8, 0])?;
        let now = self.mode()?;
        if now == mode as u8 { Ok(()) } else { Err(format!("Modus {now} statt {}", mode as u8)) }
    }
}

struct Active {
    link: Link,
    before: Mode,
}

impl Active {
    fn start(path: &Path, first: usize) -> Result<Self, String> {
        let link = Link(hidraw::open(path).map_err(|e| e.to_string())?);
        let before = if link.mode()? == Mode::Driver as u8 { Mode::Driver } else { Mode::Normal };
        let active = Self { link, before };
        // The only time the answer is checked: other firmware may not know the command
        let [r, g, b] = STATES[first];
        let started = active
            .link
            .set_mode(Mode::FactoryTest)
            .and_then(|()| active.link.ask(0xfe, 0x33, &[0, r, g, b]));
        if let Err(e) = started {
            active.stop();
            return Err(e);
        }
        Ok(active)
    }

    fn stop(self) {
        for _ in 0..3 {
            match self.link.set_mode(self.before) {
                Ok(()) => return,
                Err(e) => eprintln!("Maus-LED zurückgeben: {e}"),
            }
        }
    }
}

/// The interface that takes commands.
fn node() -> Result<Option<PathBuf>, String> {
    Ok(hidraw::find(&[HID_ID])?.into_iter().find(|p| {
        let name = p.file_name().unwrap_or_default().to_string_lossy();
        fs::read_to_string(format!("/sys/class/hidraw/{name}/device/uevent"))
            .is_ok_and(|u| u.lines().any(|l| l.starts_with("HID_PHYS=") && l.ends_with("/input0")))
    }))
}

/// Whether the udev rule is installed.
pub fn accessible() -> bool {
    matches!(node(), Ok(Some(path)) if hidraw::open(&path).is_ok())
}

#[derive(Default)]
pub struct Mouse {
    active: Option<Active>,
    counts: [i32; 5],
    /// How far each state is behind its share
    owed: [i32; 5],
}

impl Mouse {
    fn next_state(&mut self, color: [u8; 3]) -> usize {
        let counts = pattern(color);
        if counts != self.counts {
            self.counts = counts;
            self.owed = [0; 5];
        }
        for (owed, count) in self.owed.iter_mut().zip(counts) {
            *owed += count;
        }
        let next = (0..5).rev().max_by_key(|i| self.owed[*i]).unwrap_or(OFF);
        self.owed[next] -= PATTERN;
        next
    }
}

impl Light for Mouse {
    fn refresh(&mut self, color: [u8; 3]) -> Result<(), String> {
        // E.g. switched off and on again
        if let Some(active) = &self.active
            && active.link.mode() != Ok(Mode::FactoryTest as u8)
        {
            self.active = None;
        }
        if self.active.is_none()
            && let Some(path) = node()?
        {
            let first = self.next_state(color);
            self.active = Some(Active::start(&path, first).map_err(|e| format!("{}: {e}", path.display()))?);
        }
        self.show(color);
        Ok(())
    }

    fn show(&mut self, color: [u8; 3]) {
        let [r, g, b] = STATES[self.next_state(color)];
        // Unplugged; the next refresh looks for it again
        if self.active.as_ref().is_some_and(|a| a.link.send(0xfe, 0x33, &[0, r, g, b]).is_err()) {
            self.active = None;
        }
    }

    fn pause(&self, animated: bool) -> Duration {
        if self.active.is_none() {
            REFRESH_INTERVAL
        } else if !self.counts.contains(&PATTERN) {
            // Mixed color; sending takes 3 ms, that is the pace
            Duration::ZERO
        } else if animated {
            FRAME_INTERVAL
        } else {
            REFRESH_INTERVAL
        }
    }

    fn release(&mut self) {
        if let Some(active) = self.active.take() {
            active.stop();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patterns() {
        assert_eq!(pattern([100, 0, 0]), [6, 0, 0, 0, 0]);
        assert_eq!(pattern([100, 100, 0]), [3, 3, 0, 0, 0]);
        assert_eq!(pattern([100, 100, 100]), [0, 0, 0, 6, 0]);
        assert_eq!(pattern([0, 0, 50]), [0, 0, 3, 0, 3]);
        assert_eq!(pattern([0, 1, 0]), [0, 1, 0, 0, 5]);
        assert_eq!(pattern([0, 0, 0]), [0, 0, 0, 0, 6]);
        for r in 0..=100 {
            for b in 0..=100 {
                let counts = pattern([r, 30, b]);
                assert_eq!(counts.iter().sum::<i32>(), PATTERN);
                assert!(counts.iter().all(|c| *c >= 0));
            }
        }
    }

    #[test]
    fn states_are_spread_evenly() {
        let mut mouse = Mouse::default();
        let states: Vec<usize> = (0..12).map(|_| mouse.next_state([100, 100, 0])).collect();
        assert_eq!(states, [0, 1, 0, 1, 0, 1, 0, 1, 0, 1, 0, 1]);
    }

    #[test]
    fn requests() {
        let report = request(0xfe, 0x33, &[0, 0xff, 0, 0]);
        assert_eq!(report[..13], [0, 0, 0x1f, 0, 0, 0, 4, 0xfe, 0x33, 0, 0xff, 0, 0]);
        assert_eq!(report[89], 4 ^ 0xfe ^ 0x33 ^ 0xff);
    }
}

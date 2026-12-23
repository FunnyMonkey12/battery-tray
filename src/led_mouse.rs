//! LED of the Razer Viper V3 Pro.
//!
//! The mouse has no LED command, but there are two ways around that. Read from
//! Razer's firmware 1.14, see docs/led-protocols.md; class/command [arguments]:
//!
//! Factory test, used on the cable:
//!   00/84             read the device mode
//!   00/04 [m 0]       set it: 0 normal, 2 factory test, 3 driver
//!                     (1 is the bootloader and must never be sent)
//!   FE/33 [0 r g b]   00 or FF each: red, green, blue, white or off
//! Other colors are made by switching between those five about 330 times per
//! second, which is as fast as the mouse takes commands.
//!
//! DPI display, used over the air, where switching is too slow to mix colors:
//!   04/85, 04/05      read and set the DPI
//!   04/86, 04/06      read and set the DPI stages, and show the color of the
//!                     active one for 3 seconds
//! All stages get the current DPI, so choosing one only changes the color.
//!
//! The dongle has an LED with three displays: 07/90 reads, 07/10 sets which.
//!
//! Except for that one, everything is only written to RAM.

use crate::led::{Light, REFRESH_INTERVAL};
use crate::{hidraw, razer};
use std::fs::{self, File};
use std::io;
use std::ops::RangeInclusive;
use std::path::{Path, PathBuf};
use std::sync::PoisonError;
use std::thread::sleep;
use std::time::{Duration, Instant};

const CABLE: &str = "0003:00001532:000000C0";
const DONGLE: &str = "0003:00001532:000000C1";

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

/// Colors of the DPI stages, fixed in the firmware.
const STAGES: [[f32; 3]; 5] = [[1., 0., 0.], [0., 1., 0.], [0., 0., 1.], [0., 1., 1.], [1., 1., 0.]];
// The mouse shows a stage for 3 s
const STAGE_INTERVAL: Duration = Duration::from_secs(2);
// Bytes of 04/06 and 04/86: storage, active stage, count, then 7 per stage
const STAGES_LEN: usize = 38;
// Same limits as OpenRazer
const DPI_RANGE: RangeInclusive<u16> = 100..=45000;
const RAM: u8 = 0;
const PROFILE: u8 = 1;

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

/// The DPI stage with the most similar color.
fn stage(color: [u8; 3]) -> usize {
    let similarity = |i: &usize| {
        let stage = STAGES[*i];
        let dot: f32 = stage.iter().zip(color).map(|(s, c)| s * f32::from(c)).sum();
        dot / stage.iter().sum::<f32>().sqrt()
    };
    (0..5).rev().max_by(|a, b| similarity(a).total_cmp(&similarity(b))).unwrap_or(0)
}

/// Arguments of 04/06: every stage has the same DPI (x and y, big endian).
fn equal_stages(active: usize, dpi: [u8; 4]) -> [u8; STAGES_LEN] {
    let mut args = [0u8; STAGES_LEN];
    args[..3].copy_from_slice(&[RAM, active as u8 + 1, STAGES.len() as u8]);
    for (i, stage) in args[3..].as_chunks_mut::<7>().0.iter_mut().enumerate() {
        stage[0] = i as u8;
        stage[1..5].copy_from_slice(&dpi);
    }
    args
}

fn request(class: u8, command: u8, args: &[u8]) -> [u8; 91] {
    // Report number 0, then the 90 bytes of Razer's protocol
    let mut report = [0u8; 91];
    report[2] = 0x1f;
    report[6..9].copy_from_slice(&[args.len() as u8, class, command]);
    report[9..9 + args.len()].copy_from_slice(args);
    report[89] = checksum(&report);
    report
}

fn checksum(report: &[u8; 91]) -> u8 {
    report[3..89].iter().fold(0, |sum, b| sum ^ b)
}

struct Reply {
    status: u8,
    args: [u8; STAGES_LEN],
}

struct Link(File);

impl Link {
    fn send(&self, class: u8, command: u8, args: &[u8]) -> io::Result<()> {
        // The battery is asked for over the same channel
        let _lock = razer::CHANNEL.lock().unwrap_or_else(PoisonError::into_inner);
        hidraw::set_feature(&self.0, &mut request(class, command, args))
    }

    /// Sends a command and waits for the answer. Fails if the device is gone; a
    /// sleeping mouse only gives another status.
    fn ask(&self, class: u8, command: u8, args: &[u8]) -> io::Result<Reply> {
        let _lock = razer::CHANNEL.lock().unwrap_or_else(PoisonError::into_inner);
        hidraw::set_feature(&self.0, &mut request(class, command, args))?;
        let started = Instant::now();
        while started.elapsed() < REPLY_TIMEOUT {
            sleep(REPLY_INTERVAL);
            let mut reply = [0u8; 91];
            hidraw::get_feature(&self.0, &mut reply)?;
            // Other programs may have asked for something else in between
            if reply[1] > STATUS_BUSY && reply[7..9] == [class, command] && reply[89] == checksum(&reply) {
                let mut args = [0; STAGES_LEN];
                args.copy_from_slice(&reply[9..9 + STAGES_LEN]);
                return Ok(Reply { status: reply[1], args });
            }
        }
        Ok(Reply { status: STATUS_BUSY, args: [0; STAGES_LEN] })
    }

    fn set_mode(&self, mode: Mode) -> io::Result<()> {
        // `light` shows if it worked
        self.ask(0x00, 0x04, &[mode as u8, 0]).map(|_| ())
    }

    /// Whether the LED was switched, which only works in the factory test.
    fn light(&self, state: usize) -> io::Result<bool> {
        let [r, g, b] = STATES[state];
        Ok(self.ask(0xfe, 0x33, &[0, r, g, b])?.status == STATUS_OK)
    }
}

/// The interface of a device that takes commands.
fn node(hid_id: &str) -> Result<Option<PathBuf>, String> {
    Ok(hidraw::find(&[hid_id])?.into_iter().find(|p| {
        let name = p.file_name().unwrap_or_default().to_string_lossy();
        fs::read_to_string(format!("/sys/class/hidraw/{name}/device/uevent"))
            .is_ok_and(|u| u.lines().any(|l| l.starts_with("HID_PHYS=") && l.ends_with("/input0")))
    }))
}

/// What the LED of the dongle shows, numbered from 1 as in the command.
pub const DONGLE_DISPLAYS: [(&str, &str); 3] =
    [("Verbindung", "Connection"), ("Akkustand", "Battery level"), ("Akkuwarnung", "Battery warning")];

/// The number of the current display; `None` without a dongle or access to it.
pub fn dongle_display() -> Option<u8> {
    let reply = Link(hidraw::open(&node(DONGLE).ok()??).ok()?).ask(0x07, 0x90, &[0]).ok()?;
    (reply.status == STATUS_OK).then_some(reply.args[0])
}

/// The dongle stores this permanently, so only on request.
pub fn set_dongle_display(display: u8) -> Result<(), String> {
    let path = node(DONGLE)?.ok_or("dongle not connected")?;
    let link = Link(hidraw::open(&path).map_err(|e| e.to_string())?);
    let status = link.ask(0x07, 0x10, &[display]).map_err(|e| e.to_string())?.status;
    if status == STATUS_OK { Ok(()) } else { Err(format!("display rejected (status {status})")) }
}

/// `None` if not connected, `false` if the udev rule is missing.
pub fn accessible() -> Option<bool> {
    [CABLE, DONGLE].into_iter().find_map(|id| node(id).ok()?).map(|path| hidraw::open(&path).is_ok())
}

struct Active {
    link: Link,
    before: Mode,
}

impl Active {
    fn start(path: &Path, first: usize) -> Result<Self, String> {
        let link = Link(hidraw::open(path).map_err(|e| e.to_string())?);
        let mode = link.ask(0x00, 0x84, &[0, 0]).map_err(|e| e.to_string())?;
        let driver = mode.status == STATUS_OK && mode.args[0] == Mode::Driver as u8;
        let active = Self { link, before: if driver { Mode::Driver } else { Mode::Normal } };
        let error = match active.link.set_mode(Mode::FactoryTest).and_then(|()| active.link.light(first)) {
            Ok(true) => return Ok(active),
            Ok(false) => "factory test rejected".to_string(),
            Err(e) => e.to_string(),
        };
        active.stop();
        Err(error)
    }

    fn stop(self) {
        for _ in 0..3 {
            match self.link.set_mode(self.before).and_then(|()| self.link.light(OFF)) {
                // Rejected, so the test mode has ended
                Ok(false) => return,
                Ok(true) => {}
                // Unplugged, which has the same effect
                Err(_) => return,
            }
        }
        eprintln!("The LED is still in the factory test. Unplug the device to end it.");
    }
}

/// The LED of the mouse on its cable.
#[derive(Default)]
struct TestLed {
    active: Option<Active>,
    counts: [i32; 5],
    /// How far each state is behind its share
    owed: [i32; 5],
}

impl TestLed {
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

impl Light for TestLed {
    fn refresh(&mut self, color: [u8; 3]) -> Result<(), String> {
        let next = self.next_state(color);
        // E.g. switched off and on again
        if self.active.as_ref().is_some_and(|a| !matches!(a.link.light(next), Ok(true))) {
            self.active = None;
        }
        if self.active.is_none()
            && let Some(path) = node(CABLE)?
        {
            self.active = Some(Active::start(&path, next).map_err(|e| format!("{}: {e}", path.display()))?);
        }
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

/// The LED of the mouse over the air.
#[derive(Default)]
struct StageLed {
    link: Option<Link>,
    /// Last stage sent, and when
    shown: Option<(usize, Instant)>,
}

impl StageLed {
    fn show_stage(link: &Link, stage: usize) -> io::Result<()> {
        // Read every time, it may be changed by other programs
        let now = link.ask(0x04, 0x85, &[RAM, 0, 0, 0, 0, 0, 0])?;
        let [_, dpi @ .., _, _] = now.args.first_chunk::<7>().copied().unwrap_or_default();
        let [xh, xl, yh, yl] = dpi;
        let valid = [[xh, xl], [yh, yl]].iter().all(|v| DPI_RANGE.contains(&u16::from_be_bytes(*v)));
        // Otherwise asleep
        if now.status == STATUS_OK && valid {
            link.ask(0x04, 0x06, &equal_stages(stage, dpi))?;
        }
        Ok(())
    }

    /// Loads the user's stages from the mouse's profile again.
    fn restore(link: &Link) -> io::Result<bool> {
        let dpi = link.ask(0x04, 0x85, &[RAM, 0, 0, 0, 0, 0, 0])?;
        let mut request = [0u8; STAGES_LEN];
        request[0] = PROFILE;
        let mut stages = link.ask(0x04, 0x86, &request)?;
        if dpi.status != STATUS_OK || stages.status != STATUS_OK {
            return Ok(false);
        }
        stages.args[0] = RAM;
        if link.ask(0x04, 0x06, &stages.args)?.status != STATUS_OK {
            return Ok(false);
        }
        // That also switched to the DPI of the active stage
        let mut dpi_args = [0u8; 7];
        dpi_args[1..5].copy_from_slice(&dpi.args[1..5]);
        Ok(link.ask(0x04, 0x05, &dpi_args)?.status == STATUS_OK)
    }
}

impl Light for StageLed {
    fn refresh(&mut self, color: [u8; 3]) -> Result<(), String> {
        if self.link.is_none()
            && let Some(path) = node(DONGLE)?
        {
            self.link = Some(Link(hidraw::open(&path).map_err(|e| format!("{}: {e}", path.display()))?));
        }
        self.show(color);
        Ok(())
    }

    fn show(&mut self, color: [u8; 3]) {
        let stage = stage(color);
        if self.shown.is_some_and(|(s, at)| s == stage && at.elapsed() < STAGE_INTERVAL) {
            return;
        }
        if let Some(link) = &self.link {
            if Self::show_stage(link, stage).is_err() {
                self.link = None;
            }
            self.shown = Some((stage, Instant::now()));
        }
    }

    fn pause(&self, animated: bool) -> Duration {
        match self.link {
            None => REFRESH_INTERVAL,
            Some(_) if animated => FRAME_INTERVAL,
            Some(_) => STAGE_INTERVAL,
        }
    }

    fn release(&mut self) {
        let shown = self.shown.take();
        if let Some(link) = self.link.take()
            && shown.is_some()
            && !(0..3).any(|_| Self::restore(&link).unwrap_or(false))
        {
            eprintln!("The mouse did not answer. Turn it off and on to get its DPI stages back.");
        }
    }
}

/// The LED of the mouse, on the cable or over the air.
#[derive(Default)]
pub struct Mouse {
    cable: TestLed,
    wireless: StageLed,
}

impl Light for Mouse {
    fn refresh(&mut self, color: [u8; 3]) -> Result<(), String> {
        self.cable.refresh(color)?;
        let Some(active) = &self.cable.active else { return self.wireless.refresh(color) };
        // On the cable it does not answer over the air
        if self.wireless.shown.take().is_some() && !matches!(StageLed::restore(&active.link), Ok(true)) {
            eprintln!("Could not restore the DPI stages. Turn the mouse off and on to get them back.");
        }
        Ok(())
    }

    fn show(&mut self, color: [u8; 3]) {
        if self.cable.active.is_some() {
            self.cable.show(color);
        } else {
            self.wireless.show(color);
        }
    }

    fn pause(&self, animated: bool) -> Duration {
        if self.cable.active.is_some() { self.cable.pause(animated) } else { self.wireless.pause(animated) }
    }

    fn release(&mut self) {
        self.wireless.release();
        self.cable.release();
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
        let mut led = TestLed::default();
        let states: Vec<usize> = (0..12).map(|_| led.next_state([100, 100, 0])).collect();
        assert_eq!(states, [0, 1, 0, 1, 0, 1, 0, 1, 0, 1, 0, 1]);
    }

    #[test]
    fn stages() {
        assert_eq!(stage([100, 0, 0]), 0);
        assert_eq!(stage([0, 7, 0]), 1);
        assert_eq!(stage([0, 4, 100]), 2);
        assert_eq!(stage([0, 50, 50]), 3);
        assert_eq!(stage([100, 60, 0]), 4);
    }

    #[test]
    fn requests() {
        let report = request(0xfe, 0x33, &[0, 0xff, 0, 0]);
        assert_eq!(report[..13], [0, 0, 0x1f, 0, 0, 0, 4, 0xfe, 0x33, 0, 0xff, 0, 0]);
        assert_eq!(report[89], 4 ^ 0xfe ^ 0x33 ^ 0xff);

        // 1200 DPI
        let args = equal_stages(2, [4, 0xb0, 4, 0xb0]);
        assert_eq!(args[..10], [0, 3, 5, 0, 4, 0xb0, 4, 0xb0, 0, 0]);
        assert_eq!(args[31..], [4, 4, 0xb0, 4, 0xb0, 0, 0]);
    }
}

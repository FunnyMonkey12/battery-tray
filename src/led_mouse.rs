//! LEDs of the Razer Viper V3 Pro and its dongle.
//!
//! Neither has an LED command, but there are two ways around that. Read from
//! Razer's firmware 1.14, see docs/led-protocols.md; class/command [arguments]:
//!
//! Factory test, used on the cable and for the dongle:
//!   00/84             read the device mode
//!   00/04 [m 0]       set it: 0 normal, 2 factory test, 3 driver
//!                     (1 is the bootloader and must never be sent)
//!   FE/33 [0 r g b]   00 or FF each: red, green, blue, white or off
//! Other colors are made by switching between those five about 330 times per
//! second, which is as fast as the mouse takes commands.
//!
//! Over the air a command takes up to 10 ms, too slow for that, so there are only
//! seven colors. White is a state of the test. For magenta, red and blue
//! alternate, each sent after the answer to the last one, with a polling rate
//! that makes the radio faster:
//!   00/C0, 00/40      read and set the polling rate
//!
//! The other five come from the DPI display, which needs no switching:
//!   04/85, 04/05      read and set the DPI
//!   04/86, 04/06      read and set the DPI stages, and show the color of the
//!                     active one for 3 seconds
//! All stages get the current DPI, so choosing one only changes the color.
//!
//! The dongle carries out the factory test itself if the command is addressed to
//! its second, unused slot. It has three displays of its own, 07/90 reads and
//! 07/10 sets which. The battery level hides the color.
//!
//! Except for that one, everything is only written to RAM.

use crate::led::{Light, REFRESH_INTERVAL};
use crate::{hidraw, razer};
use std::fs::{self, File};
use std::io;
use std::ops::RangeInclusive;
use std::path::{Path, PathBuf};
use std::sync::PoisonError;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread::sleep;
use std::time::{Duration, Instant};

const CABLE: &str = "0003:00001532:000000C0";
const DONGLE: &str = "0003:00001532:000000C1";

const REPLY_TIMEOUT: Duration = Duration::from_millis(500);
const REPLY_INTERVAL: Duration = Duration::from_micros(500);
const STATUS_BUSY: u8 = 1;
const STATUS_OK: u8 = 2;
const STATUS_NO_DEVICE: u8 = 4;
// Transaction ids; the highest bit selects the slot of the dongle
const TO_MOUSE: u8 = 0x1f;
const TO_DONGLE: u8 = 0xff;
// Between two changes of the color
const FRAME_INTERVAL: Duration = Duration::from_millis(50);

/// What the LED can show at one time: r, g, b, white, off.
const STATES: [[u8; 3]; 5] = [[0xff, 0, 0], [0, 0xff, 0], [0, 0, 0xff], [0xff; 3], [0; 3]];
const OFF: usize = 4;
/// A color is a repeating pattern of this many states. More would give finer
/// colors, but rare states then flicker visibly (330 / 6 = 55 per second).
const PATTERN: i32 = 6;

/// Colors over the air: those of the five DPI stages, fixed in the firmware, then
/// white and magenta from the factory test.
const COLORS: [[f32; 3]; 7] =
    [[1., 0., 0.], [0., 1., 0.], [0., 0., 1.], [0., 1., 1.], [1., 1., 0.], [1., 1., 1.], [1., 0., 1.]];
const STAGES: usize = 5;
const MAGENTA: usize = 6;
// Polling rate codes; 4000 and 2000 Hz give the fastest answers (6 ms)
const FAST_RATES: [u8; 2] = [0x02, 0x04];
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

/// The most similar of `COLORS`.
fn nearest(color: [u8; 3]) -> usize {
    let similarity = |i: &usize| {
        let candidate = COLORS[*i];
        let dot: f32 = candidate.iter().zip(color).map(|(s, c)| s * f32::from(c)).sum();
        dot / candidate.iter().sum::<f32>().sqrt()
    };
    (0..COLORS.len()).rev().max_by(|a, b| similarity(a).total_cmp(&similarity(b))).unwrap_or(0)
}

/// Arguments of 04/06: every stage has the same DPI (x and y, big endian).
fn equal_stages(active: usize, dpi: [u8; 4]) -> [u8; STAGES_LEN] {
    let mut args = [0u8; STAGES_LEN];
    args[..3].copy_from_slice(&[RAM, active as u8 + 1, STAGES as u8]);
    for (i, stage) in args[3..].as_chunks_mut::<7>().0.iter_mut().enumerate() {
        stage[0] = i as u8;
        stage[1..5].copy_from_slice(&dpi);
    }
    args
}

fn request(id: u8, class: u8, command: u8, args: &[u8]) -> [u8; 91] {
    // Report number 0, then the 90 bytes of Razer's protocol
    let mut report = [0u8; 91];
    report[2] = id;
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

struct Link {
    file: File,
    /// `TO_MOUSE` or `TO_DONGLE`
    id: u8,
}

impl Link {
    fn open(path: &Path, id: u8) -> io::Result<Self> {
        Ok(Self { file: hidraw::open(path)?, id })
    }

    /// The dongle does its part, then finds nobody to pass the command on to.
    fn done(&self, reply: &Reply) -> bool {
        reply.status == if self.id == TO_DONGLE { STATUS_NO_DEVICE } else { STATUS_OK }
    }

    fn send(&self, class: u8, command: u8, args: &[u8]) -> io::Result<()> {
        self.send_as(self.id, class, command, args)
    }

    fn send_as(&self, id: u8, class: u8, command: u8, args: &[u8]) -> io::Result<()> {
        // The battery is asked for over the same channel
        let _lock = razer::CHANNEL.lock().unwrap_or_else(PoisonError::into_inner);
        hidraw::set_feature(&self.file, &mut request(id, class, command, args))
    }

    /// Sends a command and waits for the answer. Fails if the device is gone; a
    /// sleeping mouse only gives another status.
    fn ask(&self, class: u8, command: u8, args: &[u8]) -> io::Result<Reply> {
        let _lock = razer::CHANNEL.lock().unwrap_or_else(PoisonError::into_inner);
        hidraw::set_feature(&self.file, &mut request(self.id, class, command, args))?;
        let started = Instant::now();
        while started.elapsed() < REPLY_TIMEOUT {
            sleep(REPLY_INTERVAL);
            let mut reply = [0u8; 91];
            hidraw::get_feature(&self.file, &mut reply)?;
            // Other programs may have asked for something else in between
            if reply[1] > STATUS_BUSY && reply[7..9] == [class, command] && reply[89] == checksum(&reply) {
                let mut args = [0; STAGES_LEN];
                args.copy_from_slice(&reply[9..9 + STAGES_LEN]);
                return Ok(Reply { status: reply[1], args });
            }
        }
        Ok(Reply { status: STATUS_BUSY, args: [0; STAGES_LEN] })
    }

    /// Whether the mouse confirmed it. Its dongle changes its own mode in any case.
    fn set_mode(&self, mode: Mode) -> io::Result<bool> {
        Ok(self.done(&self.ask(0x00, 0x04, &[mode as u8, 0])?))
    }

    /// Whether the LED was switched, which only works in the factory test.
    fn light(&self, state: usize) -> io::Result<bool> {
        let [r, g, b] = STATES[state];
        Ok(self.done(&self.ask(0xfe, 0x33, &[0, r, g, b])?))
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

/// Index in `STATES` of what the dongle shows as part of a color, or `NO_COLOR`.
static DONGLE_STATE: AtomicUsize = AtomicUsize::new(NO_COLOR);
const NO_COLOR: usize = usize::MAX;

pub fn dongle_shows_color() -> bool {
    DONGLE_STATE.load(Ordering::Relaxed) != NO_COLOR
}

const CONNECTION: u8 = 1;
const BATTERY_LEVEL: u8 = 2;

/// The number of the current display; `None` without a dongle or access to it.
pub fn dongle_display() -> Option<u8> {
    let reply = Link::open(&node(DONGLE).ok()??, TO_MOUSE).ok()?.ask(0x07, 0x90, &[0]).ok()?;
    (reply.status == STATUS_OK).then_some(reply.args[0])
}

/// The dongle stores this permanently, so only on request.
pub fn set_dongle_display(display: u8) -> Result<(), String> {
    let path = node(DONGLE)?.ok_or("dongle not connected")?;
    let link = Link::open(&path, TO_MOUSE).map_err(|e| e.to_string())?;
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
    fn start(path: &Path, id: u8, first: usize) -> Result<Self, String> {
        let link = Link::open(path, id).map_err(|e| e.to_string())?;
        let mode = link.ask(0x00, 0x84, &[0, 0]).map_err(|e| e.to_string())?;
        let driver = mode.status == STATUS_OK && mode.args[0] == Mode::Driver as u8;
        let active = Self { link, before: if driver { Mode::Driver } else { Mode::Normal } };
        let error = match active.link.set_mode(Mode::FactoryTest).and_then(|_| active.link.light(first)) {
            Ok(true) => return Ok(active),
            Ok(false) => "factory test rejected".to_string(),
            Err(e) => e.to_string(),
        };
        active.stop();
        Err(error)
    }

    fn stop(self) {
        for _ in 0..5 {
            match self.link.set_mode(self.before) {
                Ok(true) => return,
                // A command can get lost over the air
                Ok(false) => {}
                // Unplugged, which has the same effect
                Err(_) => return,
            }
        }
        eprintln!("The LED is still in the factory test. Turn the mouse off and on to end it.");
    }
}

/// Mixes colors for a device in the factory test.
#[derive(Default)]
struct Mixer {
    counts: [i32; 5],
    /// How far each state is behind its share
    owed: [i32; 5],
}

/// The LED of the mouse on its cable.
#[derive(Default)]
struct TestLed {
    active: Option<Active>,
    mixer: Mixer,
}

impl Mixer {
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

    /// Time until the next state; sending one takes long enough as a pace.
    fn pause(&self, animated: bool) -> Duration {
        if !self.counts.contains(&PATTERN) {
            Duration::ZERO
        } else if animated {
            FRAME_INTERVAL
        } else {
            REFRESH_INTERVAL
        }
    }
}

impl Light for TestLed {
    fn refresh(&mut self, color: [u8; 3]) -> Result<(), String> {
        let next = self.mixer.next_state(color);
        // E.g. switched off and on again
        if self.active.as_ref().is_some_and(|a| !matches!(a.link.light(next), Ok(true))) {
            self.active = None;
        }
        if self.active.is_none()
            && let Some(path) = node(CABLE)?
        {
            self.active = Some(Active::start(&path, TO_MOUSE, next).map_err(|e| format!("{}: {e}", path.display()))?);
        }
        Ok(())
    }

    fn show(&mut self, color: [u8; 3]) {
        let [r, g, b] = STATES[self.mixer.next_state(color)];
        // Unplugged; the next refresh looks for it again
        if self.active.as_ref().is_some_and(|a| a.link.send(0xfe, 0x33, &[0, r, g, b]).is_err()) {
            self.active = None;
        }
    }

    fn pause(&self, animated: bool) -> Duration {
        if self.active.is_some() { self.mixer.pause(animated) } else { REFRESH_INTERVAL }
    }

    fn release(&mut self) {
        if let Some(active) = self.active.take() {
            active.stop();
        }
    }
}

/// The LED of the mouse over the air.
#[derive(Default)]
struct WirelessLed {
    link: Option<Link>,
    /// Last DPI stage sent, and when
    shown: Option<(usize, Instant)>,
    /// White or magenta
    test: Option<Active>,
    /// The test shows magenta
    alternating: bool,
    /// Which half of it is next
    blue: bool,
    /// Polling rate to go back to
    rate: Option<u8>,
}

impl WirelessLed {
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
    fn restore_stages(link: &Link) -> io::Result<bool> {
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

    fn end_stages(&mut self) {
        if let Some(link) = &self.link
            && self.shown.take().is_some()
            && !(0..3).any(|_| Self::restore_stages(link).unwrap_or(false))
        {
            eprintln!("The mouse did not answer. Turn it off and on to get its DPI stages back.");
        }
    }

    fn end_test(&mut self) {
        // First, as the mouse then takes over the mode of the dongle again
        self.end_fast_rate();
        if let Some(test) = self.test.take() {
            test.stop();
        }
    }

    fn start_fast_rate(&mut self) -> io::Result<()> {
        if let Some(link) = &self.link
            && self.rate.is_none()
        {
            let now = link.ask(0x00, 0xc0, &[RAM, 0])?;
            let rate = now.args[1];
            if now.status == STATUS_OK && rate != 0 && !FAST_RATES.contains(&rate) {
                self.rate = Some(rate);
                link.ask(0x00, 0x40, &[RAM, FAST_RATES[1]])?;
            }
        }
        Ok(())
    }

    fn end_fast_rate(&mut self) {
        if let Some(link) = &self.link
            && let Some(rate) = self.rate.take()
            && !(0..3).any(|_| link.ask(0x00, 0x40, &[RAM, rate]).is_ok_and(|r| r.status == STATUS_OK))
        {
            eprintln!("The mouse did not answer. Turn it off and on to get its polling rate back.");
        }
    }

    fn show_test(&mut self, color: usize) -> Result<(), String> {
        self.end_stages();
        // Only at the start of magenta
        if color == MAGENTA && !(self.alternating && self.test.is_some()) {
            self.start_fast_rate().map_err(|e| e.to_string())?;
        }
        let state = match color {
            MAGENTA if self.blue => 2,
            MAGENTA => 0,
            _ => 3,
        };
        self.alternating = color == MAGENTA;
        self.blue = !self.blue;
        match &self.test {
            // Rejected if the test mode has ended, no answer if the mouse sleeps
            Some(test) => {
                if !test.link.light(state).map_err(|e| e.to_string())? {
                    self.test = None;
                }
            }
            None => {
                if let Some(path) = node(DONGLE)? {
                    self.test = Some(Active::start(&path, TO_MOUSE, state)?);
                }
            }
        }
        // The dongle showed it as well. With magenta there is no time to correct that.
        if let Some(state) = STATES.get(DONGLE_STATE.load(Ordering::Relaxed))
            && color != MAGENTA
            && let Some(link) = &self.link
        {
            let _ = link.send_as(TO_DONGLE, 0xfe, 0x33, &[&[0], &state[..]].concat());
        }
        Ok(())
    }
}

impl Light for WirelessLed {
    fn refresh(&mut self, color: [u8; 3]) -> Result<(), String> {
        if self.link.is_none()
            && let Some(path) = node(DONGLE)?
        {
            self.link = Some(Link::open(&path, TO_MOUSE).map_err(|e| format!("{}: {e}", path.display()))?);
        }
        self.show(color);
        Ok(())
    }

    fn show(&mut self, color: [u8; 3]) {
        if self.link.is_none() {
            return;
        }
        let color = nearest(color);
        if color >= STAGES {
            if color != MAGENTA {
                self.end_fast_rate();
            }
            // Asleep or unplugged, tried again after a pause
            if self.show_test(color).is_err() {
                self.test = None;
                self.link = None;
            }
            return;
        }
        self.end_test();
        if self.shown.is_some_and(|(s, at)| s == color && at.elapsed() < STAGE_INTERVAL) {
            return;
        }
        if let Some(link) = &self.link {
            if Self::show_stage(link, color).is_err() {
                self.link = None;
            }
            self.shown = Some((color, Instant::now()));
        }
    }

    fn pause(&self, animated: bool) -> Duration {
        if self.link.is_none() {
            REFRESH_INTERVAL
        } else if self.test.is_some() && self.alternating {
            // Magenta; waiting for the answer is the pace
            Duration::ZERO
        } else if animated {
            FRAME_INTERVAL
        } else {
            STAGE_INTERVAL
        }
    }

    fn release(&mut self) {
        self.end_test();
        self.end_stages();
        self.link = None;
    }
}

/// The LED of the mouse, on the cable or over the air.
#[derive(Default)]
pub struct Mouse {
    cable: TestLed,
    wireless: WirelessLed,
}

impl Light for Mouse {
    fn refresh(&mut self, color: [u8; 3]) -> Result<(), String> {
        self.cable.refresh(color)?;
        let Some(active) = &self.cable.active else { return self.wireless.refresh(color) };
        // On the cable it does not answer over the air
        if let Some(test) = self.wireless.test.take() {
            test.stop();
        }
        if let Some(rate) = self.wireless.rate.take() {
            active.link.ask(0x00, 0x40, &[RAM, rate]).map_err(|e| e.to_string())?;
        }
        if self.wireless.shown.take().is_some() && !matches!(WirelessLed::restore_stages(&active.link), Ok(true)) {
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

/// The LED of the dongle.
#[derive(Default)]
pub struct Dongle {
    active: Option<Active>,
    mixer: Mixer,
    /// Display to go back to
    display: Option<u8>,
}

impl Light for Dongle {
    fn refresh(&mut self, color: [u8; 3]) -> Result<(), String> {
        self.show(color);
        if self.active.is_none()
            && let Some(path) = node(DONGLE)?
        {
            let display = dongle_display().ok_or("the dongle does not answer")?;
            if display == BATTERY_LEVEL {
                set_dongle_display(CONNECTION)?;
            }
            self.display.get_or_insert(display);
            let next = self.mixer.next_state(color);
            let active = Active::start(&path, TO_DONGLE, next).map_err(|e| format!("{}: {e}", path.display()))?;
            self.active = Some(active);
        }
        Ok(())
    }

    fn show(&mut self, color: [u8; 3]) {
        let next = self.mixer.next_state(color);
        let Some(link) = self.active.as_ref().map(|a| &a.link) else { return };
        DONGLE_STATE.store(next, Ordering::Relaxed);
        let shown = link.light(next).and_then(|shown| {
            // The mode was changed together with that of the mouse
            Ok(shown || link.set_mode(Mode::FactoryTest)? && link.light(next)?)
        });
        if !matches!(shown, Ok(true)) {
            self.active = None;
        }
    }

    fn pause(&self, animated: bool) -> Duration {
        if self.active.is_some() { self.mixer.pause(animated) } else { REFRESH_INTERVAL }
    }

    fn release(&mut self) {
        DONGLE_STATE.store(NO_COLOR, Ordering::Relaxed);
        if let Some(active) = self.active.take() {
            // The mouse takes over the mode of the dongle when it reconnects. If
            // it does not answer now, it will do so later.
            if let Ok(Some(path)) = node(DONGLE)
                && let Ok(link) = Link::open(&path, TO_MOUSE)
            {
                let _ = (0..3).any(|_| link.set_mode(Mode::Normal).unwrap_or(false));
            }
            active.stop();
        }
        // Setting the same display again does nothing, but another one redraws
        if let Some(display) = self.display.take() {
            let other = if display == BATTERY_LEVEL { None } else { Some(BATTERY_LEVEL) };
            for display in other.into_iter().chain([display]) {
                if let Err(e) = set_dongle_display(display) {
                    eprintln!("led-dongle: {e}");
                }
            }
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
        let mut led = Mixer::default();
        let states: Vec<usize> = (0..12).map(|_| led.next_state([100, 100, 0])).collect();
        assert_eq!(states, [0, 1, 0, 1, 0, 1, 0, 1, 0, 1, 0, 1]);
    }

    #[test]
    fn wireless_colors() {
        assert_eq!(nearest([100, 0, 0]), 0);
        assert_eq!(nearest([0, 7, 0]), 1);
        assert_eq!(nearest([0, 4, 100]), 2);
        assert_eq!(nearest([0, 50, 50]), 3);
        assert_eq!(nearest([100, 60, 0]), 4);
        assert_eq!(nearest([90, 90, 100]), 5);
        assert_eq!(nearest([60, 0, 100]), MAGENTA);
    }

    #[test]
    fn requests() {
        let report = request(TO_MOUSE, 0xfe, 0x33, &[0, 0xff, 0, 0]);
        assert_eq!(report[..13], [0, 0, 0x1f, 0, 0, 0, 4, 0xfe, 0x33, 0, 0xff, 0, 0]);
        assert_eq!(report[89], 4 ^ 0xfe ^ 0x33 ^ 0xff);

        // 1200 DPI
        let args = equal_stages(2, [4, 0xb0, 4, 0xb0]);
        assert_eq!(args[..10], [0, 3, 5, 0, 4, 0xb0, 4, 0xb0, 0, 0]);
        assert_eq!(args[31..], [4, 4, 0xb0, 4, 0xb0, 0, 0]);
    }
}

//! LEDs with a free color, brightness and rainbow: settings, editor window and
//! the loop that drives a device.

use crate::text::{self, tr};
use std::f32::consts::PI;
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::process::{Child, Command as Process, Stdio};
use std::sync::Mutex;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

const EDITOR: &str = include_str!("led_editor.qml");

// Finds new devices and restores the color if one was restarted
pub const REFRESH_INTERVAL: Duration = Duration::from_secs(5);

/// The hardware side. Colors are in percent per channel.
pub trait Light {
    /// Looks for devices, takes over their LED and shows the color.
    fn refresh(&mut self, color: [u8; 3]) -> Result<(), String>;
    /// Shows the color on the devices found by `refresh`.
    fn show(&mut self, color: [u8; 3]);
    /// Time until the next `show`; `animated` means that the color changes.
    fn pause(&self, animated: bool) -> Duration;
    /// Gives the LED back to the firmware.
    fn release(&mut self);
}

/// What tells the LEDs apart.
#[derive(Clone, Copy)]
pub struct Info {
    /// German and English
    title: (&'static str, &'static str),
    /// Settings file, also the name in the editor's output
    file: &'static str,
}

pub const CONTROLLER: Info = Info { title: ("Controller", "Controller"), file: "led" };
pub const MOUSE: Info = Info { title: ("Maus", "Mouse"), file: "led-mouse" };
pub const DONGLE: Info = Info { title: ("Empfänger", "Dongle"), file: "led-dongle" };

/// An LED offered in the editor.
pub struct Entry {
    pub info: Info,
    /// Shown below the settings
    pub hint: &'static str,
    pub commands: Sender<Command>,
}

/// The editor window, if it was opened
static WINDOW: Mutex<Option<Child>> = Mutex::new(None);

#[derive(Clone, Copy, Debug, PartialEq)]
enum Mode {
    /// The firmware shows charging, low battery etc.
    Status,
    Color,
    Rainbow,
}

impl Mode {
    /// Names used by the settings file and the editor
    const ALL: [(Mode, &str); 3] =
        [(Mode::Status, "status"), (Mode::Color, "color"), (Mode::Rainbow, "rainbow")];
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Led {
    mode: Mode,
    color: [u8; 3],
    /// Percent
    brightness: u8,
    /// Seconds per trip around the color wheel
    rainbow_period: u8,
}

impl Default for Led {
    fn default() -> Self {
        Self { mode: Mode::Status, color: [0xff, 0x00, 0xaa], brightness: 100, rainbow_period: 12 }
    }
}

pub enum Command {
    /// Settings from the editor
    Edited(String),
    EditorClosed,
    Quit,
}

fn hex(color: [u8; 3]) -> String {
    let [r, g, b] = color;
    format!("#{r:02x}{g:02x}{b:02x}")
}

fn parse_hex(s: &str) -> Option<[u8; 3]> {
    let digits = s.trim().strip_prefix('#').filter(|d| d.len() == 6 && d.is_ascii())?;
    let n = u32::from_str_radix(digits, 16).ok()?;
    let [_, r, g, b] = n.to_be_bytes();
    Some([r, g, b])
}

impl Led {
    fn to_line(self) -> String {
        let mode = Mode::ALL.iter().find(|m| m.0 == self.mode).map_or("status", |m| m.1);
        format!("{mode} {} {} {}", hex(self.color), self.brightness, self.rainbow_period)
    }

    fn from_line(line: &str) -> Option<Self> {
        let mut parts = line.split_whitespace();
        let mode = parts.next()?;
        Some(Self {
            mode: Mode::ALL.iter().find(|m| m.1 == mode)?.0,
            color: parse_hex(parts.next()?)?,
            brightness: parts.next()?.parse().ok().filter(|b| *b <= 100)?,
            // Missing in settings saved by older versions
            rainbow_period: parts.next().unwrap_or("12").parse().ok().filter(|p| *p > 0)?,
        })
    }

    fn config_file(info: &Info) -> Result<PathBuf, String> {
        let base = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::home_dir().map(|h| h.join(".config")))
            .ok_or("no configuration directory")?;
        Ok(base.join(env!("CARGO_PKG_NAME")).join(info.file))
    }

    fn load(info: &Info) -> Self {
        Self::config_file(info)
            .ok()
            .and_then(|p| fs::read_to_string(p).ok())
            .and_then(|s| Self::from_line(&s))
            .unwrap_or_default()
    }

    fn save(self, info: &Info) -> Result<(), String> {
        let path = Self::config_file(info)?;
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        }
        fs::write(&path, self.to_line()).map_err(|e| format!("{}: {e}", path.display()))
    }

    /// Color in percent; `turn` is the position in the rainbow.
    fn frame(self, turn: f32) -> [u8; 3] {
        let color = if self.mode == Mode::Rainbow { rainbow(turn) } else { self.color };
        color.map(|c| ((u32::from(c) * u32::from(self.brightness) + 127) / 255) as u8)
    }
}

/// Color wheel without the kinks and brightness changes of HSV: the channels
/// fade as cos², so together they always give the same amount of light.
fn rainbow(turn: f32) -> [u8; 3] {
    [0.0, 1.0 / 3.0, 2.0 / 3.0].map(|peak| {
        let distance = ((turn - peak + 0.5).rem_euclid(1.0) - 0.5).abs();
        let level = if distance < 1.0 / 3.0 { (distance * 1.5 * PI).cos().powi(2) } else { 0.0 };
        (level * 255.0).round() as u8
    })
}

/// Runs until the tray quits.
pub fn run(info: Info, mut light: impl Light, commands: Receiver<Command>) {
    let mut led = Led::load(&info);
    let mut unsaved = false;
    // Added up per frame, so changing the speed does not make the color jump
    let mut turn = 0.0;
    let mut last_frame = Instant::now();
    let mut refreshed: Option<Instant> = None;
    let mut last_error = None;
    loop {
        let command = if led.mode == Mode::Status {
            light.release();
            refreshed = None;
            commands.recv().map_err(|_| RecvTimeoutError::Disconnected)
        } else {
            turn = (turn + last_frame.elapsed().as_secs_f32() / f32::from(led.rainbow_period)).fract();
            last_frame = Instant::now();
            let color = led.frame(turn);
            if refreshed.is_none_or(|t| t.elapsed() >= REFRESH_INTERVAL) {
                let error = light.refresh(color).err();
                if error != last_error {
                    if let Some(e) = &error {
                        eprintln!("{}: {e}", info.file);
                    }
                    last_error = error;
                }
                refreshed = Some(Instant::now());
            } else {
                light.show(color);
            }
            commands.recv_timeout(light.pause(led.mode == Mode::Rainbow))
        };

        match command {
            Ok(Command::Edited(line)) => match Led::from_line(&line) {
                Some(new) => {
                    led = new;
                    unsaved = true;
                }
                None => eprintln!("{}: invalid settings: {line}", info.file),
            },
            // Not on every change, a slider sends dozens
            Ok(Command::EditorClosed) => {
                if unsaved {
                    save(&info, led);
                    unsaved = false;
                }
            }
            Ok(Command::Quit) => {
                if unsaved {
                    save(&info, led);
                }
                light.release();
                return;
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
    }
}

fn save(info: &Info, led: Led) {
    if let Err(e) = led.save(info) {
        eprintln!("{}: {e}", info.file);
    }
}

/// Opens the editor window unless it is open; its changes go to the entries.
pub fn open_editor(entries: &[Entry]) -> Result<(), String> {
    let mut window = WINDOW.lock().unwrap_or_else(|e| e.into_inner());
    if window.as_mut().is_some_and(|c| matches!(c.try_wait(), Ok(None))) {
        return Ok(());
    }
    let base = std::env::var_os("XDG_RUNTIME_DIR").ok_or("XDG_RUNTIME_DIR is not set")?;
    let file = PathBuf::from(base).join(env!("CARGO_PKG_NAME")).join("led_editor.qml");
    fs::write(&file, EDITOR).map_err(|e| format!("{}: {e}", file.display()))?;

    let mut command = Process::new("qml6");
    command.arg(&file).args(["--", if text::german() { "de" } else { "en" }]);
    for Entry { info, hint, .. } in entries {
        command.args([info.file, &Led::load(info).to_line(), tr(info.title.0, info.title.1), hint]);
    }
    let mut child = command
        // Otherwise Qt logs to the journal when there is no terminal
        .env("QT_FORCE_STDERR_LOGGING", "1")
        .env("QT_MESSAGE_PATTERN", "%{message}")
        .stdin(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("qml6: {e}"))?;
    let output = child.stderr.take().ok_or("no output from qml6")?;
    *window = Some(child);

    let leds: Vec<_> = entries.iter().map(|e| (e.info.file, e.commands.clone())).collect();
    std::thread::spawn(move || {
        for line in BufReader::new(output).lines().map_while(Result::ok) {
            let target = line.split_once(' ').and_then(|(file, settings)| {
                Some((&leds.iter().find(|l| l.0 == file)?.1, settings))
            });
            match target {
                Some((commands, settings)) => {
                    let _ = commands.send(Command::Edited(settings.into()));
                }
                // Qt's own messages
                None => eprintln!("LED editor: {line}"),
            }
        }
        for (_, commands) in leds {
            let _ = commands.send(Command::EditorClosed);
        }
    });
    Ok(())
}

pub fn close_editor() {
    if let Some(mut child) = WINDOW.lock().unwrap_or_else(|e| e.into_inner()).take() {
        // Fails if the user has already closed it
        let _ = child.kill();
        let _ = child.wait();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rainbow_colors() {
        assert_eq!(rainbow(0.0), [255, 0, 0]);
        assert_eq!(rainbow(1.0 / 3.0), [0, 255, 0]);
        assert_eq!(rainbow(2.0 / 3.0), [0, 0, 255]);
        assert_eq!(rainbow(1.0), [255, 0, 0]);
        for i in 0..100 {
            let sum: i32 = rainbow(i as f32 / 100.0).iter().map(|c| i32::from(*c)).sum();
            assert!((sum - 255).abs() <= 2, "{i}: {sum}");
        }
    }

    #[test]
    fn brightness() {
        let led = Led { mode: Mode::Color, color: [255, 128, 0], brightness: 100, rainbow_period: 12 };
        assert_eq!(led.frame(0.0), [100, 50, 0]);
        assert_eq!(Led { brightness: 50, ..led }.frame(0.0), [50, 25, 0]);
    }

    #[test]
    fn config() {
        let led = Led { mode: Mode::Rainbow, color: [1, 2, 255], brightness: 25, rainbow_period: 60 };
        assert_eq!(Led::from_line(&led.to_line()), Some(led));
        assert_eq!(Led::from_line("color #ff00aa 101 12"), None);
        assert_eq!(Led::from_line("color #ff00 50 12"), None);
        assert_eq!(Led::from_line("rainbow #ff00aa 50 0"), None);
        assert_eq!(Led::from_line("rainbow #ff00aa 50").map(|l| l.rainbow_period), Some(12));
        assert_eq!(Led::from_line(""), None);
    }
}

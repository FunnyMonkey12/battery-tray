mod headset;
mod hidraw;
mod icon;
mod led;
mod led_mouse;
mod led_steam;
mod razer;
mod steam;
mod text;
mod upower;

use ksni::blocking::TrayMethods;
use ksni::menu::{RadioGroup, RadioItem, StandardItem, SubMenu};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use text::tr;

// How soon devices appear and disappear
const SCAN_INTERVAL: Duration = Duration::from_secs(5);
// Asking Razer devices uses their radio link, so this is rarer while they answer
const POLL_INTERVAL: Duration = Duration::from_secs(60);
// After the menu is opened, poll fast for a while so it shows live values
const LIVE_INTERVAL: Duration = Duration::from_secs(2);
const LIVE_DURATION: Duration = Duration::from_secs(30);
const STEAM_MAX_AGE: Duration = Duration::from_secs(30);
// A device that stops answering disappears after this many reads in a row
const MAX_MISSES: u8 = 3;

#[derive(Clone, Copy, Debug, PartialEq)]
struct Battery {
    percent: u8,
    charging: bool,
}

/// What a source reports; `battery` is `None` if the device does not answer.
struct Reading {
    id: String,
    name: String,
    battery: Option<Battery>,
}

/// A device shown in the tray.
#[derive(Clone, Debug, PartialEq)]
struct Device {
    id: String,
    name: String,
    battery: Battery,
    misses: u8,
}

impl Device {
    fn text(&self) -> String {
        let charging = if self.battery.charging { tr(" (lädt)", " (charging)") } else { "" };
        format!("{}: {}{}{charging}", self.name, self.battery.percent, tr(" %", "%"))
    }
}

/// Devices to show after a read. Silent ones keep their last value for a few reads.
fn merge(old: &[Device], readings: Vec<Reading>) -> Vec<Device> {
    let answered: Vec<String> = readings.iter().filter(|r| r.battery.is_some()).map(|r| r.name.clone()).collect();
    readings
        .into_iter()
        .filter_map(|r| {
            if let Some(battery) = r.battery {
                return Some(Device { id: r.id, name: r.name, battery, misses: 0 });
            }
            // E.g. a mouse now on its cable: its dongle is silent, but it is not gone
            if answered.contains(&r.name) {
                return None;
            }
            let known = old.iter().find(|d| d.id == r.id)?;
            (known.misses + 1 < MAX_MISSES).then(|| Device { misses: known.misses + 1, ..known.clone() })
        })
        .collect()
}

type ReadFn = Box<dyn FnMut(bool) -> Result<Vec<Reading>, String>>;

struct Source {
    name: &'static str,
    /// The argument tells whether live values are wanted
    read: ReadFn,
    /// Interval while all devices answer
    interval: Duration,
    due: Instant,
    devices: Vec<Device>,
    error: Option<String>,
}

impl Source {
    fn new(name: &'static str, interval: Duration, read: ReadFn) -> Self {
        Self { name, read, interval, due: Instant::now(), devices: Vec::new(), error: None }
    }

    fn update(&mut self, live: bool) {
        let result = (self.read)(live);
        let mut settled = false;
        let error = match result {
            Ok(readings) => {
                settled = !readings.is_empty() && readings.iter().all(|r| r.battery.is_some());
                self.devices = merge(&self.devices, readings);
                None
            }
            Err(e) => {
                self.devices.retain_mut(|d| {
                    d.misses += 1;
                    d.misses < MAX_MISSES
                });
                Some(e)
            }
        };
        // Log each error once, not on every scan
        if error != self.error {
            if let Some(e) = &error {
                eprintln!("{}: {e}", self.name);
            }
            self.error = error;
        }
        self.due = Instant::now() + if settled { self.interval } else { SCAN_INTERVAL };
    }
}

fn sources() -> Vec<Source> {
    let mut system_bus = None;
    let mut steam_cache = steam::Cache::default();
    vec![
        Source::new(
            "UPower",
            SCAN_INTERVAL,
            Box::new(move |_| {
                let conn = match system_bus.take() {
                    Some(c) => c,
                    None => zbus::blocking::Connection::system().map_err(|e| e.to_string())?,
                };
                // After an error the connection is dropped and set up again
                let readings = upower::read(&conn)?;
                system_bus = Some(conn);
                Ok(readings)
            }),
        ),
        Source::new("Razer", POLL_INTERVAL, Box::new(|_| razer::read())),
        Source::new("Headset", POLL_INTERVAL, Box::new(|_| headset::read())),
        // Last, because it can wait seconds for a battery report
        Source::new(
            "Steam Controller",
            SCAN_INTERVAL,
            Box::new(move |live| steam::read(&mut steam_cache, if live { LIVE_INTERVAL } else { STEAM_MAX_AGE })),
        ),
    ]
}

fn all_devices(sources: &[Source]) -> Vec<Device> {
    sources.iter().flat_map(|s| s.devices.iter().cloned()).collect()
}

/// Which LEDs there are. Read in the main loop, as asking the devices would
/// delay the menu.
#[derive(Clone, Copy, Default, PartialEq)]
struct Leds {
    controller: bool,
    /// `false` if the udev rule is missing
    mouse: Option<bool>,
    /// What the dongle shows without a color
    dongle: Option<u8>,
}

impl Leds {
    /// Asks the dongle again only if wanted, that may use the radio link.
    fn read(&self, live: bool) -> Self {
        let mouse = led_mouse::accessible();
        let known = self.dongle.filter(|_| !live && led_mouse::dongle_connected());
        Self { controller: steam::connected(), mouse, dongle: known.or_else(led_mouse::dongle_display) }
    }
}

struct BatteryTray {
    devices: Vec<Device>,
    leds: Leds,
    icon_dir: String,
    icon_name: String,
    menu_opened: Sender<()>,
    controller_led: Sender<led::Command>,
    mouse_led: Sender<led::Command>,
    dongle_led: Sender<led::Command>,
}

impl BatteryTray {
    fn lines(&self) -> Vec<String> {
        if self.devices.is_empty() {
            return vec![tr("Keine Geräte", "No devices").into()];
        }
        self.devices.iter().map(Device::text).collect()
    }

    /// The LEDs of the connected devices.
    fn led_entries(&self) -> Vec<led::Entry> {
        let mut leds = Vec::new();
        if self.leds.controller {
            leds.push(led::Entry {
                info: led::CONTROLLER,
                hint: tr(
                    "Wirkt nur, solange der Controller an ist und Steam läuft.",
                    "Only works while the controller is on and Steam is running.",
                ),
                commands: self.controller_led.clone(),
            });
        }
        if let Some(accessible) = self.leds.mouse {
            let hint = if accessible {
                tr(
                    "Über Funk zeigt die Maus nur Rot, Gelb, Grün, Cyan, Blau, Lila oder Weiß, ohne Helligkeit. Die DPI-Taste wirkt nur bei Lila und Weiß.",
                    "Wireless, the mouse only shows red, yellow, green, cyan, blue, magenta or white, without brightness. The DPI button only works with magenta and white.",
                )
            } else {
                tr("Kein Zugriff: Die udev-Regel fehlt, siehe README.", "No access: the udev rule is missing, see the README.")
            };
            leds.push(led::Entry { info: led::MOUSE, hint, commands: self.mouse_led.clone() });
        }
        if self.leds.dongle.is_some() {
            leds.push(led::Entry { info: led::DONGLE, hint: "", commands: self.dongle_led.clone() });
        }
        leds
    }
}

/// What the dongle of the Viper V3 Pro shows without a color.
fn dongle_display_item(current: u8) -> ksni::MenuItem<BatteryTray> {
    let group = RadioGroup {
        // Nothing is checked for an unknown display
        selected: usize::from(current).wrapping_sub(1),
        select: Box::new(|t: &mut BatteryTray, index| {
            let display = index as u8 + 1;
            match led_mouse::set_dongle_display(display) {
                Ok(()) => t.leds.dongle = Some(display),
                Err(e) => eprintln!("led-dongle: {e}"),
            }
        }),
        options: led_mouse::DONGLE_DISPLAYS.map(|(de, en)| RadioItem {
            label: tr(de, en).into(),
            // Would hide the color or be hidden by it
            enabled: !led_mouse::dongle_shows_color(),
            ..Default::default()
        }).into(),
    };
    SubMenu {
        label: tr("Empfänger-Anzeige", "Dongle display").into(),
        icon_name: "network-wireless".into(),
        submenu: vec![group.into()],
        ..Default::default()
    }
    .into()
}

impl ksni::Tray for BatteryTray {
    const MENU_ON_ACTIVATE: bool = true;

    fn id(&self) -> String {
        env!("CARGO_PKG_NAME").into()
    }

    fn title(&self) -> String {
        tr("Akkustand", "Battery levels").into()
    }

    fn category(&self) -> ksni::Category {
        ksni::Category::Hardware
    }

    fn icon_theme_path(&self) -> String {
        self.icon_dir.clone()
    }

    fn icon_name(&self) -> String {
        self.icon_name.clone()
    }

    fn tool_tip(&self) -> ksni::ToolTip {
        ksni::ToolTip {
            title: tr("Akkustand", "Battery levels").into(),
            description: self.lines().join("\n"),
            ..Default::default()
        }
    }

    fn menu_about_to_show(&mut self) {
        // The poll loop may already be gone on shutdown; nothing to do then
        let _ = self.menu_opened.send(());
    }

    fn menu(&self) -> Vec<ksni::MenuItem<Self>> {
        let mut items: Vec<ksni::MenuItem<Self>> = self
            .lines()
            .into_iter()
            .map(|label| StandardItem { label, ..Default::default() }.into())
            .collect();
        items.push(ksni::MenuItem::Separator);
        let leds = self.led_entries();
        if !leds.is_empty() {
            items.push(
                StandardItem {
                    label: tr("LED-Editor…", "LED editor…").into(),
                    icon_name: "color-management".into(),
                    activate: Box::new(move |_| {
                        if let Err(e) = led::open_editor(&leds) {
                            eprintln!("LED editor: {e}");
                        }
                    }),
                    ..Default::default()
                }
                .into(),
            );
        }
        items.extend(self.leds.dongle.map(dongle_display_item));
        items.push(
            StandardItem {
                label: tr("Beenden", "Quit").into(),
                icon_name: "application-exit".into(),
                // SAFETY: only sends a signal, handled by quit_on_signal
                activate: Box::new(|_| unsafe {
                    libc::kill(libc::getpid(), libc::SIGTERM);
                }),
                ..Default::default()
            }
            .into(),
        );
        items
    }
}

/// Blocks the signals that end the tray, for this thread and those it starts.
fn block_signals() -> libc::sigset_t {
    // SAFETY: the set is initialized by sigemptyset before it is used
    unsafe {
        let mut set = std::mem::zeroed();
        libc::sigemptyset(&mut set);
        libc::sigaddset(&mut set, libc::SIGTERM);
        libc::sigaddset(&mut set, libc::SIGINT);
        libc::pthread_sigmask(libc::SIG_BLOCK, &set, std::ptr::null_mut());
        set
    }
}

/// On "Quit", logout or kill, gives the LEDs back before the tray exits.
fn quit_on_signal(signals: libc::sigset_t, leds: Vec<(Sender<led::Command>, JoinHandle<()>)>) {
    std::thread::spawn(move || {
        let mut signal = 0;
        // SAFETY: both pointers are valid
        let result = unsafe { libc::sigwait(&signals, &mut signal) };
        led::close_editor();
        for (commands, _) in &leds {
            // Fails if the thread has already ended
            let _ = commands.send(led::Command::Quit);
        }
        for (_, thread) in leds {
            let _ = thread.join();
        }
        std::process::exit(result);
    });
}

fn start_led(info: led::Info, light: impl led::Light + Send + 'static) -> (Sender<led::Command>, JoinHandle<()>) {
    let (sender, commands) = mpsc::channel();
    (sender, std::thread::spawn(move || led::run(info, light, commands)))
}

fn main() {
    let mut sources = sources();

    // `--once`: print all readings and exit (for testing)
    if std::env::args().nth(1).as_deref() == Some("--once") {
        for s in &mut sources {
            s.update(false);
        }
        for d in all_devices(&sources) {
            println!("{}", d.text());
        }
        return;
    }

    // Before any other thread starts, so that all of them block the signals
    let signals = block_signals();

    let mut icons = match icon::IconWriter::new() {
        Ok(w) => w,
        Err(e) => {
            eprintln!("Icon directory: {e}");
            std::process::exit(1);
        }
    };
    let icon_name = match icons.update(None, false) {
        Ok(name) => name.unwrap_or_default(),
        Err(e) => {
            eprintln!("Icon: {e}");
            std::process::exit(1);
        }
    };
    let (menu_opened, menu_events) = mpsc::channel();
    // The editor file goes to the directory created above
    let controller = start_led(led::CONTROLLER, led_steam::Pads::default());
    let mouse = start_led(led::MOUSE, led_mouse::Mouse::default());
    let dongle = start_led(led::DONGLE, led_mouse::Dongle::default());
    let tray = BatteryTray {
        devices: Vec::new(),
        leds: Leds::default(),
        icon_dir: icons.dir(),
        icon_name,
        menu_opened,
        controller_led: controller.0.clone(),
        mouse_led: mouse.0.clone(),
        dongle_led: dongle.0.clone(),
    };
    quit_on_signal(signals, vec![controller, mouse, dongle]);
    let handle = match tray.spawn() {
        Ok(h) => h,
        Err(e) => {
            eprintln!("Could not create the tray icon: {e}");
            std::process::exit(1);
        }
    };

    let mut shown = Vec::new();
    let mut leds = Leds::default();
    let mut live_until = Instant::now();
    while !handle.is_closed() {
        let live = Instant::now() < live_until;
        let new_leds = leds.read(live);
        if new_leds != leds {
            leds = new_leds;
            handle.update(|t| t.leds = leds);
        }
        for i in 0..sources.len() {
            if !live && Instant::now() < sources[i].due {
                continue;
            }
            sources[i].update(live);
            let devices = all_devices(&sources);
            if devices == shown {
                continue;
            }
            shown = devices.clone();

            // The icon shows the lowest battery, the bolt that anything is charging
            let lowest = devices.iter().map(|d| d.battery.percent).min();
            let charging = devices.iter().any(|d| d.battery.charging);
            let new_icon = icons.update(lowest, charging).unwrap_or_else(|e| {
                eprintln!("Icon: {e}");
                None
            });
            handle.update(|t| {
                t.devices = devices;
                if let Some(name) = new_icon {
                    t.icon_name = name;
                }
            });
        }

        let next_due = sources.iter().map(|s| s.due).min().unwrap_or_else(Instant::now);
        let wait = if live { LIVE_INTERVAL } else { next_due.saturating_duration_since(Instant::now()) };
        match menu_events.recv_timeout(wait) {
            Ok(()) => {
                // Several opens in a row only need one immediate read
                while menu_events.try_recv().is_ok() {}
                live_until = Instant::now() + LIVE_DURATION;
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reading(id: &str, name: &str, percent: Option<u8>) -> Reading {
        let battery = percent.map(|percent| Battery { percent, charging: false });
        Reading { id: id.into(), name: name.into(), battery }
    }

    #[test]
    fn devices_come_and_go() {
        let mut shown = merge(&[], vec![reading("a", "Maus", Some(40)), reading("b", "Headset", None)]);
        assert_eq!(shown.len(), 1);

        // Silent: kept for a while, then gone
        for _ in 1..MAX_MISSES {
            shown = merge(&shown, vec![reading("a", "Maus", None)]);
            assert_eq!(shown[0].battery.percent, 40);
        }
        assert!(merge(&shown, vec![reading("a", "Maus", None)]).is_empty());

        // Unplugged: gone at once
        assert!(merge(&shown, vec![]).is_empty());
    }

    #[test]
    fn same_device_on_cable_is_not_shown_twice() {
        let shown = merge(&[], vec![reading("dongle", "Maus", Some(40))]);
        let shown = merge(&shown, vec![reading("dongle", "Maus", None), reading("cable", "Maus", Some(41))]);
        assert_eq!(shown.len(), 1);
        assert_eq!(shown[0].id, "cable");
    }
}

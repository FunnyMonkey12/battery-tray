# battery-tray

A small tray icon for KDE Plasma that shows the batteries of your wireless
devices, and lets you set the LED of the Steam Controller (2026) and the Razer
Viper V3 Pro to any color, without custom firmware.

- Devices appear and disappear on their own. The icon shows the lowest battery,
  and a bolt while anything is charging.
- One LED editor for all devices, with color, brightness and a rainbow with
  adjustable speed. Changes show on the device while you drag.
- No daemon, no root, about 2000 lines of Rust.

The app is in German if your system is, otherwise in English.

## Supported devices

| Device | Battery | LED |
|---|---|---|
| Steam Controller (2026), Puck or cable | yes | while Steam is running |
| Razer Viper V3 Pro | through OpenRazer | yes, seven fixed colors when wireless; experimental |
| Dongle of the Viper V3 Pro | – | yes; experimental. Without a color it shows connection, battery level or battery warning |
| Razer BlackShark V2 Pro (2.4 GHz dongle `1532:0555`) | yes | no |
| Other devices supported by [OpenRazer](https://openrazer.github.io/) | if the driver reports a battery | no |
| Anything UPower knows, e.g. Bluetooth headphones | yes | no |

## Install

You need Rust 1.89 or newer, UPower, and for the LED editor `qml6` with Qt Quick
Controls (Arch: `qt6-declarative`). Razer mice and keyboards need the OpenRazer
kernel driver.

```sh
git clone https://github.com/FunnyMonkey12/battery-tray
cd battery-tray
cargo build --release
install -Dm755 target/release/battery-tray ~/.local/bin/battery-tray

# Start at login
mkdir -p ~/.config/autostart
sed "s|^Exec=.*|Exec=$HOME/.local/bin/battery-tray|" battery-tray.desktop > ~/.config/autostart/battery-tray.desktop
```

The BlackShark battery and the Viper LED also need access to their HID devices:

```sh
sudo cp 70-battery-tray.rules /etc/udev/rules.d/
sudo udevadm control --reload && sudo udevadm trigger --subsystem-match=hidraw
```

`battery-tray --once` prints all batteries and exits.

## Good to know

- **Steam Controller:** opening the controller makes the kernel driver drop its
  own gamepad, so the app only touches it while Steam has it open anyway.
- **Viper V3 Pro on the cable:** the LED is switched through a
  factory test, because the firmware has no LED command. It can only be red,
  green, blue, white or off; other colors are mixed by fast switching, so they
  come in steps and may flicker a little. While a mixed color is shown, other
  programs that ask the mouse for its battery may get no answer.
- **Viper V3 Pro, wireless:** there are seven colors, without brightness, and the
  battery drains faster.
  - Red, green, blue, cyan and yellow come from the mouse's DPI display. Your DPI
    stays the same, but the DPI button has no effect meanwhile.
  - White and magenta use the factory test. Magenta is red and blue in quick turn
    and raises the polling rate to 2000 Hz while it is shown.
  - Your DPI stages and polling rate come back when you return to the status
    display or quit. After a crash, turn the mouse off and on.
- **Viper V3 Pro dongle:** any color, mixed by fast switching like on the cable, and
  independent of the mouse. Only magenta on the mouse also tints the dongle.
  Tried with firmware 1.11.
- The dongle stores what it shows without a color (connection, battery level or
  battery warning). While a color is shown, battery level is switched to
  connection; after a crash, choose it again in the menu. Nothing else is stored
  in the devices. On exit, the LEDs go back to their normal behavior.
- The LED commands are undocumented and were found by reading the firmware. They
  may stop working after an update. Use them at your own risk.

The commands are described in [docs/led-protocols.md](docs/led-protocols.md).

## Credits

- [OpenRazer](https://github.com/openrazer/openrazer): battery of Razer devices;
  the BlackShark protocol comes from
  [PR #2862](https://github.com/openrazer/openrazer/pull/2862)
- [SDL](https://github.com/libsdl-org/SDL): battery report of the Steam Controller

Not affiliated with Razer or Valve.

## License

GPL-2.0-or-later, see [LICENSE](LICENSE).

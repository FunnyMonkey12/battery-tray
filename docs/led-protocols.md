# LED commands

Found by reading the vendors' firmware and tried on real devices. Nothing here
is documented by Valve or Razer.

## Steam Controller (2026)

USB `28de:1304` (Puck) or `28de:1302` (cable), firmware `6B19C043`. Commands are
64-byte feature reports: `01 <command> <length> <payload>`, padded with zeros.

| Bytes | Effect |
|---|---|
| `01 C5 04 <r> <g> <b> <w>` | Set the LED color, **0 to 100 per channel** (percent, not 0 to 255) |
| `01 87 03 25 01 00` | Show that color |
| `01 87 03 25 00 00` | Back to the normal status display |

- The firmware applies the color about every 100 ms.
- Everything is kept in RAM and lost when the controller turns off.
- The Puck has one HID interface per controller slot. Empty slots fail with `EPIPE`.
- Opening the hidraw node makes `hid-steam` remove its gamepad and battery until
  the node is closed.

## Razer Viper V3 Pro

USB `1532:00C0` (cable), interface 0. Read from firmware 1.14, tried on 1.11.

The usual Razer LED commands (classes `03` and `0F`) are not implemented. There
is a factory test instead that switches the LED pins.

Commands are 90-byte feature reports with report number 0:

| Byte | Content |
|---|---|
| 0 | Status, 0 in requests. In answers: 1 busy, 2 OK, 3 error, 4 no device, 5 not supported |
| 1 | Transaction id, `1F`; `FF` for the dongle alone, see below |
| 5 | Number of arguments |
| 6, 7 | Class, command |
| 8 … | Arguments |
| 88 | XOR of bytes 2 to 87 |

| Class/command | Arguments | Effect |
|---|---|---|
| `00/84` | `00 00` | Read the device mode |
| `00/04` | `02 00` | Factory test mode, needed for the next command |
| `FE/33` | `00 <r> <g> <b>` | LED, `00` or `FF` each: red, green, blue, white or off |
| `00/04` | `00 00` | Normal mode, the firmware controls the LED again |

> **Warning:** `00/04` with mode `01` starts the **bootloader**. Never send it. Do
> not try out other commands of class `FE` either, some are radio tests.

The mouse takes about 330 commands per second. That is enough to mix colors by
switching between them, but a color with a share of only a few percent
flickers visibly. The app therefore mixes in sixths.

### Dongle

USB `1532:00C1`, interface 0. What it does with `FE/33` depends on its firmware:

- **1.11** (tried) switches its own LED and also passes the command on to the mouse,
  like the other commands here. That takes about 10 ms each, or 6 ms at a polling rate of 2000 or 4000 Hz. Sent
  faster, commands get lost. Two colors in turn look steady at 2000 Hz if each
  command waits for the answer to the last one; longer patterns flicker.
- **1.14** (only read) handles it itself and switches the LED of the dongle.

Class `04` reaches the mouse in both.

With transaction id `FF`, which stands for a device that is not paired, 1.11 carries
out `00/04` and `FE/33` on the dongle only, and the mouse is left alone. The answer
has status 4 because there is nobody to pass the command on to; that means it worked.
Status 3 means that the dongle is not in test mode. It takes about 630 commands per
second, so all colors can be mixed as on the cable. The colors only show if the
display below is 1 or 3; with 2, the battery level stays on.

The polling rate is `00/40 <storage> <rate>`, read with `00/C0`: `10` is 500 Hz, `08`
1000 Hz, `04` 2000 Hz, `02` 4000 Hz. Storage `00` is RAM.

What the LED of the dongle shows can be chosen, also in 1.11. The dongle stores it:

| Class/command | Arguments | Effect |
|---|---|---|
| `07/90` | `00` | Read the display |
| `07/10` | `<display>` | Set it: 1 connection, 2 battery level, 3 battery warning |

### Mouse over the air

When the DPI stages are set, the mouse shows the color of the active stage for 3
seconds: 1 red, 2 green, 3 blue, 4 cyan, 5 yellow.

| Class/command | Arguments | Effect |
|---|---|---|
| `04/85` | `00`, 6 zeros | Read the DPI: `00 <x high> <x low> <y high> <y low>` |
| `04/06` | `00 <active, from 1> <count>`, then per stage `<index> <x high> <x low> <y high> <y low> 00 00` | Set the stages and show the color |
| `04/86` | `01`, 37 zeros | Read the stages stored in the profile |

The first argument is the storage: `00` is RAM, `01` the profile in flash. Do not
write to the profile again and again. If all stages have the current DPI, choosing
one only changes the color. Repeated every 2 seconds, the LED stays on.

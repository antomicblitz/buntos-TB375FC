<p align="right"><strong>English</strong> · <a href="README.ko.md">한국어</a></p>

# buntOS on the Lenovo Xiaoxin Pad Pro 12.7 (TB375FC)

buntOS is an open desktop OS built on Debian, mainline Linux and its own Rust/Smithay Wayland compositor. Its core feature is a control layer that lets AI agents use apps the way a person does. This repository is the first device of its tablet line. It ports mainline Linux 7.2 to the **Lenovo Xiaoxin Pad Pro 12.7 (2025, TB375FC)**, a MediaTek Dimensity 8300 (MT6897) tablet, and runs the buntOS desktop on top.

Everything that runs on the main CPU is open source. Firmware is the only exception. It is not distributed here; you extract it from your own device.

> [!WARNING]
> This is a work in progress, not a release.
> - There is no installer. Putting it on a tablet means unlocking the bootloader with community tools, repartitioning the internal storage and flashing by hand. A mistake can brick the device.
> - The build is based on a Debian forky (testing) snapshot and has no security support.
> - Most of the documentation is in Korean.

![The buntOS desktop on the TB375FC](docs/images/tb375fc/desktop.png)
*The buntOS desktop on the tablet's 2944×1840 panel, with the UI in Korean. Both screenshots were taken on the device.*

![Orca running on the TB375FC](docs/images/tb375fc/orca.png)
*Orca, an IDE for running AI coding agents in parallel, runs natively on the tablet (arm64, Wayland). The Claude chat in it is summing up the tablet's own development environment.*

## AI agent control

The core of buntOS is that AI agents can use the desktop and its apps the way a person does. Agents read and act through each app's accessibility tree instead of guessing at pixels. Their actions land on the intended button or field, and they can type in any language. Clicks by position are only for things without accessibility information, such as a canvas.

- **`bunt agent`** lists and opens apps. It prints the active window as a compact tree with refs, and it acts on those refs: click, fill, type, press keys, select, scroll and wait for changes. For things without refs, it takes a screenshot of the window.
- **`bunt agent repl`** runs JavaScript with Playwright-like locators, so a long task becomes a short script.
- **`bunt mcp`** offers the same to AI apps that have no shell, over MCP.

```bash
bunt agent launch org.gnome.Calculator  # open an app (name or desktop ID) and print its window
bunt agent snapshot                     # the active window as a tree with refs
bunt agent click <ref>                  # press a button through its accessible action
bunt agent type "안녕하세요" --ref <ref>  # type into a text field, in any language
bunt agent repl "desktop.app('Calculator').getByRole('button', { name: '7' }).click()"
```

### How to use it

There is nothing extra to install or set up. The `bunt` command and the agent daemon are part of buntOS and work as soon as you log in. You do not add a plugin or an MCP server, and you do not edit a config file.

1. Install the coding agent or agent harness you already use on buntOS. Anything that can run shell commands works, such as Claude Code.
2. Tell it in the prompt to use `bunt agent`.

```text
Use bunt agent to work out 6 × 7 in Calculator.
```

You do not need to teach it the commands in the prompt. `bunt agent --help` and `bunt agent skills` print guides written for models, and the agent reads them itself.

You allow the AI once, at the start. The first time it tries to control an app, a request appears, and you allow it in System Settings › AI Agents.

For an AI app that has no shell, register `bunt mcp` as the command of an MCP server.

### You can set what agents may access

- An AI can control apps only after the person allows it in System Settings › AI Agents. When an AI that is not allowed yet tries, the person sees a request and can deny it or open System Settings to allow it.
- Only the person answers administrator authentication and password windows.
- Nothing can be controlled while the screen is locked.

The agent layer comes from the shared buntOS desktop and is part of the desktop on this tablet. It is checked by end-to-end tests that drive real apps (Calculator, Text Editor, Firefox, System Monitor) in QEMU.

## What works

These were tested on the device.

| Area | State |
|---|---|
| Boot | The stock bootloader (LK) boots mainline Linux 7.2.12 from slot `_b`. The root file system (btrfs) is on a new partition in the internal UFS storage, and Android stays on slot `_a`. |
| Display | The 2944×1840 dual-DSI panel with DSC runs through mediatek-drm at 120 Hz by default, or at 144, 60 or 30 Hz chosen in Settings, with backlight control. |
| GPU | Mali-G615 MC6 runs on panthor with Mesa 26.3, and the compositor draws with GLES. A GPU clock policy keeps everyday work at or below 542 MHz, where the GPU supply stays quiet. The cap lifts for GPU-bound work. |
| Input | Touchscreen and pogo-pin keyboard cover. Its touchpad does tap to click and two-finger scrolling. The cover sensor, power key and volume keys work. The active pen (Lenovo Tab Pen Plus) reports position, pressure, tilt and hover at 120 Hz; a contributor checked it on the device. |
| Wireless | Wi-Fi works on 2.4 and 5 GHz (station mode, WPA2 and WPA3) through a new mt76 variant for the MT6897 connectivity subsystem. An outside contributor's patch speeds up downloads on networks with management frame protection (WPA3): from about 30 to 360 Mbit/s on their tablet. Bluetooth works with AirPods and a BLE keyboard. |
| Audio | The four speakers and the built-in microphone work through PipeWire. |
| Video | Hardware video decoding runs on the stock video firmware: a stateful V4L2 decoder for H.264, HEVC, VP9 and AV1 up to 4K, and a VA-API driver that lets Firefox play VP9 in hardware. 1440p60 plays through; 4K60 drops a few frames. |
| Camera | The front camera (SmartSens SC820CS) streams 1632×1224 at 30 fps through new sensor, seninf and camsv drivers and libcamera with its software ISP. Face unlock uses it on the lock screen. You add your face in System Settings › Users & Groups, and the first unlock after a restart still needs the password. `sudo` and administrator prompts also accept your face and fall back to the password when it does not match. |
| USB-C | The port is dual-role: it takes power and acts as a USB device with a computer or charger, and gives 5 V and acts as a USB host for a device that needs power. USB 3 (5 Gbit/s) works with the plug either way round. This unit has no PS5170 redriver; the SoC's USB/DP selector routes the lanes. DisplayPort Alt Mode drives an external monitor (checked at 1920×1080 60 Hz on four lanes), and System Settings › Displays arranges the screens and picks the main display. The external monitor has its own menu bar, and the Dock moves to whichever screen the pointer reaches the bottom edge of. |
| Power | USB-C charging, including PPS direct charging at about 40 W, and the battery gauge. The tablet keeps charging while asleep. Other power features that work: suspend-to-idle with wake by the power key or the RTC, a 10-second forced power-off, CPU idle states and thermal throttling. |
| Desktop | The buntOS compositor, shell, settings and on-screen keyboard run, with Korean input. So do the usual apps (Firefox, Files, Terminal and others). |

## Not done yet

- **Input and ports:**
  - Pen input on the desktop: the compositor does not use pen events yet. At 144 Hz the pen reports nothing, and this is a hardware limit rather than a driver bug: the pen controller needs a minimum time to process each pen scan, and at 144 Hz the panel changes frames faster than that. Other systems on this tablet have the same limit and work around it by running at 120 Hz while the pen is in use: the stock Lenovo software is reported to drop the display to 120 Hz when it detects the pen hovering, and on LineageOS the pen only works with the refresh rate set to 120 Hz. A buntOS fix would follow the same approach. An outside contributor's findings on the pen are in [docs/tb375fc/pen-investigation.md](docs/tb375fc/pen-investigation.md).
  - USB-C headphones. On an external monitor: mirroring, clamshell mode, the monitor's own touch screen, and refresh rates above 60 Hz (not tested: the test monitor offers 60 Hz only over USB-C).
- **Sensors and media:**
  - The rear camera and the fingerprint reader.
  - Auto-rotation and the ambient light sensor, which sit behind the SCP sensor hub.
- **Face unlock:**
  - Telling a real face from a photo or a screen: a photo of your own face can pass, so treat face unlock as a convenience, not as protection. In the owner's own tests it turned down a different person's face and a partly shown face nearly every time, said there was no face when none was in view, and said the room was too dark when it could not see the face well. No separate spoofing tests are planned.
- **Power:**
  - Turning the display off when idle.
  - Deeper sleep. Suspend-to-idle uses about 1.2 % of the battery per hour.
- **Distribution:** an installer and recovery tooling.

## Hardware

| Part | Details |
|---|---|
| SoC | MediaTek MT6897 (Dimensity 8300): 4× Cortex-A715 + 4× Cortex-A510, Mali-G615 MC6 |
| Memory and storage | 8 or 12 GB RAM, UFS |
| Display | Novatek NT36532 panel, 2944×1840, dual-DSI with DSC, 144/120/60/30 Hz |
| Power | MT6363, MT6368, MT6319 and MT6685 PMICs. The MT6375 is the charger and USB-C port controller. UPM6720 or NU2115 charge pumps and an MM8013 gauge complete it. |
| Wireless | connsys soc7_0 (MT7921 family) with MT6637 RF |
| Front camera | SmartSens SC820CS |
| Other | Four speaker amplifiers, two hall sensors and a UART pogo-pin keyboard |

The global model, the Lenovo Idea Tab Pro (TB373FU), uses the same hardware. Its device tree is here, but it has not been tested on that model.

## Repository layout

| Path | Contents |
|---|---|
| `kernel/tb375fc/` | The kernel on Linux 7.2.12: a queue of 217 patches, device trees, a config fragment and the build script |
| `bsp/lenovo-tb375fc/` | Boot images (boot, vendor_boot, init_boot, dtbo), the initramfs, the mkosi board profile, the Mesa, UPower, VA-API driver and libcamera packages, and firmware extraction |
| `docs/tb375fc/` | Design, bring-up checklist and notes on Wi-Fi, video decoding and the camera (in Korean), plus an outside contributor's pen findings (in English) |
| `comp/`, `shell/`, `settings/`, `face/`, … | The buntOS desktop. It is shared with the desktop line and merged into this repository. |

## Building

Builds run on Debian 13 arm64. The project uses a Lima VM on a Mac; see [docs/dev/environment.md](docs/dev/environment.md). Run these commands from the repository root inside that machine:

1. Kernel package: `kernel/tb375fc/build.sh image`
2. Mesa 26.3 package: `bsp/lenovo-tb375fc/mesa/build.sh`
3. UPower package: `bsp/lenovo-tb375fc/upower/build.sh`
4. VA-API driver package: `bsp/lenovo-tb375fc/vaapi/build.sh`
5. libcamera package: `bsp/lenovo-tb375fc/libcamera/build.sh`
6. Root file system: `tools/image/build.sh lenovo-tb375fc`. This needs about 30 GB of free disk on the host and produces `buntos.root-arm64.raw`. It also builds the face unlock engine and fetches its two models from OpenCV Zoo, checking their SHA-256.
7. Boot images and initramfs: `bsp/lenovo-tb375fc/initramfs/mkinitramfs.sh` and `bsp/lenovo-tb375fc/boot/mkimages.sh`

Details are in [kernel/tb375fc/README.md](kernel/tb375fc/README.md) and [bsp/lenovo-tb375fc/README.md](bsp/lenovo-tb375fc/README.md), in Korean.

## Installing

There is no installer yet. The steps the project followed, in order, are in [docs/tb375fc/bringup-checklist.md](docs/tb375fc/bringup-checklist.md), in Korean:

1. Back up every partition and keep a way back. Use SP Flash Tool with the authorized DA from the stock firmware package.
2. Unlock the bootloader. The known route uses a development LK image of unknown origin that was reported on XDA. This project does not distribute it and cannot vouch for it.
3. Make a root partition (`buntos`) out of `userdata` and write the root file system to it.
4. Flash the boot images to the spare slot `_b`. Android stays on slot `_a` as the way back.
5. Extract the firmware from your own device with `bsp/lenovo-tb375fc/firmware/extract.sh`.

> [!CAUTION]
> Images built from this repository are development images.
> - If the root file system cannot be mounted, the initramfs opens a root shell without a password on the screen and over USB.
> - The kernel options `buntos.usbdebug=1` and `buntos.telnet=1` open more of them.
>
> Do not use these images on a device that holds data you need to protect.

## Making apps for buntOS

If you write or package apps for buntOS, see [docs/dev/app-development.md](docs/dev/app-development.md), in Korean. It covers what apps can rely on and what to watch for: Wayland only (there is no XWayland), the app ID and the `.desktop` file, how ⌘ shortcuts reach apps as their Ctrl shortcuts, text-input-v3 for Korean input and the on-screen keyboard, touch and the pen, the clipboard, notifications and portals, accessibility for the AI agent, and the package formats and architectures, with notes for this tablet.

## Upstream Linux kernel

The patches are written so that they can go upstream. More will be sent after device testing.

Merged upstream:
- `regulator: mt6363: Fix the registers of the VSRAM CPU and APU LDOs` ([8aed8b66751e](https://github.com/torvalds/linux/commit/8aed8b66751e006589b6a9474af757d1ba04a857), 2026-11-01): in mainline for Linux 7.4, and in the 7.3-stable review queue. The enable and low-power bits of the VSRAM CPUB, CPUM, CPUL and APU LDOs pointed at the BUCK1 group, so switching one of these LDOs switched VS1 instead.

## Contributing

Contributions are accepted under the Developer Certificate of Origin; see [CONTRIBUTING.md](CONTRIBUTING.md).

## License

The repository follows [REUSE](https://reuse.software/). Each file carries SPDX headers or is covered by [REUSE.toml](REUSE.toml), and the license texts are in [LICENSES/](LICENSES/).

| Part | License |
|---|---|
| buntOS desktop components | GPL-3.0-or-later |
| Kernel patches | The license of the kernel files they change, mostly GPL-2.0-only (see REUSE.toml) |
| Device trees | GPL-2.0-only OR BSD-2-Clause |
| Documentation and screenshots | CC-BY-SA-4.0 |

## Acknowledgements

This work builds on others:
- the Linux kernel and MediaTek upstream developers
- Mesa (Panfrost) and panthor
- Smithay, Debian and mt76
- libcamera, and OpenCV with the YuNet and SFace models from OpenCV Zoo
- OnePlus, OPPO and Motorola, who published their MT6897 kernel sources under the GPL
- the XDA community for its unlock reports
- [u0n0u/tb375fc-linux](https://github.com/u0n0u/tb375fc-linux), another mainline port of this tablet

## Disclaimer

This is an unofficial project. It is not affiliated with or endorsed by Lenovo, MediaTek, Apple, or the makers of the apps shown in the screenshots. Product names, app names and icons belong to their owners. The UI follows macOS conventions but uses its own artwork.

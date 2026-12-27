# geekmagic-tokens

Rust firmware that turns a GeekMagic SmallTV Pro into a standalone Codex and Claude Code usage display. It joins Wi‑Fi, keeps its own Codex and Claude logins, and polls the 5-hour session and weekly limits (Codex every minute, Claude every 5 minutes). No computer is needed once it is set up.

![Codex screen](docs/screen.png)

- Bars show percent used, with a reset countdown in the corner (`3h 20m`, `4d 1h`).
- Tap the top of the case to switch between the Codex and Claude Code screens.
- The footer shows the device IP, or `Updated Xm ago` once the last reading is more than 3 minutes old (7 for Claude).

## Hardware

SmallTV Pro (ESP32, 8 MB flash, 240×240 ST7789, capacitive touch pad on the top). USB‑C is power only; the serial port is a UART header inside the case, needed only for recovery.

| GPIO | Use |
|---|---|
| 18, 23 | SPI clock, MOSI |
| 3 | Display chip select (also UART0 RX, so serial input stops once the display starts) |
| 2, 4 | Display DC, reset |
| 21 | Backlight |
| 32 (T9) | Touch pad |

Some board revisions wire the display to HSPI (clock 14, MOSI 13). If the panel stays blank after flashing, change those two pins in `src/main.rs`.

## Setup

One-time host setup installs the Xtensa Rust toolchain and `espflash`. Install CMake as well, since the build compiles Mbed TLS with certificate date validation enabled.

```sh
./setup.sh
```

Then create `.env` (gitignored, since the values end up in the firmware):

```sh
WIFI_SSID=your-network
WIFI_PASS=your-password
WIFI_SSID_2=other-network   # optional second network
WIFI_PASS_2=other-password
DEVICE_TOKEN=$(openssl rand -hex 16)   # paste the generated value
```

With two networks, the device joins the stronger one it can see at boot, alternating if a join fails. After 3 failed rejoins following a drop, it switches to the other one. `/status` shows which network it is on. Changing networks needs a rebuild and OTA push, but the Codex and Claude logins survive it because they live in NVS.

`DEVICE_TOKEN` protects endpoints that change the device. Use the same token as the installed firmware when updating over Wi-Fi. The local API uses plain HTTP, so run it on a trusted network.

## Installing

If the device already runs GeekMagic Tokens, build and send the app image over Wi-Fi:

```sh
./ota.sh <device-ip>    # defaults to 10.0.3.250
```

Set `GEEKMAGIC_ENV_FILE` to load settings from another checkout. Use `./ota.sh --build-only` to produce `dist/geekmagic-tokens.bin` without uploading it. That file is an app image. It uses the existing ESP-IDF bootloader and a partition table with two OTA slots. Keep a recovery image and the board's UART connection available for the first migration flash.

The firmware checks the uploaded image before selecting the inactive slot. The display shows the device IP again after it boots and reconnects.

## Signing in to Codex

The device needs its own Codex login. Don't copy your laptop's `~/.codex/auth.json`: OpenAI rotates refresh tokens on every refresh, so two holders of one login keep signing each other out.

```sh
CODEX_HOME=.device-auth codex login --device-auth   # approve the code at auth.openai.com/codex/device
. ./.env
curl -H "X-Device-Token: $DEVICE_TOKEN" --data-binary @.device-auth/auth.json http://10.0.3.250/auth
rm .device-auth/auth.json   # the device rotates the token straight away, so this copy is dead
```

The device stores the refresh token in NVS, refreshes it itself, and saves each new one before using it. Repeat these steps if the screen says `Sign in again`.

## Signing in to Claude

The device reads the same numbers as Claude Code's `/usage`, from its own token:

```sh
scripts/claude-login.sh   # prints a sign-in link, asks for the code#state, checks the token
. ./.env
curl -H "X-Device-Token: $DEVICE_TOKEN" --data-binary @.device-auth/claude.json http://10.0.3.250/auth/claude
```

The script mints a 1-year access token with only the `user:profile` scope, so it can read usage but can't run models. The device never refreshes it: Claude's refresh chain expires about 30 days after sign-in, and a refresh would swap the 1-year token for an 8-hour one. Run the script again once a year, or when the Claude screen says `Sign in again`. The recipe comes from [claude-usage-epaper](https://github.com/Pharkie/claude-usage-epaper).

## Endpoints

| Method and path | Token | What it does |
|---|---|---|
| `GET /status` | no | Uptime, redraw age, latest and maximum redraw duration, Wi-Fi network and attempts, touch samples, brightness, reset reason, OTA slot offset, clock sync, and provider status |
| `GET /debug/screen.bmp` | no | Renders what the panel currently shows |
| `POST /update` | yes | Raw app image (body) → OTA write and reboot |
| `POST /auth` | yes | Codex `auth.json` (body) → stored in NVS, polls immediately |
| `POST /auth/claude` | yes | `.device-auth/claude.json` (body) → access token stored in NVS, polls immediately |
| `POST /debug/brightness?percent=N` | yes | Overrides the backlight; `percent=0` goes back to the day/night schedule |
| `POST /debug/pause?secs=N&age=S` | yes | Pauses polling and ages the last readings for stale-screen checks |
| `POST /debug/drop?secs=N` | yes | Drops Wi‑Fi and holds off reconnecting for N seconds |

Send the token as `X-Device-Token: $DEVICE_TOKEN`. The TV accepts two simultaneous HTTP connections. A second POST while another write is in progress returns HTTP 503. Wait for the first operation to finish before retrying.

## How it works

```mermaid
flowchart LR
    T[Touch] --> D[Display and backlight]
    W[Wi-Fi and TCP/IP] --> H[HTTP API]
    W --> P[Provider polling]
    H --> S[NVS and OTA flash]
    P --> S
    P --> D
    P --> TLS[Verified HTTPS]
```

The firmware uses `esp-hal` for hardware, `esp-radio` and `esp-rtos` for Wi-Fi, and Embassy for application tasks and TCP/IP. The display renders only the elements that overlap each eight-row strip. It yields to network tasks between strips and defers TLS work until the frame is complete. The maximum redraw time in `/status` covers all frames since boot and excludes time waiting for a tap to be detected.

The `max HTTPS poll` field in `/status` measures the longest time an HTTPS request ran without yielding to the shared executor since boot. During that interval the local HTTP server may be slow to respond.

The poller waits for network time so Mbed TLS can check certificate dates. It polls Codex every minute and Claude every five minutes, one at a time. Credentials are stored in the existing NVS partition. Codex's account and rotated refresh token are stored together after the first refresh. Reauthorize if you switch back to the old firmware after token rotation.

The backlight runs at 70% during the day and 10% from 22:00 to 07:00 Singapore time. The screen redraws when it switches, on a poll or an IP change, and at least every 30 seconds.

Both quota endpoints are internal (ChatGPT's and Anthropic's) and could change without notice. If it does, `/status` will show the parse or HTTP error.

## Testing

Run the touch detection tests on the host with `rustc +stable --edition 2024 --test src/touch/button.rs -o target/button-tests && target/button-tests` after building the firmware. On the TV, compare the touch range and press count in `/status` before and after tapping the case. A held finger should count once.

## Logos

`assets/codex.raw` and `assets/claude-code.raw` are 32×32 big-endian RGB565 images drawn on black, generated from the SVGs next to them (from [Lobe Icons](https://github.com/lobehub/lobe-icons)):

```sh
swift scripts/logo.swift assets/codex.svg 32 assets/codex.raw preview.png
```

## Recovery

If OTA is unreachable, use the UART header inside the case with a USB serial adapter. Hold GPIO0 low at power-on to enter the ROM bootloader. Restore your known-good image using the flash offsets for its partition layout. The USB-C port only supplies power.

To go back to stock, the vendor image is `firmware/PRO_V3.3.75EN` in [GeekMagicClock/smalltv-pro](https://github.com/GeekMagicClock/smalltv-pro); check it against the published MD5 before flashing.

## Troubleshooting

- **Xtensa LLVM crash deserializing JSON:** use `f64`, not `f32`, for floats.

# Native macOS on Galaxy S24 Ultra (`engine=ikernel`)

Validation status: **host-tested only (not phone-booted)**. Existing Galaxy S24 Ultra iOS 27 defaults, hosted XNU
behavior, the 55 C battery safeguard + latched 60% CPU cap, and the Volume Up + Volume Down return path to One UI are
unchanged.

## 1. Architecture

OneiOS's `ikernel` engine (`engine=ikernel`, `runtime/xnuhost/src/ikernel_host/`) can boot an arm64 macOS root
alongside or independently of an iOS 27 image set on the Galaxy S24 Ultra (`SM-S928`, `SM8650`, Adreno 750,
`1440x3120` 120 Hz panel):

- **OS detection (`options::detect_guest_os`):** controlled by `ikernel-os=auto|ios|macos` (default `auto`). Under
  `auto`, `xnuhost` inspects `<ikernel-root>/System/Library/CoreServices/SystemVersion.plist` for
  `<string>macOS</string>` or `<ikernel-root>/System/Library/Caches/idroid/identity` for `machine=Mac`. Any other root
  defaults to iOS with zero changes to existing S24 Ultra iOS 27 behavior.
- **Standalone preflight (`oneios_switch.sh`):** when `engine=ikernel` and `ikernel-root` in `config/xnuhost.conf`
  points to an existing macOS root (`SystemVersion.plist` containing `<string>macOS</string>`), `stage_checks()`
  allows switching without requiring a hosted iOS `image/` directory, while still verifying the staged runtime
  (`xnuhost`, `bin/ikernel`, `bin/ikernel-gpuhost`) and running `ikernel --root DIR --check-root`.
- **Bridges kept vs skipped:** macOS sessions keep `NetUplink` (Wi-Fi / `en0`), `oneios-audio` (48 kHz stereo S16 +
  `IDVL`), `panel` (touch + external USB/BT HID), Bluetooth, brightness, battery, VideoToolbox codec, zero-copy
  `@oneios-scanout`, thermal monitoring (including the 55 C battery safeguard + latched 60% CPU ceiling), and the
  return guard. iOS-only bridges (`sapd`, `baseband`, `carplay`, `haptic`, `mic`, `camera`, `gnss`, `torch`, S Pen,
  and iOS sensor hub) are skipped automatically.
- **macOS rendering environment:** `xnuhost` passes macOS WindowServer / CoreAnimation environment overrides to
  `ikernel` via `--guest-env`:
  - `RB_DISABLE_GPU=1`
  - `CA_DISABLE_COMPUTE_BLUR=1`
  - `CA_DISABLE_BACKDROP_COMPUTE=1`
  - `CA_DISABLE_COMPUTE_COPY_BASE_MIP=1`
  - `CA_DISABLE_COMPUTE_DOWNSAMPLE_BLUR=1`
  iOS-only flags (`CA_DISABLE_PRECOMPILED_PIPELINES`, `CA_DISABLE_COMPRESSED_CG_IMAGES`, `CA_VIBRANT_CLAMP_LIMIT`)
  are omitted. Software cursor rendering (`CAUseSWCursor=true`) is configured inside the prepared macOS root.

## 2. S24 Ultra Landscape DRM Takeover

The Galaxy S24 Ultra panel scans in portrait (`1440x3120` @ 120 Hz). For macOS (`GuestOs::MacOs`), `xnuhost`'s
`guest_display_plan()` automatically selects landscape geometry without changing iOS's `PanelRotate::turn()`:

- **Scanout rotation:** portrait KMS modes (`kms_w < kms_h`) default to `--scanout-turn 270` (zero-copy single-pass
  GPU rotation in `ikernel-gpuhost` / `reims-vgpu`), giving a `3120x1440` physical landscape orientation. Explicit
  `panel-rotate=90`, `panel-rotate=270`, or `panel-rotate=0` (`panel-rotate=off`) are honored.
- **Desktop geometry and HiDPI scaling:** default macOS width is capped at `<= 2560` while preserving the physical
  aspect ratio rounded to an even pixel count:
  - Galaxy S24 Ultra (`1440x3120` -> `3120x1440` rotated) resolves to **`2560x1182@416`** (`1280x591` logical 2x
    HiDPI desktop).
  - `ikernel-gpuhost` receives `--mode 2560x1182 --scanout-turn 270`.
  - `ikernel` receives `--panel 2560x1182@416 --touch-rotate 270`.
  - Override resolution with `ikernel-panel=WxH` (`320..=7680` x `240..=4320`, or `auto`) and density with
    `ikernel-ppi=N` (`120..=1000`).

## 3. Input: Touchscreen Trackpad and USB/Bluetooth Keyboard & Mouse

### Touchscreen (`ikernel-input=auto|trackpad|touch-mouse`)

- **`auto` / `trackpad` (default on macOS):** `xnuhost` encodes touchscreen contacts as `IDTP` (`wire::trackpad`) and
  passes `--touch-rotate 270` to `ikernel`. The phone screen acts as a landscape relative trackpad:
  - 1-finger slide: move pointer
  - 1-finger tap: left click (quick tap-and-hold drags)
  - 2-finger tap: right click
  - 2-finger slide: scroll
- **`touch-mouse`:** `xnuhost` rotates finger 0 coordinates directly into landscape space and sends `IDPT` absolute
  pointer events (`wire::pointer(buttons, true, x, y)`), allowing direct tap-and-drag at the touched screen position.

### External USB & Bluetooth Keyboard and Mouse (`ikernel_host/hid.rs`)

When booting macOS, `xnuhost` spawns an event-driven `inotify` + `poll` HID forwarder (`xh-ik-hid`) over `/dev/input`:

- **Keyboards:** genuine external keyboards advertising full QWERTY (`KEY_A`..`KEY_Z` + `KEY_ENTER`) translate Linux
  evdev keycodes into USB HID Usage Page `0x07` (`wire::PAGE_KEYBOARD`) `IDKY` records (letters, digits, modifiers
  including Left/Right Command, function keys F1-F12, navigation, arrows, punctuation, keypad).
- **Relative mice:** devices advertising `EV_REL` `REL_X` + `REL_Y` and `BTN_LEFT` emit `IDPT` relative pointer records
  (`buttons` mask for Left/Right/Middle/Side/Extra) and `IDCR` vertical/horizontal wheel records (`wire::wheel_xy`).
- **Safe-return invariant:** `hid.rs` NEVER calls `EVIOCGRAB`, NEVER opens `/dev/input/event0`, `event2`, or `event4`,
  NEVER opens built-in phone key/touch/stylus nodes (`gpio-keys`, `pmic_pwrkey`, `sec_key`, `sec_touchscreen`,
  `sec_e-pen`), and rejects any device advertising `KEY_POWER`/`KEY_VOLUMEUP`/`KEY_VOLUMEDOWN` without full QWERTY.
  Holding Volume Up + Volume Down for 3 s always returns to One UI.

## 4. Preparing, Staging, and Switching

1. Prepare and stage a macOS root on the phone:
   ```sh
   oneios-tool phone ikernel prepare-macos
   ```
   (Stage the updated runtime containing `xnuhost`, `ikernel`, and `ikernel-gpuhost` first.)
2. Point the mutable session config (`/data/local/tmp/oneios/config/xnuhost.conf`) at the macOS root:
   ```sh
   oneios-tool phone conf set engine ikernel
   oneios-tool phone conf set ikernel-root /data/ikernel-macos-root
   ```
   Optional overrides:
   ```sh
   oneios-tool phone conf set ikernel-panel 2560x1182
   oneios-tool phone conf set ikernel-ppi 416
   oneios-tool phone conf set ikernel-input trackpad
   ```
3. Run preflight and switch:
   ```sh
   oneios-tool phone switch
   ```
   Expected log line in `xnuhost.log`:
   ```text
   ikernel: guest OS macOS, desktop 2560x1182@416, scanout-turn 270
   ```
4. Return to One UI by holding **Volume Up + Volume Down for 3 s** (or `oneios-tool phone return`).
5. Switch back to iOS 27:
   ```sh
   oneios-tool phone conf unset ikernel-root
   ```
   (Unset `ikernel-os`, `ikernel-panel`, or `ikernel-input` too if you customized them.)

### 4.1 Setting up on the phone (OneOS app, OneMacOS)

The OneOS app's OneMacOS page sets macOS up on the phone with no computer. Its root verb `prepare-macos` runs
`oneios-tool phone ikernel prepare-macos --local "$STAGE"` with the staged runtime's `bin/oneios-tool`. That
downloads the four IPSW members with `remotezip`, needs 65 GB free on `/data`, and builds
`$STAGE/ikernel-macos-root`. The iOS `ikernel-root` and `image/` stay as they are.

- A release runtime has no `bin/fwprep`. When neither `$STAGE/runtime/bin/fwprep` nor
  `/data/local/tmp/oneios/ikernel/bin/fwprep` exists, the script runs the Rust fwprep inside the runtime's tool
  (`oneios-tool fwprep install|job|registry ...`, a hidden subcommand). A runtime tool without that subcommand is
  refused with "update the runtime".
- `--local` passes the script's `@@STEP` lines straight to its output, so the app shows each step while the
  download and fwprep run.
- macOS needs the runtime's `lib/guest-mac/` with `reims-graphics.bundle` (GPU), `iDroidAudio.driver` (sound) and
  `idroid-dns` (name lookup). `idroid-mac-input` is optional. They build only on a macOS host, so a Linux-only
  runtime has none. Before it downloads anything, `prepare-macos` refuses such a runtime and names the missing
  parts. `--guest-mac DIR` from a computer needs the same three. The release job runs
  `.github/scripts/check-mac-guest.sh` on the package: a missing part is a warning and a line in the job summary,
  and with `ONEIOS_REQUIRE_MAC_GUEST=1` it fails the job.

## 5. Safety and Validation Notes

- **55 C battery safeguard:** unchanged in `oneios_switch.sh --cpu-cap`; battery >= 55 C latches the 60% CPU cap and
  requests return to One UI on every device.
- **Host-tested only:** verified with Rust unit tests (`cargo test -p xnuhost --lib config::`, `ikernel_host::`) and
  shell preflight/thermal regression tests (`runtime/scripts/test-cpu-cap.sh`); not yet booted on a physical phone.

# Riley's Phone Manager

![Riley's Phone Manager banner](assets/banner.png)

Riley's Phone Manager is Riley's Android phone manager for Linux. It is shared
so other people and their agents can use it and contribute improvements,
including support for other desktop environments.

`phone` is a host-side Linux Rust TUI and CLI for managing standardized ADB
phone workflows. It uses scrcpy for physical mirroring and isolated Android
virtual displays, and it discovers devices, app labels, launchers, displays,
and capabilities at runtime. App launches default to `Launch without system UI`,
which keeps the virtual display focused on the selected app without its
added home and navigation UI.

## Commands

```text
phone                         Open the TUI
phone devices                 List ADB devices
phone screen|mirror           Mirror the physical/default display
phone home                    Open the phone's HOME app in a virtual display
phone starrail                Launch a configured app using its saved mode
phone walmart                 Launch Walmart with its embedded app defaults
phone chatgpt                 Launch ChatGPT with its embedded app defaults
phone ?prefix                 Use scrcpy-compatible app-name matching
phone --phone starrail        Launch an app on the physical display
phone cleanup                 Clean up phone-managed virtual displays
phone sync                    Sync apps and icons from all ready phones
phone reboot [MODE]            Restart normally, or into recovery/bootloader
phone shutdown                Request a phone shutdown
phone install app.apk         Scan and install an APK
phone update app.apk          Scan and update an APK
phone uninstall <package>     Uninstall a package
phone clear-data <package>    Clear package data
phone permissions <package>  Inspect package permissions
phone grant <package> <perm>  Grant one permission
phone revoke <package> <perm> Revoke one permission
```

`phone reboot` defaults to normal mode. `MODE` can be `normal`, `recovery`, or
`bootloader`. CLI power commands ask for confirmation; pressing Enter accepts
the default Yes. They return after ADB accepts the request. Add
`--serial SERIAL` to target a particular device.

## TUI controls

The TUI is keyboard navigable without mnemonic shortcuts:

- `←`/`→` moves between Launcher, App Management, Power, and Settings.
- `Tab`/`Shift-Tab` switches between the data and action panes on pane-based
  screens.
- `↑`/`↓` selects apps, actions, settings, or setting values.
- `Enter` opens Settings from the tab bar, opens the action pane, or activates
  the selected action/value. Power opens as a single action list.
- `Esc` returns from an action pane or exits from the data pane and Power;
  `Ctrl-C` exits immediately. `F5` refreshes apps, or checks the selected phone
  from Power. `F6` syncs app shortcuts to the desktop menu.

The TUI opens immediately with placeholders while local configuration, device,
and app discovery finish in the background.

The Power tab shows the selected phone's name and serial suffix, with actions to
restart normally, restart to recovery, restart to bootloader, or shut down.
Power confirmations start on Yes; `Esc` cancels. After confirmation, the TUI
shows a bouncing marker while it waits for the selected serial. A normal restart
waits up to three minutes for ADB to disconnect and reconnect. Shutdown, recovery,
and bootloader requests wait up to 30 seconds for ADB to disconnect; that does
not verify the phone's final power state or boot destination. `F5` checks the
selected phone again. A fully powered-off phone cannot be woken through ADB.

On Launcher, select an app, move to the action pane, and choose `Settings`.
The right pane becomes that app's settings editor while the selected app stays
locked. `Esc` backs from values to rows and then returns to Launcher actions.
App settings use embedded per-app defaults where provided, then inherit global
values for fields without a packaged default. Explicit app values take
precedence. `Use app default` returns a field to its packaged value; `Use global`
explicitly bypasses a packaged value. Custom app rows are bold. Changes save
immediately.

Embedded app defaults live in `defaults/app-settings/<package-id>.toml` and are
baked into the program at build time. Any package with a file there gets those
defaults; apps without a file continue to use global settings. User app settings
remain under `~/.config/phone/apps/` and can override each packaged field.

Both Settings editors include `Video: max FPS` with presets of 15, 30, 45, 60,
90, and 120 FPS. The global default is 60 FPS; an app can override it or use
`Use global` to inherit the current global value.

Both Settings editors also include `Host: process nice` with increments of 0,
2, 4, 8, and 12. The global default is +4; an app can override it or use
`Use global`. These increments apply to the host scrcpy process and never
request a higher CPU priority.

`Display/window size` sets the Android virtual display and the scrcpy window
to matching dimensions. Its presets are 1280×720, 1600×900, and 1920×1080 in
landscape, plus 720×1280, 900×1600, and 1080×1920 in portrait. `Custom size…`
accepts a `WIDTHxHEIGHT` pair. In app settings, `Use global` inherits the
global size and `Default` restores the built-in 1920×1080 virtual-display
dimensions with scrcpy's automatic window sizing.

`Display: over-resolution` doubles only the virtual-display width and height;
the scrcpy window stays at the selected base size. `Display: override DPI`
uses a selected final density for the virtual display. When enabled, its
`Display: DPI` picker offers 120, 160, 240, 320, 420, and 480 DPI; 420 DPI is
selected by default. App settings can choose their own density or use the
global selection. Physical-screen app launches and phone mirroring ignore
these virtual-display size settings and saved scaling toggles. Explicit
`--overres` and `--oversize` flags remain invalid with physical-screen launches
and mirroring.

`Video: bitrate` offers `scrcpy default`, 2, 4, 8, and 16 Mbps. An app can use
`scrcpy default` explicitly, even when the global bitrate is set, or use
`Use global` to inherit the global choice. Saved custom rates outside these
presets migrate to `scrcpy default`.

Launcher provides `Launch using app setting`, `Launch without system UI`, and
`Launch with system UI` actions. `Launch without system UI` hides virtual
display system decorations, including Android's added home and navigation UI;
`Launch with system UI` keeps that system UI available around the selected app.
An asterisk marks the system-UI option for apps known to have UI issues when it
is enabled. Star Rail and Discord are currently marked. The saved `Launch: system UI`
setting defaults globally to `Launch without system UI` and can be overridden
per app. The explicit `phone home` command continues to open the decorated
Android HOME app.

The first Launcher row, `Control phone`, opens an interactive scrcpy mirror of
the current phone without requiring an app selection. The TUI uses the device
selected by `--serial`, or the first ready phone when no serial is supplied.
The mirror opens detached so the TUI remains available.

Press `F6` to sync launchable user apps from the selected phone into a dedicated
folder directly under `Applications`, named `Riley's phone - {phone name}`. The
`phone sync` command does the same for all ready phones, or one phone when used
with `--serial SERIAL`. Each shortcut is pinned to its phone and uses the app's
saved settings, falling back to global defaults. Sync reads the current app
inventory and removes stale generated shortcuts only from that phone's folder.
The normal `./sync.sh` build and install waits for a quiet sync attempt after
installing; a missing phone or failed sync does not fail the build.

Desktop app icons use icons extracted from installed Android packages when
available. Curated package SVG fallbacks live in `.icons/fallback/` and are
copied into `~/.config/phone/icons/fallback/` during installation. Extracted
icons and their version cache live in `~/.config/phone/icons/ripped/`; neither
is removed by uninstall. Set `XDG_CONFIG_HOME` to use a different settings
directory.

The Settings screen edits global defaults and no longer has a scope selector.
Use `←`/`→` to select top-level tabs; Settings opens only after `Enter`, and
`Esc` cancels a pending Settings selection. Once inside Settings, use `←`/`→`
on a simple setting to change it inline. `Enter` opens the value list for
explicit selection, and `Esc` backs from the editor to the tab bar; then
`←`/`→` changes the top-level screen. Text prompts support `←`/`→`,
`Home`, `End`, Backspace, and Delete. Power confirmations default to `Yes`;
other confirmation dialogs default to `No` and use the same arrow/Enter controls.

## Build and install

The host needs `adb`, `scrcpy`, Docker, and `apksigner` on `PATH`. `aapt` is
optional and adds permission metadata to APK summaries. Signature verification
is fail-closed; a missing verifier blocks an install or APK check.

The build runs in Docker. It resolves dependencies during the build; `Cargo.lock`
is not tracked, so dependency versions can change over time. The provided
desktop integration targets KDE. Contributions for other desktops are welcome.

Install the dependencies above, then run this command from the project folder:

```bash
./sync.sh
```

The available build and removal commands are:

```bash
./sync.sh --test
./sync.sh
./sync.sh --uninstall
```

The normal sync installs `phone` into `~/.local/bin` and a KDE application
entry. Runtime configuration lives under `~/.config/phone`; the manager does
not persist detached launch/session records.

APK checks are local-only in v1. They use APK metadata/signature inspection and
a short-lived ClamAV Docker container. APK contents are never uploaded by the
manager.

## Contributing

Issues and pull requests are welcome from people and their agents. If you use a
different Linux desktop, contributions that improve support for it are welcome.
See [CONTRIBUTING.md](CONTRIBUTING.md) for the development workflow.

## License

[MIT](LICENSE)

# Window_tool

A small Windows app that waits for selected programs to start and moves them to a chosen monitor, either maximized or borderless fullscreen.

## Features

- Any number of programs
- Choice of monitor and delay before moving
- Per-program “bez okvira” (borderless) option
- Lives in the system tray and can start with Windows

## Installation

Requires Windows and [Rust](https://rustup.rs).

```
cargo build --release
```

The program is at `target\release\prozorko.exe`. Move it to a permanent folder before enabling “Pali se uz Windows” (Start with Windows).

## Usage

The interface is in Serbian. Closing the window (X) hides it to the tray. Left-click the tray icon to open it; right-click and choose “Ugasi” (Quit) to exit.
Settings are stored in `%APPDATA%\Prozorko\config.txt`.

## Notes

- If a target program runs as administrator, Prozorko must too.
- Games in exclusive fullscreen mode may not respond.

## License

MIT

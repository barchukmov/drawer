# langswap

A tiny Windows tray app that fixes text typed in the wrong keyboard layout.

Typed `akuo` when you meant `שלום`? Select it and press the shortcut — langswap
retypes it on the other layout (Hebrew ⇄ English). A second shortcut flips text
typed with Caps Lock on by mistake.

langswap is a vibecoded, modern replacement for [LangOver](https://langover.com/).
Issues and suggestions are welcome — [open an issue](https://github.com/barchukmov/langswap/issues).

## Shortcuts

| Shortcut | Does |
| --- | --- |
| `Ctrl+Shift+F10` | Swap the selected text to the other language's layout |
| `Ctrl+Shift+F11` | Swap the selected text's Caps Lock state |

Both can be changed in **Settings** (double-click the tray icon, or right-click → Settings…).

## How it works

langswap copies the selection, maps each character through the keyboard layouts,
pastes the result, and then restores your clipboard. Some apps are slow to copy or
paste; the timings in Settings control how long langswap waits. **Calibrate timings…**
in the tray menu measures them for the app you're using.

Settings are saved to `langswap.ini` next to the exe; a log goes to `langswap.log`.

## Build

Requires Rust (MSVC toolchain).

```powershell
cargo build --release
```

The exe is at `target\release\langswap.exe`. No installer — run it, and add it to
your Startup folder if you want it on login.

## License

[GPL-3.0](LICENSE)

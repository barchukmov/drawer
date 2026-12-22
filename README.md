# Drawer

*Formerly langswap.*

A tiny Windows tray app that fixes text typed in the wrong keyboard layout.

Typed `akuo` when you meant `שלום`? Select it and press the shortcut — Drawer
retypes it on the other layout (Hebrew ⇄ English). A second shortcut flips text
typed with Caps Lock on by mistake.

It also does OCR (snip any part of the screen, get the text on the clipboard),
cleans up messy text with a local or cloud LLM, and opens Terminal, Zed, 7-Zip or any
program, file or folder with a shortcut.

Drawer started as a vibecoded, modern replacement for [LangOver](https://langover.com/).
Issues and suggestions are welcome — [open an issue](https://github.com/barchukmov/drawer/issues).

## Install

Download from [Releases](https://github.com/barchukmov/drawer/releases):

- **`Drawer-<version>-setup.exe`** — installs for your user only (no admin prompt),
  adds a Start menu entry and, if you like, starts Drawer when you sign in. It can
  also install the optional helpers for you with winget: [Everything](https://www.voidtools.com/)
  (`Ctrl+Alt+F` and the spotlight search), [7-Zip](https://www.7-zip.org/) (`Ctrl+Alt+X`),
  [Windows Terminal](https://aka.ms/terminal) (`Ctrl+Alt+T`), [llama.cpp](https://github.com/ggml-org/llama.cpp)
  and a small local model (Qwen2.5 1.5B, about 1.1 GB) for offline text cleanup.
- **`Drawer-<version>-portable.zip`** — just `drawer.exe`; unzip anywhere and run it.
  Settings are saved next to the exe.

Running Drawer yourself opens Settings; at sign-in it starts quietly in the tray
(`drawer.exe --background`).

## Shortcuts

| Shortcut | Does |
| --- | --- |
| `Ctrl+Shift+F10` | Swap the selected text to the other language's layout |
| `Ctrl+Shift+F11` | Swap the selected text's Caps Lock state |
| `Ctrl+Alt+C` | Clean up the selected text in place (fillers, typos, punctuation) |
| `Ctrl+Alt+O` | Snip a screen region → OCR → text on the clipboard |
| `Ctrl+Alt+P` | Same, then clean the text up |
| `Ctrl+Alt+S` | Capture the screen: drag a rectangle, or Ctrl+click a window → picture on the clipboard |
| `Ctrl+Alt+D` | [Dictate](#dictation): press, talk, press again (or hold it while you talk) → text pasted and copied |
| `Ctrl+Alt+T` | Windows Terminal in the active Explorer folder (off in After Effects, which has its own `Ctrl+Alt+T`) |
| `Ctrl+Alt+Z` | [Zed](https://zed.dev/) with the files selected in Explorer, or its folder |
| `Ctrl+Alt+F` | Open [Everything](https://www.voidtools.com/) (an ordinary program shortcut) |
| `Ctrl+Alt+X` | 7-Zip: extract the selected archives in Explorer into `<name>\`, or zip selected folders to `<name>.zip` |
| `Alt+Space` | Search window: apps, files, folders and Drawer's actions |
| `Ctrl+Alt+V` | Search window, on the clipboard history |

Search, the clipboard history and the dictations are the three modes of one window. The
clipboard and dictation ones have a preview of the selected item beside the list; search is
just the list, with a small thumbnail on images. Each shortcut opens its mode, switches to it if another is showing, and
closes the window if it shows that mode already; the tabs at the top switch too (the dictations
have no shortcut until you give *Dictation history* one). Each mode's own keys (Enter opens
or copies, Ctrl+P pins, and so on) work only while it shows.

All of them can be changed or turned off in **Settings** (double-click the tray icon,
or right-click → Settings…). The settings window is built with [GPUI](https://www.gpui.rs/)
and [gpui-kit](https://gpui-kit.com/), with a title bar modeled on [Zed](https://zed.dev/)'s; changes save as you make them. Click a shortcut
and press the new keys (Backspace turns it off). If an older AutoHotkey script still holds one of these
keys, quit it first or pick another shortcut. While Drawer is working the tray icon
turns orange; results and errors show as notifications. Opening something never waits for
that: programs start in the background, several at once if you like, and one that takes
long to appear doesn't take the focus from a window you've gone to meanwhile.

Any shortcut that works anywhere can be off while a given program is focused. Drawer lets go
of the keys there, so the program gets them itself.

**Settings → Search** has separate controls for search history. **Clear recent searches**
erases Up-arrow recall from `drawer-searches.txt`. **Reset all ranks** erases learned
query and item counts from `drawer-history.tsv`. Both files live beside the executable.
Use both controls to clear both records.

## OCR (Google Cloud Vision)

OCR uses Google Cloud Vision's `DOCUMENT_TEXT_DETECTION`, which reads typed and
handwritten English and Hebrew well.

1. In the [Google Cloud console](https://console.cloud.google.com/), create a project,
   enable the **Cloud Vision API**, and create an **API key** (APIs & Services →
   Credentials). Restricting the key to the Vision API is a good idea.
2. Paste it into Settings → OCR → *API key*.

**Cost:** the first 1,000 images a month are free; after that Google bills per
1,000 images. Google requires a billing account on the project even for the
free tier. Drawer counts its own calls in `drawer-usage.ini` and stops at the
monthly limit set in Settings (default 1,000) so you don't get billed by accident.
*OCR languages* (default `en,iw`) are hints; leave it empty to let Vision detect.

## Text cleanup

Cleanup runs locally by default, with no internet and no cost:

- **Local** — any small GGUF chat model served by llama.cpp's `llama-server.exe`.
  The default is FluidVoice's *Fluid-1.1 Pico* model with FluidVoice's own prompt
  (`%LOCALAPPDATA%\FluidVoice\FluidIntelligence\Models\fluid-1.1-pico-q4_k_m.gguf`,
  present if you use [FluidVoice](https://github.com/altic-dev/FluidVoice)).
  The installer can set both up for you. By hand: `winget install ggml.llamacpp`
  (Drawer finds `llama-server.exe` on PATH), or download llama.cpp's Windows CPU build from its
  [releases](https://github.com/ggml-org/llama.cpp/releases) (`llama-*-bin-win-cpu-x64.zip`),
  unzip it anywhere, and point Settings → *llama-server.exe* at it (or put it in a
  `llama\` folder next to `drawer.exe`). If the configured model isn't there, Drawer uses the
  first `.gguf` in a `models\` folder next to `drawer.exe`. Drawer starts the server hidden on first
  use (on `127.0.0.1:47611`), and stops it after 15 idle minutes and when it quits.
- **Cloud** — Gemini (`gemini-2.5-flash`) or Claude (`claude-haiku-5-5`) with an API
  key from [Google AI Studio](https://aistudio.google.com/apikey) or the
  [Anthropic Console](https://console.anthropic.com/).

*Cleanup engine* **auto** uses the local model, except text containing Hebrew goes to the
cloud when a cloud key is set (the small local model barely edits Hebrew). **local
model only** / **cloud only** force one.

**Licensing:** Drawer does not include any model or llama.cpp binary. FluidVoice's
model is licensed for personal, non-commercial use, so it's only used from your own
FluidVoice install. Don't redistribute it with Drawer.

API keys are stored in plain text in `drawer.ini`. They're masked in Settings and
never written to the log; keep the ini private.

## Clipboard history

Drawer keeps what you copy: text (with its formatting), links, colours, files and images.
`Ctrl+Alt+V` opens the search window on it (or the Clipboard tab), newest first under the pinned; Enter copies,
and Shift+Enter copies as plain text (for an image, the text in it, read with OCR). It never
pastes: that's Ctrl+V, where you want it.
It doesn't keep what password managers mark as private, nor the text Drawer itself
borrows the clipboard for. The history stays on this PC, unencrypted, in `clipboard\`
next to `drawer.exe`; Settings → Clipboard turns it off, sets how many copies to keep
(500 by default; images up to 1 GB in all) and clears it. Pinned copies are never dropped.

## Dictation

Press `Ctrl+Alt+D`, talk, and press it again; or hold it while you talk and let go. Esc
cancels. The recording is turned into text on this PC, cleaned up like any other text
(see *Text cleanup*), pasted into the window you're in when you stop, and left on the
clipboard, so it's in the clipboard history too. If you've gone to another window
by the time it's ready, it's only copied. If the clean-up fails you get the text as it was heard.
A dictation can be up to 10 minutes long.

**What it needs:** [FluidVoice](https://github.com/altic-dev/FluidVoice) installed, with its
*fluid-speech-mini* model downloaded in it. Drawer uses FluidVoice's speech engine
([parakeet.cpp](https://github.com/mudler/parakeet.cpp), MIT) and that model from where FluidVoice
puts them; neither comes with Drawer. Settings → Dictation takes other paths, and a
`parakeet\parakeet.dll` and a speech `.gguf` in `models\` next to `drawer.exe` are found too. The
engine runs on the processor in a process of its own, loads while you talk, and is stopped
after the same idle time as the cleanup model.

**Languages:** English and other European languages. **Not Hebrew**: the model has no Hebrew letters at all,
so Hebrew speech comes out as nothing or as nonsense in another alphabet.

**The dictation history** (search for *Dictation history*, or the Dictation tab) keeps each dictation's
raw and cleaned-up text and its recording, to copy, play or transcribe again. The recordings and texts
stay on this PC, **unencrypted**, in `dictation\` next to `drawer.exe`. Settings → Dictation sets
how many to keep (200) and clears them. Sound never leaves the PC; but if the cleanup engine is
set to the cloud, the *text* is sent to Gemini or Claude like any text you clean up. Turn off *Clean up
dictated text*, or choose *Local model only*, to keep that here too.

## Opening programs, zip and unzip

Terminal needs [Windows Terminal](https://aka.ms/terminal); the archive shortcut needs
[7-Zip](https://www.7-zip.org/). Paths to Everything, 7-Zip and Zed default to where they
install themselves and can be changed in Settings.

## How it works

Drawer copies the selection, maps each character through the keyboard layouts,
pastes the result, and then restores your clipboard. Some apps are slow to copy or
paste; the timings in Settings control how long Drawer waits. **Calibrate timings…**
in Settings measures them for the app you're using.

Settings are saved to `drawer.ini` next to the exe (an existing `langswap.ini` is read
the first time). Drawer writes diagnostics to `drawer.log`. Older versions logged
selected text during layout and Caps Lock conversions. Quit Drawer and delete the old
`drawer.log` beside the executable to remove those records.

Drawer releases the clipboard while cleanup runs. If the original window loses focus
before replacement, Drawer cancels the paste. A newer copy takes priority over restoring
an earlier clipboard snapshot. Clipboard checks are always on.

If history cannot be read, Drawer leaves the files in `clipboard\` intact for recovery.
Back up the folder before repairing a damaged `history.jsonl`. Unreferenced attachments
can remain after an interrupted write. The dictation history works the same way: a damaged
`dictation\history.jsonl` is left alone, with its recordings, until you repair or move it.

Pressing the OCR shortcut freezes the screen and dims it; drag over the text to read.
Esc, a right click, or pressing another Drawer shortcut cancels (and runs that one). Drawer reads the
pixels from its own capture, so the clipboard is only touched to hand you the text.

## Build

Requires Rust (MSVC toolchain) and the Visual Studio C++ build tools. gpui-kit needs
Rust 1.100 or newer; `rust-toolchain.toml` pins it, so rustup fetches it on first build.

```powershell
cargo build --release
```

Run `cargo test` for the ordinary suite. The four storage and rank regression tests
use disposable files and can be run separately with
`cargo test --test audit -- --ignored`.

The live tests use a real llama-server and the Vision API with a dummy key.

```powershell
$env:LANGSWAP_LLAMA_SERVER = 'C:\path\to\llama-server.exe'; cargo test -- --ignored --nocapture --test-threads 1
```

The exe is at `target\release\drawer.exe`. Settings shares the Search process and opens
on demand with `--settings`. Closing it releases the window and keeps Search ready. To build the installer and portable zip (needs
[Inno Setup 6](https://jrsoftware.org/isinfo.php)):

```powershell
.\packaging\build.ps1 -Build
```

They land in `dist\`.

## License

[GPL-3.0](LICENSE)

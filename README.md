# Drawer

*Formerly langswap.*

A tiny Windows tray app that fixes text typed in the wrong keyboard layout.

Typed `akuo` when you meant `שלום`? Select it and press the shortcut — Drawer
retypes it on your other keyboard layout, whichever languages you have in Windows. A second shortcut flips text
typed with Caps Lock on by mistake.

It also does OCR (select any part of the screen, get the text on the clipboard),
cleans up messy text with a local or cloud LLM, opens the folder you're in with any program
you choose, and opens any program, file, folder or link with a shortcut.

You choose what it does: **Settings → Features** turns each feature on or off.

Drawer started as a vibecoded, modern replacement for [LangOver](https://langover.com/).
Issues and suggestions are welcome — [open an issue](https://github.com/barchukmov/drawer/issues).

## Install

Download from [Releases](https://github.com/barchukmov/drawer/releases):

- **`Drawer-<version>-setup.exe`** — installs for your user only (no admin prompt),
  adds a Start menu entry and, if you like, starts Drawer when you sign in. It can
  also install the optional helpers for you with winget: [Everything](https://www.voidtools.com/)
  (`Ctrl+Alt+F` and the search bar), [7-Zip](https://www.7-zip.org/) (`Ctrl+Alt+X`),
  [Windows Terminal](https://aka.ms/terminal) (`Ctrl+Alt+T`), [llama.cpp](https://github.com/ggml-org/llama.cpp)
  and a small local model (Qwen2.5 1.5B, about 1.1 GB) for offline text cleanup.
- **`Drawer-<version>-portable.zip`** — just `drawer.exe`; unzip anywhere and run it.
  Settings are saved next to the exe.

Running Drawer yourself opens Settings; at sign-in it starts in the tray
(`drawer.exe --background`) and says **Drawer is running** in the corner. **Settings → Drawer →
Start with Windows** turns starting at sign-in on or off.

## Features

**Settings → Features** lists what Drawer can do, each with a switch: Search, History, Saved items, Dictation, Keyboard layout,
Text cleanup, OCR, Screenshots, Open with, Zip or unzip, Downloads and Convert files. All are on in a new install.

One that's off has no page in Settings, isn't found in the search bar, and leaves its shortcuts to other programs. With History off,
nothing you copy is saved. Its settings, shortcuts and what it saved stay on this PC, and are back when you turn it on again.
What needs two of them, like cleaning up text from the screen, needs both on.

## Shortcuts

| Shortcut | Does |
| --- | --- |
| `Ctrl+Shift+F10` | Fix text typed in the wrong language: retype the selection in your other keyboard layout (with more than two, the one used last) |
| `Ctrl+Shift+F11` | Fix text typed with Caps Lock on |
| `Ctrl+Alt+C` | Clean up the selected text in place (fillers, typos, punctuation) |
| `Ctrl+Alt+O` | Select an area of the screen → OCR → text on the clipboard |
| `Ctrl+Alt+P` | Same, then clean the text up |
| `Ctrl+Alt+S` | Take a screenshot: select an area, or Ctrl+click a window → picture on the clipboard |
| `Ctrl+Alt+D` | [Dictate](#dictation): press, talk, press again (or hold it while you talk) → text pasted and copied |
| `Ctrl+Alt+T` | Open the folder shown in Explorer in Windows Terminal; [other programs and links](#open-with) can have a shortcut too |
| `Ctrl+Alt+F` | Open [Everything](https://www.voidtools.com/) (an ordinary program shortcut) |
| `Ctrl+Alt+X` | 7-Zip: extract the selected archives in Explorer into `<name>\`, or zip selected folders to `<name>.zip` |
| `Alt+Space` | Search bar: apps, files, folders and Drawer's actions |
| `Ctrl+Alt+V` | Search bar, on [History](#history): what you copied and dictated |

Search and the History (what you copied and what you dictated) are the two modes of one window, with a
preview of the selected item beside the list; in search that's for texts, images, PDFs, Photoshop,
Illustrator and Blender files, Word, PowerPoint and Excel (what they say), and videos and sounds,
which play when you click them.
A click opens a search result; the arrow keys, or the mouse over them, preview without opening.
Each shortcut opens its mode, switches to it if another is showing, and closes the window if it
shows that already. Searching for *History* gets you there too, and *Show dictations* opens it on
the dictations (that has no shortcut until you give it one). The window closes the Start menu
if that's open, and is gone as soon as another window has the focus. Each mode's own keys (Enter opens
or copies, Ctrl+P pins what's selected in History, and so on) work only while it shows.

Drag a file or folder out of the results, or files and images out of History, into
Explorer, a web page or any other app. It's a copy or a link: the original stays where it is.
`Ctrl+Shift+C` copies the web address of the selected result, if it has one: a saved link, a pasted
link or an internet shortcut.

Paste a link into search and it offers **Download video** and **Download audio**, from any
[site yt-dlp knows](https://github.com/yt-dlp/yt-dlp/blob/master/supportedsites.md), into Downloads or the folder in **Settings → Downloads**. Video is the best
quality there is, as an MP4 where that can hold it (H.264 where there is some at that size); audio is the
best there is, AAC if there's a choice. Of a page with several, it takes the first. It needs
[yt-dlp](https://github.com/yt-dlp/yt-dlp) and [FFmpeg](https://ffmpeg.org/) installed. What a pasted
text offers is a list in `src/patterns.rs`: each entry says which texts it's for and what to do.

All of them can be changed or turned off in **Settings** (click the tray icon,
or right-click → Settings…). Right-clicking the tray icon also restarts or quits Drawer. The settings window is built with [GPUI](https://www.gpui.rs/)
and [gpui-kit](https://gpui-kit.com/), with a title bar modeled on [Zed](https://zed.dev/)'s; changes save as you make them. Click a shortcut
and press the new keys (Backspace turns it off). If an older AutoHotkey script still holds one of these
keys, quit it first or pick another shortcut. While Drawer is working the tray icon
turns orange; results and errors show as messages in the bottom right corner (**Settings → Drawer** has the corner, and how long they stay). Opening something never waits for
that: programs start in the background, several at once if you like, and one that takes
long to appear doesn't take the focus from a window you've gone to meanwhile.

Any shortcut that works anywhere can be off while a given program is focused. Drawer lets go
of the keys there, so the program gets them itself.

You can press Enter before the results are there: it waits for the ones for what you typed, and opens the
first as soon as it's sure which that is. The rows of what you typed before stay until then; Enter opens one of
those only if you went to it with the arrow keys after typing. Typing on, or closing the window, calls the
Enter off.

Files come from Everything, so it has to be running. While it isn't, the search says so beside the results of
the other sources and offers **Start Everything**, which starts it and searches again (Enter does that
too, if there's no result to open). It's the same in the picker in Settings.

**Settings → Search** has separate controls for search history. **Clear recent searches**
erases Up-arrow recall from `drawer-searches.txt`, which keeps the last 100 unless you change that (0 keeps none). **Show ranking…** lists what you
picked and how often, to reset one or all of it: that erases the learned query and item counts from
`drawer-history.tsv`. Both files live beside the executable.
Use both controls to clear both records.

**Order of the results.** Points decide it. How well the name matches: 0 to 100. Opened before: 3 each time, up to 15,
and with the same search 12 each time, up to 36. An app that matches well: up to 35. In a folder ranked higher: +25,
ranked lower: −60. An item ranked lower: −80. A full alias comes before everything, then pinned items that match.

## Saved items

For what you copy again and again: an address, a link, a reply, a logo. Type a name (*notes*, say)
and the text in the empty row of **Settings → Saved items**; Shift+Enter starts a new line.
For an image or files, paste or drop them where the text goes. It's saved as you type, and
another empty row comes below it. In History, `Ctrl+S` adds the selected copied item, a text
with its formatting (until you edit it). Then search for the name and press Enter: it's on the
clipboard. The tag button adds aliases, other names to find it by. A saved item can also have a
shortcut or a pin, like anything the search finds. `Ctrl+E` copies its text
cleaned up (see *Text cleanup*); the saved one stays as it is.
They're kept in `clipboard\saved\`, unencrypted, so keep that folder private if one holds a key. Files
are only pointed to, where they are.

## Convert files

Search for *Convert files*, or pick **Convert** in a file's menu. It's a window of its own, which stays open
until you close it. Drop files or folders anywhere on it, or use **Add files**; drag the rows to reorder them,
Delete takes one out. Then choose what to convert to and press **Start** (Ctrl+Enter). Only the files it's for are
converted; the others stay in the list.

- **Presets** for videos, also on the keys 1 to 4: H.264 of at most 170 MB for WhatsApp, the audio as MP3 at
  320 kbit/s, H.264 at 12,000 and at 5,000 kbit/s. Each only fills in the settings below it. The WhatsApp one uses CRF 18,
  and two passes at the bitrate that fits only if the file would come out over 170 MB. A bitrate is the video's own; the audio is added to it.
- **Video**: H.264, H.265, VP9 by CRF, bitrate or file size; ProRes by profile; GIF. **Audio**: MP3, AAC by bitrate or
  file size; WAV. **Image**: JPG, WebP by quality or file size; PNG. With the resolution in pixels, the frame rate and
  the audio bitrate. Crop on the picture and trim on the line below it; those are each file's own.
- **Stream copy**: trim, or replace the audio of a video, with the streams copied.
- **PDF**: combine them in the order of the list, or split one, every page or as `1-3, 5`.

You can go on while it converts: add files, change the settings and press Start again. That batch waits for the one
before it, and each file keeps the settings it was started with. **Cancel** stops them all.

The new files go next to the originals, which are never changed, or to the folder under **Save to**. It needs
[FFmpeg](https://ffmpeg.org/) (PDFs don't). The work goes on if you close the window; the message in the corner shows
how far it is, and cancels it.

## OCR (Google Cloud Vision)

OCR uses Google Cloud Vision's `DOCUMENT_TEXT_DETECTION`, which reads typed and
handwritten text in many languages.

1. In the [Google Cloud console](https://console.cloud.google.com/), create a project,
   enable the **Cloud Vision API**, and create an **API key** (APIs & Services →
   Credentials). Restricting the key to the Vision API is a good idea.
2. Paste it into Settings → OCR → *API key*.

**Cost:** the first 1,000 images a month are free; after that Google bills per
1,000 images. Google requires a billing account on the project even for the
free tier. Drawer counts its own calls in `drawer-usage.ini` and stops at the
monthly limit set in Settings (default 1,000) so you don't get billed by accident.
*Language codes* (such as `en,fr`) are hints; left empty, Vision detects the language.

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
  `llama\` folder next to `drawer.exe`). If FluidVoice's model isn't there and none is chosen, Drawer uses the
  first `.gguf` in a `models\` folder next to `drawer.exe`. Drawer starts the server hidden on first
  use (on `127.0.0.1:47611`), and stops it after 15 idle minutes (0: never) and when it quits;
  the port and the minutes are in Settings.
- **Cloud** — Gemini (`gemini-2.5-flash`) or Claude (`claude-haiku-5-5`) with an API
  key from [Google AI Studio](https://aistudio.google.com/apikey) or the
  [Anthropic Console](https://console.anthropic.com/).

*Model to use* **auto** uses the local model, except text with words in another alphabet than Latin
(Hebrew, Russian, Japanese) goes to the cloud when a cloud key is set, as the small local model barely edits those; a switch turns that off. **local
model only** / **cloud only** force one. With a key for both services, Gemini is used unless you choose Claude.

What the models are told is in **Settings → Text cleanup**: one prompt for the local model, one for the cloud.
Change either, or restore Drawer's own. The text is added after it. A long prompt for the local model leaves less
room for the text.

**Licensing:** Drawer does not include any model or llama.cpp binary. FluidVoice's
model is licensed for personal, non-commercial use, so it's only used from your own
FluidVoice install. Don't redistribute it with Drawer.

API keys are stored in plain text in `drawer.ini`. They're masked in Settings and
never written to the log; keep the ini private.

## History

What you copied and what you dictated are in one list, newest first; `Ctrl+Alt+V` opens it. The filters
above it, or Tab, show one kind: text, links, files, images, dictations, text read from the screen, or what
you pinned. Typing searches in the one that's chosen.

| Key | Does |
| --- | --- |
| Enter | Copies it |
| `Shift+Enter` | Copies it as plain text (of an image, the text in it, read with OCR); of a dictation, the text as it was heard |
| `Ctrl+P` | Pins it, or unpins it: what's pinned stays, whatever the limit and also when you clear History |
| `Ctrl+Space` | Plays a dictation's recording, or stops it |
| `Ctrl+R` | Transcribes a dictation again |
| `Ctrl+E` | Copies a text, or the text in an image, cleaned up |
| `Ctrl+T` | Copies the text in an image |
| `Ctrl+Enter` | Opens a copied link, or the folder of copied files |
| `Ctrl+S` | Adds a copied item to the [saved items](#saved-items), under a name |
| Delete | Deletes it |

If you changed a shortcut it stays as you made it.

**Settings → History** turns saving clipboard history on or off, sets how many copied items (500)
to keep (**Settings → Dictation** has the number of dictations, 200), which programs' copies are never kept, and how much disk space images may take, and clears it, all but what you pinned. If part of it can't be read the window says so, and goes on
with the rest. It stays on this PC, **unencrypted**, in `clipboard\` and `dictation\` next to `drawer.exe`.

### What you copied

Drawer keeps what you copy: text (with its formatting), links, colours, files and images. `Ctrl+E` copies a text
cleaned up (see *Text cleanup*) and leaves the entry as it is; if it goes to the cloud, the window says so first. It never
pastes: that's Ctrl+V, where you want it.
It doesn't keep what password managers mark as private, nor the text Drawer itself
borrows the clipboard for, nor text over 16 MB, formatting over 4 MB or images over 67 megapixels. Images take up to 1 GB in all, unless you set another limit; beyond that the oldest are deleted, but not the pinned ones.

### What you dictated

Each [dictation](#dictation) has its original and its cleaned-up text and its recording, to copy, play or
transcribe again.

## Dictation

Press `Ctrl+Alt+D`, talk, and press it again; or hold it while you talk and let go. Esc
cancels: nothing is pasted, but the recording is in the [History](#history), where *Transcribe again*
turns it into text. The recording is turned into text on this PC, cleaned up like any other text
(see *Text cleanup*), pasted into the window you're in when you stop, and left on the
clipboard. In History it's there once, as a dictation; only if that couldn't be saved is it there as a copied item. If you've gone to another window
by the time it's ready, it's only copied; and if you copied something else after you stopped talking, that stays on the
clipboard. If the cleanup fails you get the text as it was heard.
A dictation can be up to 10 minutes long; **Settings → Dictation** changes that (up to an hour), how long a press counts
as holding (half a second), and whether the text is pasted or only copied.

**Microphone:** Windows' default one, or the one you choose in **Settings → Dictation**. *Test* there shows
how loud it is as you talk, for up to a minute, and keeps nothing; *No sound* means nothing at all comes from
it: it's muted, or it's an input with nothing plugged in. If the chosen one isn't connected, Drawer says so
rather than record another.

**What it needs:** [FluidVoice](https://github.com/altic-dev/FluidVoice) installed, with its
*fluid-speech-mini* model downloaded in it. Drawer uses FluidVoice's speech engine
([parakeet.cpp](https://github.com/mudler/parakeet.cpp), MIT) and that model from where FluidVoice
puts them; neither comes with Drawer. Settings → Dictation (or Programs) takes other paths, and a
`parakeet\parakeet.dll` and a speech `.gguf` in `models\` next to `drawer.exe` are found too. The
engine runs on the processor in a process of its own, loads while you talk, and is stopped
after the same idle time as the cleanup model.

**Languages:** English and other European languages. **Not Hebrew**: the model has no Hebrew letters at all,
so Hebrew speech comes out as nothing or as nonsense in another alphabet.

**Sound** never leaves the PC; but if *Model to use* is
set to the cloud, the *text* is sent to Gemini or Claude like any text you clean up. Turn off *Clean up
dictated text*, or choose *Local model only*, to keep that here too.

## Open with

**Settings → Open with** is your own list of programs that open what File Explorer shows, and of links. **Add** offers the
ones Drawer knows and finds on this PC (Windows Terminal, VS Code, Zed, Cursor, Sublime Text, Notepad++), any other
**Program…**, a **Link** and a **Zoom meeting**. Each one is found in the search bar by its name, and can have a shortcut. A new
install has only Terminal in it; you can remove that too.

- **Opens**: the files and folders selected in File Explorer, or its folder if none are; or always the folder. The desktop counts
  as one.
- **Arguments**: what the program is started with. `{path}` is where the files or the folder go, in quotes, as in
  `-d {path}`. Without it, the program only starts in that folder.
- **Default folder**: what it opens when another window is in front. Without one, a program that opens the folder gets your
  user folder, and one that opens the selection starts on its own.
- A **Link** opens as Windows opens it: `https://…`, or another app's, like `mailto:…`. A **Zoom meeting** opens in the Zoom app without
  a browser: its address is on zoom.us, or redirects there.

**Open Zed and Terminal as administrator without a prompt** installs a helper in Program Files and a scheduled task that open only a
genuine Zed or Windows Terminal, with the arguments they have at first, without a UAC prompt. It's for these two only, as the helper has to know a program
to be sure that it's the real one. The trade-off: any program running as you can use them too, on a folder it
picks, and a folder's settings can run tools. That's close to leaving both apps elevated for anything on this account.

## Zip or unzip

The shortcut packs each selected folder into a .zip of its name, next to it, and unpacks each selected file into a folder of
its name. 7-Zip shows what it's doing, and asks before it replaces anything. It needs [7-Zip](https://www.7-zip.org/).

## Programs

**Settings → Programs** lists every program and model file Drawer uses but doesn't bring, in one place
(they're on their tools' pages too). An empty box shows the one Drawer found by itself; choose a
path to use another. A path that's gone is an error, never quietly replaced. The list is `src/programs.rs`.

## How it works

Drawer copies the selection, maps each character through the keyboard layouts,
pastes the result, and then restores your clipboard. Text cleanup leaves its result there instead. Some apps are slow to copy or
paste. Fixing a text in the wrong language learns how long each app needs: the waits get shorter while the text
lands, a paste that didn't land is done again with longer ones, and pressing the shortcut again after a failure
does the same swap once more, not the reverse. **Settings → Drawer** shows what it learned, and the waits
it begins with; **Calibrate timings…** finds good ones to begin with. The notes are in `drawer-timing.json`: app
names and times, never your text.

Nothing in Drawer waits for something slow. Converting, downloading, dictating, reading an image and cleaning up run
side by side, and only the copying and pasting itself takes turns. If you select something else while a text is
cleaned up, the result is copied and your new selection is left alone.

Settings are saved to `drawer.ini` next to the exe. Drawer writes diagnostics to `drawer.log`. Older versions logged
selected text during layout and Caps Lock conversions. Quit Drawer and delete the old
`drawer.log` beside the executable to remove those records.

Drawer releases the clipboard while cleanup runs. If the original window loses focus
before replacement, Drawer cancels the paste. A newer copy takes priority over restoring
an earlier clipboard snapshot. Clipboard checks are always on.

A result never replaces something you copied after asking for it. If it couldn't be pasted either, it isn't lost: the message has a
**Copy** button, and right-clicking the tray icon offers the last five such results until you copy or
discard them. They're kept in memory only, and Drawer doesn't restart for an update while there are any.

If the copied items cannot be read, Drawer leaves the files in `clipboard\` intact for recovery.
Back up the folder before repairing a damaged `history.jsonl`. Unreferenced attachments
can remain after an interrupted write. The dictations work the same way: a damaged
`dictation\history.jsonl` is left alone, with its recordings, until you repair or move it. If it
goes missing while Drawer runs, nothing more is kept until you put it back or restart Drawer, which
then lists the recordings again, without their texts and all marked as pinned, so none is deleted.

Pressing the OCR shortcut freezes the screen and dims it; drag over the text to read.
Esc, a right click, or pressing another Drawer shortcut cancels (and runs that one). Drawer reads the
pixels from its own capture, so the clipboard is only touched to hand you the text.
A screenshot is copied; **Settings → Screenshots** can have it saved as a file too.

## Build

Requires Rust (MSVC toolchain) and the Visual Studio C++ build tools. gpui-kit needs
Rust 1.100 or newer; `rust-toolchain.toml` pins it, so rustup fetches it on first build.

```powershell
cargo build --release
```

Run `cargo test` for the ordinary suite.

The ignored tests use what's on this PC: a real llama-server, ffmpeg and Everything.
Some open windows.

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

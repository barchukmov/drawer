# Drawer

A Windows tray app: search, clipboard history, dictation, OCR and text tools, each on a shortcut.

## Features

- **Search**: apps, files, folders, actions and links, with previews, aliases and pins
- **History**: what you copied and dictated, searchable
- **Saved items**: named texts, images and files
- **Dictation**: speech to text, on your PC
- **Keyboard layout**: retype text typed in the wrong layout, or with Caps Lock on
- **Text cleanup**: fix typos and punctuation with a local model, Gemini or Claude
- **OCR**: copy text from any part of the screen
- **Screenshots**: an area or a window
- **Open with**: open the current Explorer folder or selection in any program; links and Zoom meetings too
- **Zip or unzip**: the files selected in Explorer
- **Downloads**: video or audio from a pasted link
- **Convert files**: video, audio, images and PDFs, with crop and trim

Each can be turned off in **Settings → Features**.

## Install

Download from [Releases](https://github.com/barchukmov/drawer/releases/latest):

- `Drawer-<version>-setup.exe`: installs for your user, no admin needed
- `Drawer-<version>-portable.zip`: unzip and run `drawer.exe`

## Shortcuts

| Shortcut | Action |
| --- | --- |
| `Alt+Space` | Search |
| `Ctrl+Alt+V` | History |
| `Ctrl+Alt+D` | Dictate: press to start and stop, or hold |
| `Ctrl+Shift+F10` | Switch the selection's keyboard layout |
| `Ctrl+Shift+F11` | Flip the selection's Caps Lock |
| `Ctrl+Alt+C` | Clean up the selection |
| `Ctrl+Alt+O` | OCR |
| `Ctrl+Alt+P` | OCR and clean up |
| `Ctrl+Alt+S` | Screenshot |
| `Ctrl+Alt+T` | Open in Terminal |
| `Ctrl+Alt+X` | Zip or unzip |

All can be changed in **Settings**.

## Requirements

Windows x64. Some features use other programs:

| Feature | Needs |
| --- | --- |
| File search | [Everything](https://www.voidtools.com/) |
| Zip or unzip | [7-Zip](https://www.7-zip.org/) |
| Convert video, audio and images | [FFmpeg](https://ffmpeg.org/) |
| Downloads | [yt-dlp](https://github.com/yt-dlp/yt-dlp) and FFmpeg |
| Local cleanup | [llama.cpp](https://github.com/ggml-org/llama.cpp) and a GGUF model |
| Cloud cleanup | A [Gemini](https://aistudio.google.com/apikey) or [Claude](https://console.anthropic.com/) API key |
| OCR | A [Google Cloud Vision](https://console.cloud.google.com/) API key |
| Dictation | [FluidVoice](https://github.com/altic-dev/FluidVoice) and its *fluid-speech-mini* model |

Dictation supports English and other European languages, not Hebrew.

## Privacy

Everything is stored next to `drawer.exe`, unencrypted, including history and API keys.
OCR sends the image to Google. Cloud cleanup sends the text to Gemini or Claude; **Local model only** in
**Settings → Text cleanup** prevents that.

## Build

Needs Rust and the Visual Studio C++ build tools. The installer also needs [Inno Setup 6](https://jrsoftware.org/isinfo.php).

```powershell
cargo build --release
cargo test
.\packaging\build.ps1 -Build   # installer and portable zip, in dist\
```

## License

[GPL-3.0](LICENSE)

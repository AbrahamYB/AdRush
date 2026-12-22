# AdRush

A desktop app for Linux, Windows and Apple silicon Macs (Rust and Tauri) for making promotional images quickly: one prompt bar for chatting and for images, a grid of
results, and editing tools on every picture.

## Engines

| Engine | Uses | Needs |
|---|---|---|
| Codex (default) | your ChatGPT plan | sign in from Settings |
| Browser | the ChatGPT website in a built-in browser | sign in to ChatGPT in its window |
| API | your own OpenAI API key, billed by OpenAI | add the key in Settings |

## Linux

Needs `rustup`, `webkit2gtk-4.1`, `cmake`, `ninja`, and `libsecret` with a keyring (KWallet or GNOME Keyring) for an
API key. Put `codex` and `codex-code-mode-host` from the OpenAI Codex releases in a `codex` folder, optionally unpack
uBlock Origin Lite into `browser-engine/ublock`, then run:

```bash
./package-linux.sh
```

That builds one app folder, `~/Applications/AdRush`, with Codex, Chromium and uBlock inside, and adds AdRush to the app
menu. `./package-linux.sh --appimage` makes a single `AdRush.AppImage` instead (see the top of the script for what it
needs). Pictures are saved in the folder's `out`, or in `~/.local/share/adrush/out` for the AppImage; sign-ins are kept under `~/.local/share`. On Linux a sleeping browser
engine does not hand its memory back, as it does on Windows.

## Builds without a PC of your own

The workflow in `.github/workflows/builds.yml` builds the Windows release folder, the Linux AppImage and the Mac dmg on GitHub.
Run it from the Actions tab; each result is kept for 7 days as a download there.

## Run a Linux release

1. Download the AppImage from the Releases page.
2. Make it runnable and start it:

```bash
chmod +x AdRush-*.AppImage
./AdRush-*.AppImage
```

It uses your system's `webkit2gtk-4.1`; the Browser engine also needs GTK 4, and saving an API key needs `libsecret`
with a keyring. Pictures are saved in `~/.local/share/adrush/out`.

## Run on a Mac (Apple silicon)

1. Open the dmg and drag AdRush into Applications.
2. The app is not signed by Apple, so macOS blocks it at first. Allow it once in Terminal:

```bash
xattr -dr com.apple.quarantine /Applications/AdRush.app
```

3. Start AdRush. Pictures are saved in `~/Library/Application Support/adrush/out`.

To build it on a Mac, put the Apple silicon `codex` and `codex-code-mode-host` in a `codex` folder, then run
`./package-mac.sh` (needs Rust, `cmake` and `ninja`).

## Run a Windows release

1. Download the zip from the Releases page and unpack it into a folder you can write to.
2. Start `AdRush.exe`. Windows needs the WebView2 runtime, which Windows 11 already has.

Pictures are saved in the `out` folder beside the program. Sign-ins are kept in your Windows user folder, and an API key
in Windows Credential Manager; none of it is part of a release.

The Browser engine runs without Chromium's sandbox. It only opens ChatGPT and sign-in pages, and is meant for personal
use, not for handing to other people.

## Build from source on Windows

- App: `cargo build --release` in `src-tauri`.
- Browser engine: `cargo build --release` in `browser-engine` (Rust 1.100, Ninja, and `CEF_PATH` set to a CEF
  download).
- Codex: put `codex.exe` and `codex-code-mode-host.exe` from the OpenAI Codex releases in a `codex` folder.
- Optional ad blocking in the browser: unpack uBlock Origin Lite into `browser-engine/ublock`.

Tests: `cargo test --release` in `src-tauri`, and `node test.mjs` for the older web version (`server.mjs`).

## Where your data lives

| What | Windows | Linux | Mac (under `~/Library`) |
|---|---|---|---|
| Pictures | `out` beside the program | `out` beside the program (AppImage: `~/.local/share/adrush/out`) | `Application Support/adrush/out` |
| Codex sign-in and chat links | `%LOCALAPPDATA%\adrush` | `~/.local/share/adrush` | `Application Support/adrush` |
| Browser engine sign-in | `%LOCALAPPDATA%\local.adrush-browser` | `~/.cache/local.adrush-browser` | `Caches/local.adrush-browser` |
| Settings and instructions | `%LOCALAPPDATA%\local.adrush` | `~/.local/share/local.adrush` | `WebKit/local.adrush` |
| API key | Windows Credential Manager | the system keyring | the Keychain |

Before the app was renamed these folders were called `image-grid`, `local.imagegrid` and `local.cef-test`. On first
start AdRush moves them to the new names, so sign-ins, chats and settings carry over. Nothing is moved if the new folder
already holds something, and nothing here is part of a release.

## Included in releases

OpenAI Codex (Apache-2.0), the Chromium Embedded Framework (BSD) and uBlock Origin Lite (GPL-3.0) belong to their
authors.

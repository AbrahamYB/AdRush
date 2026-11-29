# AdRush

A Windows desktop app for making promotional images quickly: one prompt bar for chatting and for images, a grid of
results, and editing tools on every picture.

## Engines

| Engine | Uses | Needs |
|---|---|---|
| Codex (default) | your ChatGPT plan | sign in from Settings |
| Browser | the ChatGPT website in a built-in browser | sign in to ChatGPT in its window |
| API | your own OpenAI API key, billed by OpenAI | add the key in Settings |

## Run a release

1. Download the zip from the Releases page and unpack it into a folder you can write to.
2. Start `AdRush.exe`. Windows needs the WebView2 runtime, which Windows 11 already has.

Pictures are saved in the `out` folder beside the program. Sign-ins are kept in your Windows user folder, and an API key
in Windows Credential Manager; none of it is part of a release.

The Browser engine runs without Chromium's sandbox. It only opens ChatGPT and sign-in pages, and is meant for personal
use, not for handing to other people.

## Build from source

- App: `cargo build --release` in `src-tauri`.
- Browser engine: `cargo build --release` in `browser-engine` (Rust 1.100, Ninja, and `CEF_PATH` set to a CEF
  download).
- Codex: put `codex.exe` and `codex-code-mode-host.exe` from the OpenAI Codex releases in a `codex` folder.
- Optional ad blocking in the browser: unpack uBlock Origin Lite into `browser-engine/ublock`.

Tests: `cargo test --release` in `src-tauri`, and `node test.mjs` for the older web version (`server.mjs`).

## Included in releases

OpenAI Codex (Apache-2.0), the Chromium Embedded Framework (BSD) and uBlock Origin Lite (GPL-3.0) belong to their
authors.

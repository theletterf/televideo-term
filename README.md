# Televideo CLI

A high-performance command-line interface for browsing RAI Televideo, the Italian teletext service, written in Rust. A fun side project with a pinch of nostalgia.

![televideo-term](https://github.com/user-attachments/assets/d800add7-4c02-439f-9027-e1a6dbb514d4)

## Features

- **Dual text and image modes**: Starts in fast, crisp text mode with word-wrapping and native terminal text selection; press `v` anytime to toggle classic teletext PNG image rendering.
- **Automatic terminal graphics detection**: Supports iTerm2, Kitty, Sixel, and Unicode half-block fallback via `ratatui-image`.
- **Responsive non-blocking TUI**: Fetches pages on a background worker thread so the interface never freezes while loading.
- **Smart page & sub-page navigation**: Uses RAI's live page index to step cleanly between available pages and sub-pages, plus direct 3-digit page jumping.
- **5-minute bounded caching**: Caches text, images, and the page index in memory with automatic TTL expiration and capacity caps.
- **Navy blue status bars**: Classic teletext-inspired header and footer bars.

## Building the project

### Prerequisites

- Rust 1.82 or higher
- A terminal that supports 24-bit true color
- Recommended terminals:
  - iTerm2 (macOS)
  - Terminal.app (macOS)
  - Windows Terminal (Windows)
  - Kitty, Alacritty, or similar (Linux)

### Build from source

```bash
cargo build --release
```

The binary will be at `target/release/televideo`.

### Install globally

```bash
cargo install --path .
```

## Usage

Run the application:

```bash
./target/release/televideo
```

Or if installed globally:

```bash
televideo
```

### Navigation

- **← / →** - Previous/Next available page
- **↑ / ↓** - Previous/Next sub-page
- **0-9** - Type a page number (100-899)
- **Enter** - Go to the typed page number
- **Backspace** - Delete last digit of page number
- **Escape** - Clear page number input or status message
- **v** - Toggle between Text and Image view
- **j / k** or **PageUp / PageDown** - Scroll long text pages vertically
- **c** - Clear cache and reload current page
- **q** or **Ctrl+C** - Quit the application

## How it works

1. Fetches page metadata, text content, and the live page index over HTTPS from RAI's Televideo JSON API (`rainews.it`).
2. Fetches 16:9 teletext PNG pages over HTTPS on demand when viewing in Image mode.
3. Automatically detects terminal capabilities and selects the best image protocol:
   - iTerm2 inline images protocol
   - Kitty graphics protocol
   - Sixel protocol
   - Unicode half-blocks (`▄`) as fallback
4. Uses `ratatui` for full-screen TUI layout with a background worker thread and 5-minute bounded in-memory caches.

## License

MIT

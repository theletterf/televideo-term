# Televideo CLI

A high-performance command-line interface for browsing RAI Televideo, the Italian teletext service, written in Rust. A fun side project with a pinch of nostalgia.

![televideo-term](https://github.com/user-attachments/assets/d800add7-4c02-439f-9027-e1a6dbb514d4)

## Features

- **Three views**: Starts in the teletext view. Press `v` to cycle to the original PNG image, then to a plain text mode with word-wrapping and native terminal text selection.
- **Terminal-native teletext view**: Rebuilds each page from RAI's image as real teletext (colors, block graphics, double-height text) and draws it with terminal characters. The page fills the terminal: graphics and colored boxes stretch to fit, while text stays real, normally spaced text at its place on the page.
- **Automatic terminal graphics detection** for the image view: Supports iTerm2, Kitty, Sixel, and Unicode half-block fallback via `ratatui-image`.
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
- **v** - Cycle between Teletext, Image, and Text view
- **b** - In Teletext view, switch graphics between sextant and quadrant blocks
- **j / k** or **PageUp / PageDown** - Scroll long text pages vertically
- **c** - Clear cache and reload current page
- **q** or **Ctrl+C** - Quit the application

### Printing pages

Print a page as teletext to standard output and exit, for scripts or quick looks:

```bash
televideo --print 101          # page 101
televideo --print 201.2        # sub-page 2 of page 201
televideo --print 101 --size 160x50 --blocks quadrant
televideo --print saved-page.png
```

### Teletext graphics and fonts

The teletext view draws block graphics with the sextant characters from Unicode's *Symbols for Legacy Computing* block (U+1FB00), which match teletext mosaics exactly. Kitty, WezTerm and Ghostty draw them natively, and fonts such as Cascadia Code and Iosevka include them. If you see boxes or question marks instead of graphics, press `b` to use quadrant blocks, which every terminal font has but which lose some detail. Terminal.app starts in quadrant mode.

## How it works

1. Fetches page metadata, text content, and the live page index over HTTPS from RAI's Televideo JSON API (`rainews.it`).
2. Fetches 16:9 teletext PNG pages over HTTPS on demand for the Teletext and Image views.
3. For the Teletext view, decodes the PNG back into a 40×25 teletext grid. Each cell's colors are snapped to the eight teletext colors. Cells whose six blocks are all solid become mosaics. Other cells are matched against a table of RAI's glyphs, learned from page images and their text (see `tools/harvest_glyphs.py`). Double-height rows are recognized because every pixel row in them is doubled.
4. For the Image view, automatically detects terminal capabilities and selects the best image protocol:
   - iTerm2 inline images protocol
   - Kitty graphics protocol
   - Sixel protocol
   - Unicode half-blocks (`▄`) as fallback
5. Uses `ratatui` for full-screen TUI layout with a background worker thread and 5-minute bounded in-memory caches.

## Development

The glyph table in `src/teletext/font.rs` is generated. If RAI changes its font, rebuild it with Python 3, Pillow and numpy:

```bash
python3 tools/harvest_glyphs.py corpus/ --download 300 --sheet review.png
```

Check `review.png`, then run again with `--label ID=CHAR` or `--drop ID` for clusters that need fixing. Symbols that rarely appear in article text, like `*`, `#` and arrows, need labeling by hand. To measure recognition over a folder of saved pages:

```bash
TELEVIDEO_CORPUS=corpus/ cargo test --release corpus -- --ignored --nocapture
```

## License

MIT

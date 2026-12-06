//! Terminal-native teletext rendering.
//!
//! RAI only publishes Televideo pages as plain text (no colours or graphics)
//! or as pre-rendered PNG images. This module turns such an image back into
//! a teletext page: a 40x25 grid of cells, each with a foreground colour, a
//! background colour, and either a character or a 2x3 block mosaic. The grid
//! can then be drawn at any terminal size: characters stay real (selectable)
//! text, while mosaic graphics are rescaled with Unicode block characters.

mod font;

use image::RgbImage;
use ratatui::{
    buffer::Buffer,
    layout::Rect,
    style::{Color, Modifier, Style},
    widgets::Widget,
};

pub const COLS: usize = 40;
pub const ROWS: usize = 25;

/// Cells are compared as 16x16 bitmaps, one `u16` per pixel row.
type Bitmap = [u16; 16];

/// Most differing pixels (out of 256) for a cell to count as a known glyph.
const MAX_GLYPH_DISTANCE: u32 = 18;
/// Fewer foreground pixels than this and the cell is treated as blank.
const MIN_INK_PIXELS: u32 = 4;
/// Share of pixel row pairs that must be identical for a row to look
/// vertically stretched (double-height text).
const STRETCHED_ROW_THRESHOLD: f32 = 0.85;

/// The eight teletext colours.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TtColor {
    Black,
    Red,
    Green,
    Yellow,
    Blue,
    Magenta,
    Cyan,
    White,
}

const PALETTE: [TtColor; 8] = [
    TtColor::Black,
    TtColor::Red,
    TtColor::Green,
    TtColor::Yellow,
    TtColor::Blue,
    TtColor::Magenta,
    TtColor::Cyan,
    TtColor::White,
];

impl TtColor {
    fn rgb(self) -> [u8; 3] {
        match self {
            TtColor::Black => [0, 0, 0],
            TtColor::Red => [255, 0, 0],
            TtColor::Green => [0, 255, 0],
            TtColor::Yellow => [255, 255, 0],
            TtColor::Blue => [0, 0, 255],
            TtColor::Magenta => [255, 0, 255],
            TtColor::Cyan => [0, 255, 255],
            TtColor::White => [255, 255, 255],
        }
    }

    fn nearest(pixel: [u8; 3]) -> usize {
        let mut best = 0;
        let mut best_dist = u32::MAX;
        for (i, color) in PALETTE.iter().enumerate() {
            let dist: u32 = color
                .rgb()
                .iter()
                .zip(pixel.iter())
                .map(|(&a, &b)| {
                    let d = i32::from(a) - i32::from(b);
                    (d * d) as u32
                })
                .sum();
            if dist < best_dist {
                best_dist = dist;
                best = i;
            }
        }
        best
    }

    pub fn to_color(self) -> Color {
        let [r, g, b] = self.rgb();
        Color::Rgb(r, g, b)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Glyph {
    Blank,
    Char(char),
    /// Block mosaic: bit 0 top-left, bit 1 top-right, bit 2 middle-left,
    /// bit 3 middle-right, bit 4 bottom-left, bit 5 bottom-right.
    Mosaic(u8),
    /// Something that is neither a known character nor a clean mosaic.
    /// Kept as pixels so it can still be drawn as blocks.
    Bitmap(Bitmap),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Height {
    Single,
    /// Upper half of double-height text; the character lives here.
    DoubleTop,
    /// Lower half of double-height text; only the background is drawn.
    DoubleBottom,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cell {
    pub fg: TtColor,
    pub bg: TtColor,
    pub glyph: Glyph,
    pub height: Height,
}

impl Default for Cell {
    fn default() -> Self {
        Self {
            fg: TtColor::White,
            bg: TtColor::Black,
            glyph: Glyph::Blank,
            height: Height::Single,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TeletextPage {
    cells: Vec<Cell>,
}

impl TeletextPage {
    pub fn cell(&self, row: usize, col: usize) -> &Cell {
        &self.cells[row * COLS + col]
    }

    fn cell_mut(&mut self, row: usize, col: usize) -> &mut Cell {
        &mut self.cells[row * COLS + col]
    }

    /// The page as plain text, one line per row (double-height lower halves
    /// and graphics become spaces).
    #[allow(dead_code)]
    pub fn to_plain_text(&self) -> String {
        let mut out = String::new();
        for row in 0..ROWS {
            let line: String = (0..COLS)
                .map(|col| {
                    let cell = self.cell(row, col);
                    match (cell.glyph, cell.height) {
                        (Glyph::Char(ch), Height::Single | Height::DoubleTop) => ch,
                        _ => ' ',
                    }
                })
                .collect();
            out.push_str(line.trim_end());
            out.push('\n');
        }
        out
    }
}

/// Per-cell measurements taken from the image before classification.
#[derive(Clone, Copy)]
struct RawCell {
    bg: TtColor,
    fg: TtColor,
    /// Pixels that differ from the background colour.
    ink: Bitmap,
    ink_count: u32,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Blank,
    Mosaic(u8),
    Text,
}

/// Decodes a rendered teletext page image (RAI's 644x400 PNGs) into cells.
pub fn decode(img: &RgbImage) -> TeletextPage {
    let raw = sample_cells(img);
    let kinds: Vec<Kind> = raw.iter().map(classify).collect();
    let mut page = TeletextPage {
        cells: vec![Cell::default(); COLS * ROWS],
    };

    for (i, cell) in raw.iter().enumerate() {
        let out = &mut page.cells[i];
        out.bg = cell.bg;
        out.fg = cell.fg;
        out.glyph = match kinds[i] {
            Kind::Blank => Glyph::Blank,
            Kind::Mosaic(bits) => Glyph::Mosaic(bits),
            Kind::Text => match match_glyph(&cell.ink) {
                Some(ch) => Glyph::Char(ch),
                None => Glyph::Bitmap(cell.ink),
            },
        };
    }

    let mut row = 0;
    while row < ROWS {
        if row + 1 < ROWS
            && row_is_stretched(&raw, &kinds, row) == Some(true)
            && row_is_stretched(&raw, &kinds, row + 1) != Some(false)
        {
            apply_double_height(&mut page, &raw, &kinds, row);
            row += 2;
        } else {
            row += 1;
        }
    }

    disambiguate_capital_i(&mut page);
    page
}

fn sample_cells(img: &RgbImage) -> Vec<RawCell> {
    let (width, height) = img.dimensions();
    let cell_w = width as f32 / COLS as f32;
    let cell_h = height as f32 / ROWS as f32;
    let mut cells = Vec::with_capacity(COLS * ROWS);

    for row in 0..ROWS {
        for col in 0..COLS {
            let x0 = (col as f32 * cell_w).round() as u32;
            let y0 = (row as f32 * cell_h).round() as u32;
            let mut quantized = [[0u8; 16]; 16];
            let mut counts = [0u32; 8];

            for (j, qrow) in quantized.iter_mut().enumerate() {
                let y = (y0 + (j as f32 * cell_h / 16.0) as u32).min(height.saturating_sub(1));
                for (i, q) in qrow.iter_mut().enumerate() {
                    let x = (x0 + (i as f32 * cell_w / 16.0) as u32).min(width.saturating_sub(1));
                    let idx = TtColor::nearest(img.get_pixel(x, y).0);
                    *q = idx as u8;
                    counts[idx] += 1;
                }
            }

            let bg_idx = argmax(&counts, None);
            let fg_idx = argmax(&counts, Some(bg_idx));
            let mut ink = [0u16; 16];
            let mut ink_count = 0;
            for (j, qrow) in quantized.iter().enumerate() {
                for (i, &q) in qrow.iter().enumerate() {
                    if usize::from(q) != bg_idx {
                        ink[j] |= 0x8000 >> i;
                        ink_count += 1;
                    }
                }
            }

            cells.push(RawCell {
                bg: PALETTE[bg_idx],
                fg: if counts[fg_idx] > 0 {
                    PALETTE[fg_idx]
                } else {
                    PALETTE[bg_idx]
                },
                ink,
                ink_count,
            });
        }
    }
    cells
}

fn argmax(counts: &[u32; 8], exclude: Option<usize>) -> usize {
    let mut best = usize::from(exclude == Some(0));
    for i in 0..counts.len() {
        if Some(i) != exclude && counts[i] > counts[best] {
            best = i;
        }
    }
    best
}

fn classify(cell: &RawCell) -> Kind {
    if cell.ink_count < MIN_INK_PIXELS {
        return Kind::Blank;
    }
    match mosaic_bits(&cell.ink) {
        Some(bits) => Kind::Mosaic(bits),
        None => Kind::Text,
    }
}

/// A cell is a mosaic when each of its six blocks is (almost) entirely ink or
/// entirely background. The block interiors are sampled, skipping a pixel at
/// each edge to tolerate resampling blur.
fn mosaic_bits(ink: &Bitmap) -> Option<u8> {
    const XS: [(usize, usize); 2] = [(1, 7), (9, 15)];
    const YS: [(usize, usize); 3] = [(1, 4), (6, 10), (12, 15)];
    let mut bits = 0u8;
    for (by, &(y0, y1)) in YS.iter().enumerate() {
        for (bx, &(x0, x1)) in XS.iter().enumerate() {
            let mut on = 0;
            let mut total = 0;
            for row in &ink[y0..y1] {
                for x in x0..x1 {
                    total += 1;
                    if row & (0x8000 >> x) != 0 {
                        on += 1;
                    }
                }
            }
            let frac = on as f32 / total as f32;
            if frac > 0.88 {
                bits |= 1 << (by * 2 + bx);
            } else if frac >= 0.12 {
                return None;
            }
        }
    }
    (bits != 0).then_some(bits)
}

fn distance(a: &Bitmap, b: &Bitmap) -> u32 {
    a.iter()
        .zip(b.iter())
        .map(|(x, y)| (x ^ y).count_ones())
        .sum()
}

fn shifted(bitmap: &Bitmap, dx: i32) -> Bitmap {
    let mut out = *bitmap;
    for row in out.iter_mut() {
        *row = match dx {
            d if d < 0 => *row << 1,
            d if d > 0 => *row >> 1,
            _ => *row,
        };
    }
    out
}

/// Shapes RAI draws that are not in the harvested font: full-width rules.
const EXTRA_GLYPHS: [(char, Bitmap); 2] = [
    ('─', [0, 0, 0, 0, 0, 0, 0, 0xffff, 0, 0, 0, 0, 0, 0, 0, 0]),
    (
        '━',
        [0, 0, 0, 0, 0, 0, 0, 0xffff, 0xffff, 0, 0, 0, 0, 0, 0, 0],
    ),
];

/// Finds the closest known glyph, allowing a one-pixel horizontal shift
/// (cells are 16.1 pixels wide, so glyphs drift by a pixel across a row).
fn match_glyph(ink: &Bitmap) -> Option<char> {
    let variants = [shifted(ink, -1), *ink, shifted(ink, 1)];
    let mut best: Option<(u32, char)> = None;
    for (ch, template) in font::GLYPHS.iter().chain(EXTRA_GLYPHS.iter()) {
        for variant in &variants {
            let d = distance(variant, template);
            if best.is_none_or(|(bd, _)| d < bd) {
                best = Some((d, *ch));
            }
        }
    }
    best.filter(|&(d, _)| d <= MAX_GLYPH_DISTANCE)
        .map(|(_, ch)| ch)
}

/// Double-height text is drawn by doubling every pixel row, so in such rows
/// nearly every pair of pixel rows is identical. Returns `None` when the row
/// has no text to judge by.
fn row_is_stretched(raw: &[RawCell], kinds: &[Kind], row: usize) -> Option<bool> {
    let mut total = 0.0;
    let mut n = 0;
    for col in 0..COLS {
        let i = row * COLS + col;
        if kinds[i] != Kind::Text {
            continue;
        }
        let ink = &raw[i].ink;
        let same = (0..8).filter(|k| ink[2 * k] == ink[2 * k + 1]).count();
        total += same as f32 / 8.0;
        n += 1;
    }
    (n > 0).then(|| total / n as f32 > STRETCHED_ROW_THRESHOLD)
}

fn apply_double_height(page: &mut TeletextPage, raw: &[RawCell], kinds: &[Kind], top: usize) {
    for col in 0..COLS {
        let ti = top * COLS + col;
        let bi = (top + 1) * COLS + col;
        let is_text = |i: usize| kinds[i] == Kind::Text;
        let is_mosaic = |i: usize| matches!(kinds[i], Kind::Mosaic(_));
        if !(is_text(ti) || is_text(bi)) || is_mosaic(ti) || is_mosaic(bi) {
            continue;
        }

        // Squash the 16x32 pair back down to 16x16.
        let empty = [0u16; 16];
        let upper = if is_text(ti) { &raw[ti].ink } else { &empty };
        let lower = if is_text(bi) { &raw[bi].ink } else { &empty };
        let mut folded = [0u16; 16];
        for (k, out) in folded.iter_mut().enumerate() {
            let src = if k < 8 { upper } else { lower };
            let r = (k % 8) * 2;
            *out = src[r] | src[r + 1];
        }

        if let Some(ch) = match_glyph(&folded) {
            let fg = if is_text(ti) { raw[ti].fg } else { raw[bi].fg };
            let top_cell = page.cell_mut(top, col);
            top_cell.glyph = Glyph::Char(ch);
            top_cell.fg = fg;
            top_cell.height = Height::DoubleTop;
            let bottom_cell = page.cell_mut(top + 1, col);
            bottom_cell.glyph = Glyph::Blank;
            bottom_cell.height = Height::DoubleBottom;
        }
    }
}

/// RAI's font draws capital I and lowercase l identically. Pick by context:
/// inside a capitalised word ("TELEVIDEO", but not "Ultima"), standing alone,
/// or starting a word before a consonant ("Il", "In", "Italia") it is an I.
fn disambiguate_capital_i(page: &mut TeletextPage) {
    let char_at = |page: &TeletextPage, row: usize, col: Option<usize>| -> Option<char> {
        let col = col.filter(|&c| c < COLS)?;
        match page.cell(row, col).glyph {
            Glyph::Char(ch) => Some(ch),
            _ => None,
        }
    };
    let original = page.clone();
    for row in 0..ROWS {
        for col in 0..COLS {
            if page.cell(row, col).glyph != Glyph::Char('l') {
                continue;
            }
            let prev = char_at(&original, row, col.checked_sub(1));
            let next = char_at(&original, row, Some(col + 1));
            let is_upper = |c: Option<char>| c.is_some_and(|c| c.is_uppercase());
            let is_lower = |c: Option<char>| c.is_some_and(|c| c.is_lowercase() && c != 'l');
            let is_letter = |c: Option<char>| c.is_some_and(|c| c.is_alphabetic());
            let is_vowel = |c: Option<char>| c.is_some_and(|c| "aeiouàèéìòù".contains(c));

            let capital =
                ((is_upper(prev) || is_upper(next)) && !is_lower(prev) && !is_lower(next))
                    || (!is_letter(prev) && !is_letter(next) && next != Some('\''))
                    || (!is_letter(prev) && is_letter(next) && !is_vowel(next));
            if capital {
                page.cell_mut(row, col).glyph = Glyph::Char('I');
            }
        }
    }
}

/// Which Unicode block characters to draw graphics with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BlockStyle {
    /// 2x3 sextants from Symbols for Legacy Computing: an exact match for
    /// teletext mosaics, but not every font has them.
    Sextant,
    /// 2x2 quadrants from Block Elements: supported almost everywhere.
    Quadrant,
}

impl BlockStyle {
    pub fn detect() -> Self {
        // Terminal.app's fonts lack the Legacy Computing sextants.
        match std::env::var("TERM_PROGRAM").as_deref() {
            Ok("Apple_Terminal") => BlockStyle::Quadrant,
            _ => BlockStyle::Sextant,
        }
    }

    pub fn toggled(self) -> Self {
        match self {
            BlockStyle::Sextant => BlockStyle::Quadrant,
            BlockStyle::Quadrant => BlockStyle::Sextant,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            BlockStyle::Sextant => "sextants",
            BlockStyle::Quadrant => "quadrants",
        }
    }

    fn grid(self) -> (u16, u16) {
        match self {
            BlockStyle::Sextant => (2, 3),
            BlockStyle::Quadrant => (2, 2),
        }
    }

    fn symbol(self, bits: u8) -> char {
        match self {
            BlockStyle::Sextant => sextant_char(bits),
            BlockStyle::Quadrant => QUADRANTS[usize::from(bits & 0x0f)],
        }
    }
}

const QUADRANTS: [char; 16] = [
    ' ', '▘', '▝', '▀', '▖', '▌', '▞', '▛', '▗', '▚', '▐', '▜', '▄', '▙', '▟', '█',
];

/// Maps six mosaic bits to a Unicode sextant. The block U+1FB00..U+1FB3B
/// skips the four patterns that already exist elsewhere.
fn sextant_char(bits: u8) -> char {
    match bits & 0x3f {
        0 => ' ',
        21 => '▌',
        42 => '▐',
        63 => '█',
        b => {
            let offset = u32::from(b) - 1 - u32::from(b > 21) - u32::from(b > 42);
            char::from_u32(0x1FB00 + offset).unwrap_or('?')
        }
    }
}

/// Draws a decoded page scaled to fit the area, keeping its proportions.
pub struct TeletextView<'a> {
    page: &'a TeletextPage,
    style: BlockStyle,
}

impl<'a> TeletextView<'a> {
    pub fn new(page: &'a TeletextPage, style: BlockStyle) -> Self {
        Self { page, style }
    }
}

/// Where and how big a page is drawn. Scale factors are whole numbers of
/// terminal cells per teletext cell: that keeps every mosaic block on the
/// terminal grid and text evenly spaced, which fractional scaling cannot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PageLayout {
    /// The visible part of the page; clipped when the area is under 40x25.
    pub rect: Rect,
    pub scale_x: u16,
    pub scale_y: u16,
}

impl PageLayout {
    /// The teletext cell drawn at terminal cell (tx, ty), relative to `rect`.
    fn owner(&self, tx: u16, ty: u16) -> (usize, usize) {
        let col = usize::from(tx / self.scale_x).min(COLS - 1);
        let row = usize::from(ty / self.scale_y).min(ROWS - 1);
        (col, row)
    }

    fn col_start(&self, col: usize) -> u16 {
        col as u16 * self.scale_x
    }

    fn row_start(&self, row: usize) -> u16 {
        row as u16 * self.scale_y
    }
}

/// The largest whole-number scaling of the page that fits in `area`, centred.
/// Teletext cells are roughly square and terminal cells roughly twice as tall
/// as wide, so the page uses about twice as many columns as rows per cell.
pub fn fit_page(area: Rect) -> PageLayout {
    let max_x = (area.width / COLS as u16).max(1);
    let max_y = (area.height / ROWS as u16).max(1);
    let scale_y = max_y.min(max_x.div_ceil(2)).max(1);
    let scale_x = max_x.min(2 * scale_y);
    let width = (COLS as u16 * scale_x).min(area.width);
    let height = (ROWS as u16 * scale_y).min(area.height);
    PageLayout {
        rect: Rect {
            x: area.x + (area.width - width) / 2,
            y: area.y + (area.height - height) / 2,
            width,
            height,
        },
        scale_x,
        scale_y,
    }
}

impl Widget for TeletextView<'_> {
    fn render(self, area: Rect, buf: &mut Buffer) {
        buf.set_style(area, Style::default().bg(Color::Black));
        let layout = fit_page(area);
        let rect = layout.rect;
        let (gx, gy) = self.style.grid();

        for ty in 0..rect.height {
            for tx in 0..rect.width {
                let pos = (rect.x + tx, rect.y + ty);
                let (col, row) = layout.owner(tx, ty);

                if let Some((ch, cell)) = self.text_at(&layout, tx, ty, col, row) {
                    let mut style = Style::default()
                        .fg(cell.fg.to_color())
                        .bg(cell.bg.to_color());
                    if cell.height == Height::DoubleTop {
                        style = style.add_modifier(Modifier::BOLD);
                    }
                    buf[pos].set_char(ch).set_style(style);
                    continue;
                }

                // Sample the page at each sub-block centre and reduce to two colours.
                let mut samples = [TtColor::Black; 6];
                let mut n = 0;
                for j in 0..gy {
                    for i in 0..gx {
                        let u = (f32::from(tx) + (f32::from(i) + 0.5) / f32::from(gx))
                            / f32::from(layout.scale_x);
                        let v = (f32::from(ty) + (f32::from(j) + 0.5) / f32::from(gy))
                            / f32::from(layout.scale_y);
                        samples[n] = self.color_at(u, v);
                        n += 1;
                    }
                }
                let samples = &samples[..n];
                let (bg, fg) = two_most_common(samples, self.page.cell(row, col).bg);
                let mut bits = 0u8;
                for (k, &c) in samples.iter().enumerate() {
                    if Some(c) == fg {
                        bits |= 1 << k;
                    }
                }
                let fg = fg.unwrap_or(bg);
                buf[pos]
                    .set_char(self.style.symbol(bits))
                    .set_style(Style::default().fg(fg.to_color()).bg(bg.to_color()));
            }
        }
    }
}

impl TeletextView<'_> {
    /// The character to draw at terminal cell (tx, ty), if that cell is the
    /// anchor of a text cell. Text sits in the first column of its span and
    /// the middle row (spanning both rows for double height).
    fn text_at(
        &self,
        layout: &PageLayout,
        tx: u16,
        ty: u16,
        col: usize,
        row: usize,
    ) -> Option<(char, Cell)> {
        let home = match self.page.cell(row, col).height {
            Height::DoubleBottom => row.checked_sub(1)?,
            _ => row,
        };
        let cell = *self.page.cell(home, col);
        let Glyph::Char(ch) = cell.glyph else {
            return None;
        };
        let rows: u16 = if cell.height == Height::DoubleTop {
            2
        } else {
            1
        };
        let anchor_y = layout.row_start(home) + (rows * layout.scale_y - 1) / 2;
        // Rules are stretched across the whole span so lines stay unbroken.
        let in_column = if matches!(ch, '─' | '━') {
            tx / layout.scale_x == col as u16
        } else {
            tx == layout.col_start(col)
        };
        (in_column && ty == anchor_y).then_some((ch, cell))
    }

    /// Colour at a point in page coordinates (columns, rows).
    fn color_at(&self, u: f32, v: f32) -> TtColor {
        let col = (u.max(0.0) as usize).min(COLS - 1);
        let row = (v.max(0.0) as usize).min(ROWS - 1);
        let fu = (u - col as f32).clamp(0.0, 0.999);
        let fv = (v - row as f32).clamp(0.0, 0.999);
        let cell = self.page.cell(row, col);
        let on = match cell.glyph {
            Glyph::Blank | Glyph::Char(_) => false,
            Glyph::Mosaic(bits) => {
                let bit = (fv * 3.0) as u8 * 2 + u8::from(fu >= 0.5);
                bits & (1 << bit) != 0
            }
            Glyph::Bitmap(ink) => {
                let x = (fu * 16.0) as usize;
                let y = (fv * 16.0) as usize;
                ink[y] & (0x8000 >> x) != 0
            }
        };
        if on {
            cell.fg
        } else {
            cell.bg
        }
    }
}

/// Most and second-most common colours, the first as background. Ties go to
/// `preferred_bg`, so half-filled blocks keep the page's own background.
fn two_most_common(samples: &[TtColor], preferred_bg: TtColor) -> (TtColor, Option<TtColor>) {
    let mut counts: Vec<(TtColor, usize)> = Vec::with_capacity(samples.len());
    for &c in samples {
        match counts.iter_mut().find(|(k, _)| *k == c) {
            Some((_, n)) => *n += 1,
            None => counts.push((c, 1)),
        }
    }
    counts.sort_by(|a, b| {
        b.1.cmp(&a.1)
            .then_with(|| (b.0 == preferred_bg).cmp(&(a.0 == preferred_bg)))
    });
    (counts[0].0, counts.get(1).map(|&(c, _)| c))
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgb;

    fn blank_image() -> RgbImage {
        RgbImage::from_pixel(644, 400, Rgb([0, 0, 0]))
    }

    fn cell_origin(col: usize, row: usize) -> (u32, u32) {
        ((col as f32 * 16.1).round() as u32, (row * 16) as u32)
    }

    fn paint_bitmap(img: &mut RgbImage, col: usize, row: usize, bitmap: &Bitmap, rgb: [u8; 3]) {
        let (x0, y0) = cell_origin(col, row);
        for (j, bits) in bitmap.iter().enumerate() {
            for i in 0..16 {
                if bits & (0x8000 >> i) != 0 {
                    img.put_pixel(x0 + i, y0 + j as u32, Rgb(rgb));
                }
            }
        }
    }

    fn glyph(ch: char) -> Bitmap {
        font::GLYPHS.iter().find(|(c, _)| *c == ch).unwrap().1
    }

    /// Decoding report over a folder of saved pages (NNN_S.png, with the
    /// API's NNN_S.json next to it for checking text). Run with
    /// TELEVIDEO_CORPUS=dir cargo test corpus -- --ignored --nocapture
    #[test]
    #[ignore]
    fn corpus_report() {
        let Ok(dir) = std::env::var("TELEVIDEO_CORPUS") else {
            return;
        };
        let (mut chars, mut bitmaps, mut words, mut found) = (0, 0, 0, 0);
        let mut entries: Vec<_> = std::fs::read_dir(&dir).unwrap().flatten().collect();
        entries.sort_by_key(|e| e.path());
        for entry in entries {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("png") {
                continue;
            }
            let Ok(img) = image::open(&path) else {
                continue;
            };
            let page = decode(&img.to_rgb8());
            let mut page_bitmaps = 0;
            for cell in &page.cells {
                match cell.glyph {
                    Glyph::Char(_) => chars += 1,
                    Glyph::Bitmap(_) => page_bitmaps += 1,
                    _ => {}
                }
            }
            bitmaps += page_bitmaps;
            let text = page.to_plain_text();
            let decoded: std::collections::HashSet<&str> = text.split_whitespace().collect();
            let json = std::fs::read_to_string(path.with_extension("json")).unwrap_or_default();
            let body = serde_json::from_str::<serde_json::Value>(&json)
                .ok()
                .and_then(|v| v["subPage"]["body"].as_str().map(str::to_owned))
                .unwrap_or_default();
            let (mut w, mut f) = (0, 0);
            for word in body.split_whitespace().filter(|w| w.chars().count() > 3) {
                let word = word.replace(['’', '‘'], "'");
                w += 1;
                if decoded.contains(word.as_str()) {
                    f += 1;
                }
            }
            words += w;
            found += f;
            if page_bitmaps > 8 || (w > 20 && f * 10 < w * 8) {
                println!(
                    "{}: {} unknown cells, {}/{} words",
                    path.display(),
                    page_bitmaps,
                    f,
                    w
                );
            }
        }
        println!(
            "chars {} unknown {} ({:.2}%), body words found {}/{} ({:.1}%)",
            chars,
            bitmaps,
            100.0 * bitmaps as f64 / (chars + bitmaps) as f64,
            found,
            words,
            100.0 * found as f64 / words.max(1) as f64
        );
    }

    #[test]
    fn sextant_mapping_covers_the_block() {
        assert_eq!(sextant_char(0), ' ');
        assert_eq!(sextant_char(1), '\u{1FB00}');
        assert_eq!(sextant_char(21), '▌');
        assert_eq!(sextant_char(42), '▐');
        assert_eq!(sextant_char(62), '\u{1FB3B}');
        assert_eq!(sextant_char(63), '█');
        let all: std::collections::HashSet<char> = (0..64).map(sextant_char).collect();
        assert_eq!(all.len(), 64);
    }

    #[test]
    fn decodes_text_colours_and_mosaics() {
        let mut img = blank_image();
        paint_bitmap(&mut img, 1, 0, &glyph('T'), [255, 255, 0]);
        paint_bitmap(&mut img, 2, 0, &glyph('v'), [255, 255, 0]);

        // A blue cell with a white mosaic: top-left and bottom-left blocks.
        let (x0, y0) = cell_origin(5, 3);
        for y in 0..16 {
            for x in 0..16 {
                let block = (y as f32 / (16.0 / 3.0)) as u32 * 2 + u32::from(x >= 8);
                let on = matches!(block, 0 | 4);
                let rgb = if on { [255, 255, 255] } else { [0, 0, 255] };
                img.put_pixel(x0 + x, y0 + y, Rgb(rgb));
            }
        }

        let page = decode(&img);
        assert_eq!(page.cell(0, 1).glyph, Glyph::Char('T'));
        assert_eq!(page.cell(0, 1).fg, TtColor::Yellow);
        assert_eq!(page.cell(0, 2).glyph, Glyph::Char('v'));
        assert_eq!(page.cell(0, 0).glyph, Glyph::Blank);

        let mosaic = page.cell(3, 5);
        assert_eq!(mosaic.glyph, Glyph::Mosaic(0b010001));
        assert_eq!(mosaic.bg, TtColor::Blue);
        assert_eq!(mosaic.fg, TtColor::White);
    }

    #[test]
    fn decodes_double_height_text() {
        let mut img = blank_image();
        for (col, ch) in [(1, 'C'), (2, 'a'), (3, 's'), (4, 'a')] {
            let g = glyph(ch);
            let mut upper = [0u16; 16];
            let mut lower = [0u16; 16];
            for (k, bits) in g.iter().enumerate() {
                let target = if k < 8 { &mut upper } else { &mut lower };
                target[(k % 8) * 2] = *bits;
                target[(k % 8) * 2 + 1] = *bits;
            }
            paint_bitmap(&mut img, col, 4, &upper, [255, 255, 255]);
            paint_bitmap(&mut img, col, 5, &lower, [255, 255, 255]);
        }

        let page = decode(&img);
        let top: String = (1..5)
            .map(|c| match page.cell(4, c).glyph {
                Glyph::Char(ch) => ch,
                _ => '?',
            })
            .collect();
        assert_eq!(top, "Casa");
        assert_eq!(page.cell(4, 1).height, Height::DoubleTop);
        assert_eq!(page.cell(5, 1).height, Height::DoubleBottom);
        assert_eq!(page.cell(5, 1).glyph, Glyph::Blank);
    }

    #[test]
    fn tells_capital_i_from_lowercase_l() {
        let mut img = blank_image();
        let word = |img: &mut RgbImage, row: usize, text: &str| {
            for (i, ch) in text.chars().enumerate() {
                if ch != ' ' {
                    paint_bitmap(img, i + 1, row, &glyph(ch), [255, 255, 255]);
                }
            }
        };
        // Both I and l are drawn with the same glyph.
        word(&mut img, 2, "ll lavoro");
        word(&mut img, 4, "TELEVlDEO");
        word(&mut img, 6, "lta palla l");
        word(&mut img, 8, "Ultim'ora lLVA");

        let page = decode(&img);
        let text = page.to_plain_text();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines[2].trim(), "Il lavoro");
        assert_eq!(lines[4].trim(), "TELEVIDEO");
        assert_eq!(lines[6].trim(), "Ita palla I");
        assert_eq!(lines[8].trim(), "Ultim'ora ILVA");
    }

    #[test]
    fn fit_page_uses_whole_number_scales() {
        let fit = |w, h| {
            let l = fit_page(Rect::new(0, 0, w, h));
            (l.scale_x, l.scale_y, l.rect.width, l.rect.height)
        };
        assert_eq!(fit(40, 25), (1, 1, 40, 25));
        assert_eq!(fit(80, 24), (2, 1, 80, 24));
        assert_eq!(fit(120, 38), (2, 1, 80, 25));
        assert_eq!(fit(80, 60), (2, 1, 80, 25));
        assert_eq!(fit(140, 50), (3, 2, 120, 50));
        assert_eq!(fit(200, 60), (4, 2, 160, 50));
        assert_eq!(fit(30, 10), (1, 1, 30, 10));

        let l = fit_page(Rect::new(0, 0, 200, 40));
        assert_eq!((l.rect.x, l.rect.y), (60, 7));
    }

    #[test]
    fn renders_one_to_one_with_exact_sextants_and_text() {
        let mut page = TeletextPage {
            cells: vec![Cell::default(); COLS * ROWS],
        };
        *page.cell_mut(0, 0) = Cell {
            fg: TtColor::Yellow,
            bg: TtColor::Blue,
            glyph: Glyph::Char('A'),
            height: Height::Single,
        };
        *page.cell_mut(1, 0) = Cell {
            fg: TtColor::Red,
            bg: TtColor::Black,
            glyph: Glyph::Mosaic(0b100101),
            height: Height::Single,
        };

        let area = Rect::new(0, 0, 40, 25);
        let mut buf = Buffer::empty(area);
        TeletextView::new(&page, BlockStyle::Sextant).render(area, &mut buf);

        assert_eq!(buf[(0, 0)].symbol(), "A");
        assert_eq!(buf[(0, 0)].fg, Color::Rgb(255, 255, 0));
        assert_eq!(buf[(0, 0)].bg, Color::Rgb(0, 0, 255));
        assert_eq!(buf[(0, 1)].symbol(), sextant_char(0b100101).to_string());
        assert_eq!(buf[(0, 1)].fg, Color::Rgb(255, 0, 0));
    }

    #[test]
    fn scaled_render_places_text_once_per_cell() {
        let mut page = TeletextPage {
            cells: vec![Cell::default(); COLS * ROWS],
        };
        page.cell_mut(10, 3).glyph = Glyph::Char('x');

        let area = Rect::new(0, 0, 160, 50);
        let mut buf = Buffer::empty(area);
        TeletextView::new(&page, BlockStyle::Quadrant).render(area, &mut buf);

        let xs: Vec<(u16, u16)> = (0..50)
            .flat_map(|y| (0..160).map(move |x| (x, y)))
            .filter(|&p| buf[p].symbol() == "x")
            .collect();
        assert_eq!(xs, vec![(12, 20)]);
    }
}

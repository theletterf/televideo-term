mod client;

use anyhow::Result;
use client::{PageIndex, TelevideoClient, TelevideoPage};
use crossterm::{
    event::{self, Event, KeyCode, KeyEventKind, KeyModifiers},
    execute,
    terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen},
};
use ratatui::{
    backend::CrosstermBackend,
    layout::{Constraint, Direction, Layout},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Paragraph},
    Terminal,
};
use ratatui_image::{picker::Picker, protocol::StatefulProtocol, Resize, StatefulImage};
use std::io;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::Duration;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

const MIN_PAGE: u16 = 100;
const MAX_PAGE: u16 = 899;
const MAX_FALLBACK_PART: u16 = 99;
const MAX_TEXT_COLUMN_WIDTH: usize = 68;
const BAR_BG: Color = Color::Rgb(0, 0, 128);

#[derive(PartialEq, Eq, Clone, Copy, Debug)]
enum DisplayMode {
    Text,
    Image,
}

enum WorkerCommand {
    LoadIndex,
    Fetch {
        request_id: u64,
        page: u16,
        part: u16,
        mode: DisplayMode,
    },
    ClearCache,
}

enum WorkerResponse {
    Index(Result<PageIndex, String>),
    Text {
        request_id: u64,
        page: u16,
        part: u16,
        result: Result<TelevideoPage, String>,
    },
    Image {
        request_id: u64,
        page: u16,
        part: u16,
        result: Result<image::DynamicImage, String>,
    },
}

struct TerminalGuard;

impl TerminalGuard {
    fn enter() -> Result<Self> {
        enable_raw_mode()?;
        let mut stdout = io::stdout();
        if let Err(err) = execute!(stdout, EnterAlternateScreen) {
            let _ = disable_raw_mode();
            return Err(err.into());
        }
        Ok(Self)
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        restore_terminal();
    }
}

fn restore_terminal() {
    let _ = disable_raw_mode();
    let mut stdout = io::stdout();
    let _ = execute!(stdout, LeaveAlternateScreen);
}

fn install_panic_hook() {
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |panic_info| {
        restore_terminal();
        default_hook(panic_info);
    }));
}

fn spawn_worker() -> Result<(Sender<WorkerCommand>, Receiver<WorkerResponse>)> {
    let mut client = TelevideoClient::new()?;
    let (cmd_tx, cmd_rx) = mpsc::channel::<WorkerCommand>();
    let (resp_tx, resp_rx) = mpsc::channel::<WorkerResponse>();

    thread::spawn(move || {
        while let Ok(cmd) = cmd_rx.recv() {
            match cmd {
                WorkerCommand::LoadIndex => {
                    let res = client.fetch_index().map_err(|e| e.to_string());
                    let _ = resp_tx.send(WorkerResponse::Index(res));
                }
                WorkerCommand::Fetch {
                    request_id,
                    page,
                    part,
                    mode,
                } => match mode {
                    DisplayMode::Text => {
                        let result = client.fetch_page(page, part).map_err(|e| e.to_string());
                        let _ = resp_tx.send(WorkerResponse::Text {
                            request_id,
                            page,
                            part,
                            result,
                        });
                    }
                    DisplayMode::Image => {
                        let result = client.fetch_image(page, part).map_err(|e| e.to_string());
                        let _ = resp_tx.send(WorkerResponse::Image {
                            request_id,
                            page,
                            part,
                            result,
                        });
                    }
                },
                WorkerCommand::ClearCache => {
                    client.clear_cache();
                }
            }
        }
    });

    Ok((cmd_tx, resp_rx))
}

struct App {
    cmd_tx: Sender<WorkerCommand>,
    resp_rx: Receiver<WorkerResponse>,
    page_index: Option<PageIndex>,
    current_page: u16,
    current_part: u16,
    page_input_buffer: String,
    content: Option<TelevideoPage>,
    loaded_text_key: Option<(u16, u16)>,
    image_state: Option<StatefulProtocol>,
    loaded_image_key: Option<(u16, u16)>,
    scroll_offset: u16,
    error: Option<String>,
    message: Option<String>,
    loading: bool,
    active_request_id: u64,
    display_mode: DisplayMode,
    picker: Picker,
}

impl App {
    fn new(
        picker: Picker,
        cmd_tx: Sender<WorkerCommand>,
        resp_rx: Receiver<WorkerResponse>,
    ) -> Self {
        Self {
            cmd_tx,
            resp_rx,
            page_index: None,
            current_page: MIN_PAGE,
            current_part: 1,
            page_input_buffer: String::new(),
            content: None,
            loaded_text_key: None,
            image_state: None,
            loaded_image_key: None,
            scroll_offset: 0,
            error: None,
            message: None,
            loading: false,
            active_request_id: 0,
            display_mode: DisplayMode::Text,
            picker,
        }
    }

    fn request_index(&self) {
        let _ = self.cmd_tx.send(WorkerCommand::LoadIndex);
    }

    fn navigate_to(&mut self, page: u16, part: u16, clear_message: bool) {
        let key = (page, part);
        if self.loaded_text_key != Some(key) {
            self.content = None;
            self.loaded_text_key = None;
        }
        if self.loaded_image_key != Some(key) {
            self.image_state = None;
            self.loaded_image_key = None;
        }

        self.current_page = page;
        self.current_part = part;
        self.scroll_offset = 0;
        self.error = None;
        if clear_message {
            self.message = None;
        }

        self.fetch_active_mode();
    }

    fn fetch_active_mode(&mut self) {
        let key = (self.current_page, self.current_part);
        let already_loaded = match self.display_mode {
            DisplayMode::Text => self.loaded_text_key == Some(key) && self.content.is_some(),
            DisplayMode::Image => self.loaded_image_key == Some(key) && self.image_state.is_some(),
        };

        if already_loaded {
            self.loading = false;
            return;
        }

        self.active_request_id = self.active_request_id.wrapping_add(1);
        self.loading = true;
        self.error = None;

        let _ = self.cmd_tx.send(WorkerCommand::Fetch {
            request_id: self.active_request_id,
            page: self.current_page,
            part: self.current_part,
            mode: self.display_mode,
        });
    }

    fn toggle_display_mode(&mut self) {
        self.display_mode = match self.display_mode {
            DisplayMode::Text => DisplayMode::Image,
            DisplayMode::Image => DisplayMode::Text,
        };
        self.scroll_offset = 0;
        self.error = None;
        self.message = None;
        self.fetch_active_mode();
    }

    fn clear_cache_and_reload(&mut self) {
        let _ = self.cmd_tx.send(WorkerCommand::ClearCache);
        self.content = None;
        self.loaded_text_key = None;
        self.image_state = None;
        self.loaded_image_key = None;
        self.page_index = None;
        self.message = Some("Cache cleared!".to_string());
        self.request_index();
        self.navigate_to(self.current_page, self.current_part, false);
    }

    fn poll_responses(&mut self) {
        while let Ok(resp) = self.resp_rx.try_recv() {
            match resp {
                WorkerResponse::Index(Ok(index)) => {
                    self.page_index = Some(index);
                }
                WorkerResponse::Index(Err(_)) => {
                    // Index is optional for navigation fallback; do not override page errors.
                }
                WorkerResponse::Text {
                    request_id,
                    page,
                    part,
                    result,
                } => {
                    if request_id != self.active_request_id {
                        continue;
                    }
                    self.loading = false;
                    match result {
                        Ok(page_content) => {
                            self.content = Some(page_content);
                            self.loaded_text_key = Some((page, part));
                            self.error = None;
                        }
                        Err(err) => {
                            self.content = None;
                            self.loaded_text_key = None;
                            self.error = Some(err);
                        }
                    }
                }
                WorkerResponse::Image {
                    request_id,
                    page,
                    part,
                    result,
                } => {
                    if request_id != self.active_request_id {
                        continue;
                    }
                    self.loading = false;
                    match result {
                        Ok(img) => {
                            let protocol = self.picker.new_resize_protocol(img);
                            self.image_state = Some(protocol);
                            self.loaded_image_key = Some((page, part));
                            self.error = None;
                        }
                        Err(err) => {
                            self.image_state = None;
                            self.loaded_image_key = None;
                            self.error = Some(err);
                        }
                    }
                }
            }
        }
    }

    fn next_page_number(&self) -> Option<u16> {
        if let Some(ref index) = self.page_index {
            index.next_page(self.current_page)
        } else if self.current_page < MAX_PAGE {
            Some(self.current_page + 1)
        } else {
            None
        }
    }

    fn prev_page_number(&self) -> Option<u16> {
        if let Some(ref index) = self.page_index {
            index.prev_page(self.current_page)
        } else if self.current_page > MIN_PAGE {
            Some(self.current_page - 1)
        } else {
            None
        }
    }

    fn max_part_for_current_page(&self) -> u16 {
        self.page_index
            .as_ref()
            .and_then(|idx| idx.sub_page_count(self.current_page))
            .unwrap_or(MAX_FALLBACK_PART)
    }
}

fn main() -> Result<()> {
    install_panic_hook();

    // Create picker before entering raw mode to allow stdio queries
    let picker = Picker::from_query_stdio().unwrap_or_else(|_| Picker::from_fontsize((8, 16)));

    let (cmd_tx, resp_rx) = spawn_worker()?;

    let _guard = TerminalGuard::enter()?;
    let backend = CrosstermBackend::new(io::stdout());
    let mut terminal = Terminal::new(backend)?;

    let mut app = App::new(picker, cmd_tx, resp_rx);
    app.request_index();
    app.navigate_to(MIN_PAGE, 1, true);

    let res = run_app(&mut terminal, &mut app);
    let _ = terminal.show_cursor();
    drop(_guard);

    if let Err(err) = res {
        eprintln!("Error: {:?}", err);
    }

    Ok(())
}

fn run_app<B: ratatui::backend::Backend>(
    terminal: &mut Terminal<B>,
    app: &mut App,
) -> Result<()> {
    loop {
        app.poll_responses();
        terminal.draw(|f| ui(f, app))?;

        if event::poll(Duration::from_millis(50))? {
            if let Event::Key(key) = event::read()? {
                if key.kind != KeyEventKind::Press {
                    continue;
                }

                match key.code {
                    KeyCode::Char('q') => return Ok(()),
                    KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                        return Ok(())
                    }
                    KeyCode::Char('c') => {
                        app.clear_cache_and_reload();
                    }
                    KeyCode::Char('v') => {
                        app.toggle_display_mode();
                    }
                    KeyCode::Left => {
                        if let Some(prev) = app.prev_page_number() {
                            app.navigate_to(prev, 1, true);
                        }
                    }
                    KeyCode::Right => {
                        if let Some(next) = app.next_page_number() {
                            app.navigate_to(next, 1, true);
                        }
                    }
                    KeyCode::Up => {
                        if app.current_part > 1 {
                            app.navigate_to(app.current_page, app.current_part - 1, true);
                        }
                    }
                    KeyCode::Down => {
                        let max_part = app.max_part_for_current_page();
                        if app.current_part < max_part {
                            app.navigate_to(app.current_page, app.current_part + 1, true);
                        }
                    }
                    KeyCode::PageDown | KeyCode::Char('j')
                        if app.display_mode == DisplayMode::Text =>
                    {
                        app.scroll_offset = app.scroll_offset.saturating_add(1);
                    }
                    KeyCode::PageUp | KeyCode::Char('k')
                        if app.display_mode == DisplayMode::Text =>
                    {
                        app.scroll_offset = app.scroll_offset.saturating_sub(1);
                    }
                    KeyCode::Char(c) if c.is_ascii_digit() => {
                        app.message = None;
                        if app.page_input_buffer.len() < 3 {
                            app.page_input_buffer.push(c);
                        }
                    }
                    KeyCode::Enter => {
                        if !app.page_input_buffer.is_empty() {
                            match parse_page_input(&app.page_input_buffer) {
                                Ok(page) => app.navigate_to(page, 1, true),
                                Err(msg) => app.message = Some(msg),
                            }
                            app.page_input_buffer.clear();
                        }
                    }
                    KeyCode::Backspace => {
                        app.page_input_buffer.pop();
                    }
                    KeyCode::Esc => {
                        app.page_input_buffer.clear();
                        app.message = None;
                    }
                    _ => {}
                }
            }
        }
    }
}

fn parse_page_input(input: &str) -> Result<u16, String> {
    match input.parse::<u16>() {
        Ok(page) if (MIN_PAGE..=MAX_PAGE).contains(&page) => Ok(page),
        _ => Err(format!("Page must be between {}-{}", MIN_PAGE, MAX_PAGE)),
    }
}

fn ui(f: &mut ratatui::Frame, app: &mut App) {
    let size = f.area();

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Min(0),
            Constraint::Length(1),
        ])
        .split(size);

    let sub_page_label = match app
        .page_index
        .as_ref()
        .and_then(|idx| idx.sub_page_count(app.current_page))
    {
        Some(total) if total > 1 => format!(" ({}/{})", app.current_part, total),
        _ if app.current_part > 1 => format!(".{}", app.current_part),
        _ => String::new(),
    };

    let mode_tag = match app.display_mode {
        DisplayMode::Text => "TEXT",
        DisplayMode::Image => "IMAGE",
    };

    let header_text = format!(
        "  TELEVIDEO RAI - Page {}{} [{}]",
        app.current_page, sub_page_label, mode_tag
    );

    let header_right = if let Some(ref err) = app.error {
        format!("ERROR: {}  ", err)
    } else if app.loading {
        "Loading...  ".to_string()
    } else {
        String::new()
    };

    let header_line = create_bar(&header_text, &header_right, size.width);
    let header = Paragraph::new(header_line).style(Style::default().bg(BAR_BG).fg(Color::White));
    f.render_widget(header, chunks[0]);

    let content_area = chunks[1];
    if app.loading {
        render_centered_notice(f, content_area, "Loading page...", Color::Yellow);
    } else if let Some(ref err) = app.error {
        render_centered_notice(f, content_area, err, Color::Red);
    } else {
        match app.display_mode {
            DisplayMode::Text => {
                if let Some(ref page_content) = app.content {
                    if page_content.is_graphical_only {
                        let hint = if app.max_part_for_current_page() > app.current_part {
                            "Graphical page — press [v] for image view, or [↓] for next sub-page"
                        } else {
                            "Graphical page — press [v] for image view"
                        };
                        render_centered_notice(f, content_area, hint, Color::Cyan);
                    } else {
                        render_text_page(f, content_area, page_content, &mut app.scroll_offset);
                    }
                } else {
                    render_centered_notice(f, content_area, "No text content loaded", Color::DarkGray);
                }
            }
            DisplayMode::Image => {
                if let Some(ref mut image_state) = app.image_state {
                    let image_widget = StatefulImage::default().resize(Resize::Scale(None));
                    f.render_stateful_widget(image_widget, content_area, image_state);
                } else {
                    render_centered_notice(f, content_area, "No image loaded", Color::DarkGray);
                }
            }
        }
    }

    let footer_text = if let Some(ref msg) = app.message {
        format!("  {}", msg)
    } else if !app.page_input_buffer.is_empty() {
        format!("  Go to page: {}_", app.page_input_buffer)
    } else {
        "  [←/→] Page  [↑/↓] Sub-page  [0-9] Jump  [v] Toggle view  [c] Clear cache  [q] Quit"
            .to_string()
    };

    let footer_line = create_bar(&footer_text, "", size.width);
    let footer = Paragraph::new(footer_line).style(Style::default().bg(BAR_BG).fg(Color::White));
    f.render_widget(footer, chunks[2]);
}

fn render_centered_notice(
    f: &mut ratatui::Frame,
    area: ratatui::layout::Rect,
    text: &str,
    color: Color,
) {
    let available_width = area.width as usize;
    let wrapped = wrap_text(text, available_width.saturating_sub(4).clamp(1, MAX_TEXT_COLUMN_WIDTH));
    let vertical_padding = (area.height as usize).saturating_sub(wrapped.len()) / 2;

    let mut lines: Vec<Line> = vec![Line::from(""); vertical_padding];
    for line in wrapped {
        let pad = available_width.saturating_sub(line.width()) / 2;
        lines.push(Line::from(Span::styled(
            format!("{}{}", " ".repeat(pad), line),
            Style::default().fg(color),
        )));
    }

    let widget = Paragraph::new(lines)
        .block(Block::default())
        .style(Style::default().bg(Color::Black));
    f.render_widget(widget, area);
}

fn render_text_page(
    f: &mut ratatui::Frame,
    area: ratatui::layout::Rect,
    page: &TelevideoPage,
    scroll_offset: &mut u16,
) {
    let available_width = area.width as usize;
    let available_height = area.height as usize;
    let column_width = available_width
        .saturating_sub(4)
        .clamp(1, MAX_TEXT_COLUMN_WIDTH);

    let mut formatted: Vec<(String, Style)> = Vec::new();

    if let Some(ref title) = page.title {
        let title_style = Style::default()
            .fg(Color::Yellow)
            .add_modifier(Modifier::BOLD);
        for wrapped in wrap_text(title, column_width) {
            formatted.push((wrapped, title_style));
        }
        if !page.lines.is_empty() {
            formatted.push((String::new(), Style::default().fg(Color::White)));
        }
    }

    let body_style = Style::default().fg(Color::White);
    for raw_line in &page.lines {
        if raw_line.trim().is_empty() {
            formatted.push((String::new(), body_style));
        } else {
            for wrapped in wrap_text(raw_line, column_width) {
                formatted.push((wrapped, body_style));
            }
        }
    }

    let block_width = formatted
        .iter()
        .map(|(line, _)| line.width())
        .max()
        .unwrap_or(0)
        .min(available_width);
    let left_padding = available_width.saturating_sub(block_width) / 2;
    let pad_str = " ".repeat(left_padding);

    let total_lines = formatted.len();
    let max_scroll = total_lines.saturating_sub(available_height);
    let clamped_scroll = (*scroll_offset as usize).min(max_scroll);
    *scroll_offset = u16::try_from(clamped_scroll).unwrap_or(u16::MAX);

    let vertical_padding = if total_lines < available_height {
        (available_height - total_lines) / 2
    } else {
        0
    };

    let mut rendered_lines: Vec<Line> = vec![Line::from(""); vertical_padding];
    for (line_text, style) in formatted {
        rendered_lines.push(Line::from(Span::styled(
            format!("{}{}", pad_str, line_text),
            style,
        )));
    }

    let text = Paragraph::new(rendered_lines)
        .block(Block::default())
        .style(Style::default().fg(Color::White).bg(Color::Black))
        .scroll((*scroll_offset, 0));
    f.render_widget(text, area);
}

fn wrap_text(text: &str, max_width: usize) -> Vec<String> {
    if max_width == 0 {
        return vec![String::new()];
    }

    let mut lines = Vec::new();
    let mut current = String::new();
    let mut current_width = 0;

    for word in text.split_whitespace() {
        let word_width = word.width();

        if current.is_empty() {
            if word_width <= max_width {
                current.push_str(word);
                current_width = word_width;
            } else {
                // Hard-break a single word wider than max_width.
                for ch in word.chars() {
                    let ch_width = ch.width().unwrap_or(0);
                    if current_width + ch_width > max_width && !current.is_empty() {
                        lines.push(std::mem::take(&mut current));
                        current_width = 0;
                    }
                    current.push(ch);
                    current_width += ch_width;
                }
            }
        } else if current_width + 1 + word_width <= max_width {
            current.push(' ');
            current.push_str(word);
            current_width += 1 + word_width;
        } else {
            lines.push(std::mem::take(&mut current));
            if word_width <= max_width {
                current.push_str(word);
                current_width = word_width;
            } else {
                current_width = 0;
                for ch in word.chars() {
                    let ch_width = ch.width().unwrap_or(0);
                    if current_width + ch_width > max_width && !current.is_empty() {
                        lines.push(std::mem::take(&mut current));
                        current_width = 0;
                    }
                    current.push(ch);
                    current_width += ch_width;
                }
            }
        }
    }

    if !current.is_empty() || lines.is_empty() {
        lines.push(current);
    }

    lines
}

fn truncate_to_width(s: &str, max_width: usize) -> String {
    let mut out = String::new();
    let mut width = 0;
    for ch in s.chars() {
        let ch_w = ch.width().unwrap_or(0);
        if width + ch_w > max_width {
            break;
        }
        out.push(ch);
        width += ch_w;
    }
    out
}

fn create_bar(left: &str, right: &str, width: u16) -> Line<'static> {
    let width = width as usize;
    let left_w = left.width();
    let right_w = right.width();

    let bar_text = if left_w + right_w <= width {
        let padding = " ".repeat(width - left_w - right_w);
        format!("{}{}{}", left, padding, right)
    } else if right_w < width {
        let avail_left = width.saturating_sub(right_w + 1);
        let truncated_left = truncate_to_width(left, avail_left);
        let pad = " ".repeat(width.saturating_sub(truncated_left.width() + right_w));
        format!("{}{}{}", truncated_left, pad, right)
    } else {
        truncate_to_width(right, width)
    };

    Line::from(vec![Span::styled(
        bar_text,
        Style::default().bg(BAR_BG).fg(Color::White),
    )])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_page_input_bounds() {
        assert_eq!(parse_page_input("100"), Ok(100));
        assert_eq!(parse_page_input("899"), Ok(899));
        assert!(parse_page_input("99").is_err());
        assert!(parse_page_input("900").is_err());
        assert!(parse_page_input("99999").is_err());
        assert!(parse_page_input("abc").is_err());
    }

    #[test]
    fn create_bar_uses_display_width_for_unicode() {
        let line = create_bar("  [←/→] Città", "OK  ", 30);
        let text: String = line.spans.iter().map(|s| s.content.as_ref()).collect();
        assert_eq!(text.width(), 30);
        assert!(text.starts_with("  [←/→] Città"));
        assert!(text.ends_with("OK  "));
    }

    #[test]
    fn create_bar_truncates_gracefully_on_narrow_width() {
        let line = create_bar("  TELEVIDEO RAI - Page 100", "ERROR: timeout  ", 20);
        let text: String = line.spans.iter().map(|s| s.content.as_ref()).collect();
        assert!(text.width() <= 20);
        assert!(text.ends_with("ERROR: timeout  "));
    }

    #[test]
    fn wrap_text_preserves_words_and_unicode_width() {
        let wrapped = wrap_text("Cinque persone sono state uccise a Città di Castello", 20);
        assert!(wrapped.iter().all(|l| l.width() <= 20));
        assert_eq!(
            wrapped.join(" "),
            "Cinque persone sono state uccise a Città di Castello"
        );
    }
}

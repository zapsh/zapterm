use gpui_kit as gpui;

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::sync::Mutex;
use std::time::Duration;

use alacritty_terminal::{
    event::{Event, EventListener},
    grid::Dimensions,
    term::{cell::Flags, Config as TermConfig, Term},
    vte::ansi::{Color, NamedColor, Processor},
};
use anyhow::{Context as AnyhowContext, Result};
use crossbeam_channel::{unbounded, Receiver, Sender};
use gpui::prelude::*;
use gpui::{
    div, hsla, px, App, AsyncApp, Context, DefiniteLength, FocusHandle, Focusable, FontStyle,
    FontWeight, HighlightStyle, Hsla, KeyDownEvent, SharedString, StyledText, StrikethroughStyle,
    TextStyle, UnderlineStyle, WeakEntity, WhiteSpace, Window,
};
use portable_pty::{native_pty_system, CommandBuilder, PtySize};

use crate::host::HostConfig;
use crate::ssh::SshTerminal;

const FONT_FAMILY: &str = "JetBrains Mono";
const FONT_SIZE_PX: f32 = 14.0;
const LINE_HEIGHT_PX: f32 = 20.0;

pub(crate) struct TermDimensions {
    pub(crate) columns: usize,
    pub(crate) lines: usize,
}

impl Dimensions for TermDimensions {
    fn total_lines(&self) -> usize {
        self.lines
    }
    fn screen_lines(&self) -> usize {
        self.lines
    }
    fn columns(&self) -> usize {
        self.columns
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct CellStyle {
    bold: bool,
    italic: bool,
    underline: bool,
    strike: bool,
    dim: bool,
    inverse: bool,
}

impl Default for CellStyle {
    fn default() -> Self {
        Self {
            bold: false,
            italic: false,
            underline: false,
            strike: false,
            dim: false,
            inverse: false,
        }
    }
}

fn rgb_hsla(r: u8, g: u8, b: u8) -> Hsla {
    hsla(
        r as f32 / 255.0,
        g as f32 / 255.0,
        b as f32 / 255.0,
        1.0,
    )
}

fn named_color(name: NamedColor) -> Hsla {
    match name {
        NamedColor::Black => rgb_hsla(30, 30, 30),
        NamedColor::Red => rgb_hsla(204, 85, 85),
        NamedColor::Green => rgb_hsla(106, 153, 85),
        NamedColor::Yellow => rgb_hsla(216, 166, 87),
        NamedColor::Blue => rgb_hsla(92, 138, 195),
        NamedColor::Magenta => rgb_hsla(160, 113, 188),
        NamedColor::Cyan => rgb_hsla(86, 175, 177),
        NamedColor::White | NamedColor::Foreground | NamedColor::BrightForeground => {
            rgb_hsla(212, 212, 212)
        }
        NamedColor::BrightBlack | NamedColor::DimBlack => rgb_hsla(85, 85, 85),
        NamedColor::BrightRed | NamedColor::DimRed => rgb_hsla(241, 118, 118),
        NamedColor::BrightGreen | NamedColor::DimGreen => rgb_hsla(153, 199, 130),
        NamedColor::BrightYellow | NamedColor::DimYellow => rgb_hsla(241, 197, 120),
        NamedColor::BrightBlue | NamedColor::DimBlue => rgb_hsla(137, 180, 230),
        NamedColor::BrightMagenta | NamedColor::DimMagenta => rgb_hsla(199, 154, 219),
        NamedColor::BrightCyan | NamedColor::DimCyan => rgb_hsla(137, 221, 221),
        NamedColor::BrightWhite | NamedColor::DimForeground => rgb_hsla(242, 242, 242),
        NamedColor::Background | NamedColor::Cursor => rgb_hsla(30, 30, 30),
        _ => rgb_hsla(212, 212, 212),
    }
}

fn indexed_color(i: u8) -> Hsla {
    match i {
        0..=15 => named_color(match i {
            0 => NamedColor::Black,
            1 => NamedColor::Red,
            2 => NamedColor::Green,
            3 => NamedColor::Yellow,
            4 => NamedColor::Blue,
            5 => NamedColor::Magenta,
            6 => NamedColor::Cyan,
            7 => NamedColor::White,
            8 => NamedColor::BrightBlack,
            9 => NamedColor::BrightRed,
            10 => NamedColor::BrightGreen,
            11 => NamedColor::BrightYellow,
            12 => NamedColor::BrightBlue,
            13 => NamedColor::BrightMagenta,
            14 => NamedColor::BrightCyan,
            _ => NamedColor::BrightWhite,
        }),
        16..=231 => {
            let v = i - 16;
            let levels = [0u8, 95, 135, 175, 215, 255];
            let r = levels[(v / 36) as usize];
            let g = levels[((v % 36) / 6) as usize];
            let b = levels[(v % 6) as usize];
            rgb_hsla(r, g, b)
        }
        _ => {
            let v = 8 + (i as u32 - 232) * 10;
            rgb_hsla(v as u8, v as u8, v as u8)
        }
    }
}

fn to_hsla(color: Color, default: Hsla) -> Hsla {
    match color {
        Color::Spec(rgb) => rgb_hsla(rgb.r, rgb.g, rgb.b),
        Color::Named(name) => named_color(name),
        Color::Indexed(i) => indexed_color(i),
    }
    .opacity(default.a)
}

pub(crate) struct TermListener {
    pub(crate) wake_tx: Sender<()>,
    pub(crate) response_tx: Sender<String>,
    pub(crate) size: std::sync::Arc<Mutex<(u16, u16)>>,
}

impl EventListener for TermListener {
    fn send_event(&self, event: Event) {
        match event {
            Event::Wakeup => {
                let _ = self.wake_tx.try_send(());
            }
            Event::PtyWrite(text) => {
                let _ = self.response_tx.try_send(text);
            }
            Event::TextAreaSizeRequest(formatter) => {
                let (cols, rows) = *self.size.lock().unwrap_or_else(|e| e.into_inner());
                let size = alacritty_terminal::event::WindowSize {
                    num_lines: rows,
                    num_cols: cols,
                    cell_width: (FONT_SIZE_PX * 0.62) as u16,
                    cell_height: LINE_HEIGHT_PX as u16,
                };
                let _ = self.response_tx.try_send(formatter(size));
            }
            _ => {}
        }
    }
}

pub struct TerminalBackend {
    term: Term<TermListener>,
    parser: Processor,
    writer: Mutex<Box<dyn Write + Send>>,
    master: Box<dyn portable_pty::MasterPty + Send>,
    output_rx: Receiver<Vec<u8>>,
    wake_rx: Receiver<()>,
    response_rx: Receiver<String>,
    shared_size: std::sync::Arc<Mutex<(u16, u16)>>,
    cols: usize,
    rows: usize,
}

impl TerminalBackend {
    pub fn new(cols: usize, rows: usize) -> Result<Self> {
        let (wake_tx, wake_rx) = unbounded();
        let (response_tx, response_rx) = unbounded();
        let shared_size = std::sync::Arc::new(Mutex::new((cols as u16, rows as u16)));
        let size = TermDimensions {
            columns: cols,
            lines: rows,
        };
        let term = Term::new(
            TermConfig::default(),
            &size,
            TermListener {
                wake_tx,
                response_tx,
                size: shared_size.clone(),
            },
        );
        let parser = Processor::new();

        let pty_system = native_pty_system();
        let pair = pty_system
            .openpty(PtySize {
                rows: rows as u16,
                cols: cols as u16,
                pixel_width: 0,
                pixel_height: 0,
            })
            .context("failed to open PTY")?;

        let shell = std::env::var("SHELL").unwrap_or_else(|_| {
            #[cfg(windows)]
            {
                std::env::var("COMSPEC").unwrap_or_else(|_| "cmd.exe".to_string())
            }
            #[cfg(not(windows))]
            {
                "/bin/bash".to_string()
            }
        });
        log::info!("Spawning shell: {} ({}x{})", shell, cols, rows);
        let mut child = pair
            .slave
            .spawn_command(CommandBuilder::new(&shell))
            .context("failed to spawn shell")?;
        drop(pair.slave);

        let mut reader = pair.master.try_clone_reader()?;
        let writer = pair.master.take_writer()?;
        let master = pair.master;

        let (output_tx, output_rx) = unbounded();
        std::thread::spawn(move || {
            let mut buf = [0u8; 8192];
            loop {
                match reader.read(&mut buf) {
                    Ok(0) => {
                        log::debug!("PTY reader EOF");
                        break;
                    }
                    Err(err) => {
                        log::debug!("PTY reader error: {}", err);
                        break;
                    }
                    Ok(n) => {
                        log::debug!("PTY reader got {} bytes: {:02x?}", n, &buf[..n]);
                        if output_tx.send(buf[..n].to_vec()).is_err() {
                            break;
                        }
                    }
                }
            }
        });
        std::thread::spawn(move || {
            let _ = child.wait();
        });

        Ok(Self {
            term,
            parser,
            writer: Mutex::new(writer),
            master,
            output_rx,
            wake_rx,
            response_rx,
            shared_size,
            cols,
            rows,
        })
    }

    pub fn poll(&mut self) -> bool {
        let mut changed = false;
        while let Ok(bytes) = self.output_rx.try_recv() {
            self.parser.advance(&mut self.term, &bytes);
            changed = true;
        }
        while let Ok(response) = self.response_rx.try_recv() {
            if let Ok(mut writer) = self.writer.lock() {
                let _ = writer.write_all(response.as_bytes());
                let _ = writer.flush();
            }
        }
        while self.wake_rx.try_recv().is_ok() {
            changed = true;
        }
        changed
    }

    pub fn write(&self, bytes: &[u8]) {
        if let Ok(mut writer) = self.writer.lock() {
            let _ = writer.write_all(bytes);
            let _ = writer.flush();
        }
    }

    pub fn resize(&mut self, cols: usize, rows: usize) -> bool {
        if cols == self.cols && rows == self.rows {
            return false;
        }
        self.cols = cols;
        self.rows = rows;
        if let Ok(mut shared) = self.shared_size.lock() {
            *shared = (cols as u16, rows as u16);
        }
        let size = TermDimensions {
            columns: cols,
            lines: rows,
        };
        self.term.resize(size);
        let _ = self.master.resize(PtySize {
            rows: rows as u16,
            cols: cols as u16,
            pixel_width: 0,
            pixel_height: 0,
        });
        true
    }

    pub fn term(&self) -> &Term<TermListener> {
        &self.term
    }

    pub fn dimensions(&self) -> (usize, usize) {
        (self.cols, self.rows)
    }

}

pub enum SessionBackend {
    Local(TerminalBackend),
    Ssh(SshTerminal),
}

impl SessionBackend {
    fn poll(&mut self) -> bool {
        match self {
            Self::Local(backend) => backend.poll(),
            Self::Ssh(backend) => backend.poll(),
        }
    }

    fn write(&self, bytes: &[u8]) {
        match self {
            Self::Local(backend) => backend.write(bytes),
            Self::Ssh(backend) => backend.write(bytes),
        }
    }

    fn resize(&mut self, cols: usize, rows: usize) -> bool {
        match self {
            Self::Local(backend) => backend.resize(cols, rows),
            Self::Ssh(backend) => backend.resize(cols, rows),
        }
    }

    fn term(&self) -> &Term<TermListener> {
        match self {
            Self::Local(backend) => backend.term(),
            Self::Ssh(backend) => backend.term(),
        }
    }

    fn dimensions(&self) -> (usize, usize) {
        match self {
            Self::Local(backend) => backend.dimensions(),
            Self::Ssh(backend) => backend.dimensions(),
        }
    }
}

fn keystroke_to_bytes(event: &KeyDownEvent) -> Vec<u8> {
    let key = event.keystroke.key.as_str();
    let mods = event.keystroke.modifiers;

    let special = match key {
        "enter" => Some(b"\r".as_slice()),
        "backspace" => {
            if mods.control {
                Some(b"\x08".as_slice())
            } else {
                Some(b"\x7f".as_slice())
            }
        }
        "tab" => Some(b"\t".as_slice()),
        "escape" => Some(b"\x1b".as_slice()),
        "up" => Some(b"\x1b[A".as_slice()),
        "down" => Some(b"\x1b[B".as_slice()),
        "right" => Some(b"\x1b[C".as_slice()),
        "left" => Some(b"\x1b[D".as_slice()),
        "home" => Some(b"\x1b[H".as_slice()),
        "end" => Some(b"\x1b[F".as_slice()),
        "pageup" => Some(b"\x1b[5~".as_slice()),
        "pagedown" => Some(b"\x1b[6~".as_slice()),
        "delete" => Some(b"\x1b[3~".as_slice()),
        "insert" => Some(b"\x1b[2~".as_slice()),
        _ => None,
    };
    if let Some(bytes) = special {
        return bytes.to_vec();
    }

    if let Ok(n) = key.strip_prefix('f').unwrap_or("").parse::<u8>() {
        if (1..=12).contains(&n) {
            let seq: &[u8] = match n {
                1 => b"\x1bOP",
                2 => b"\x1bOQ",
                3 => b"\x1bOR",
                4 => b"\x1bOS",
                5 => b"\x1b[15~",
                6 => b"\x1b[17~",
                7 => b"\x1b[18~",
                8 => b"\x1b[19~",
                9 => b"\x1b[20~",
                10 => b"\x1b[21~",
                11 => b"\x1b[23~",
                _ => b"\x1b[24~",
            };
            return seq.to_vec();
        }
    }

    if let Some(text) = &event.keystroke.key_char {
        if mods.control && !mods.alt {
            if let Some(ch) = text.chars().next() {
                if ch.is_ascii_alphabetic() {
                    return vec![ch.to_ascii_lowercase() as u8 & 0x1f];
                }
            }
        }
        let mut bytes = Vec::new();
        if mods.alt {
            bytes.push(0x1b);
        }
        bytes.extend_from_slice(text.as_bytes());
        return bytes;
    }

    Vec::new()
}

pub struct TerminalView {
    backend: SessionBackend,
    focus_handle: FocusHandle,
    available_width: f32,
    available_height: f32,
}

impl TerminalView {
    pub fn new(_window: &mut Window, cx: &mut Context<Self>) -> Result<Self> {
        let backend = SessionBackend::Local(TerminalBackend::new(80, 24)?);
        Ok(Self::from_backend(backend, cx))
    }

    pub fn new_ssh(
        config: HostConfig,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<Self> {
        let backend = SessionBackend::Ssh(SshTerminal::new(config, 80, 24)?);
        Ok(Self::from_backend(backend, cx))
    }

    fn from_backend(backend: SessionBackend, cx: &mut Context<Self>) -> Self {
        let view = Self {
            backend,
            focus_handle: cx.focus_handle(),
            available_width: 1000.0,
            available_height: 600.0,
        };

        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(16))
                    .await;
                let changed = this
                    .update(cx, |view, _| view.backend.poll())
                    .unwrap_or(false);
                if changed {
                    this.update(cx, |_, cx| cx.notify()).ok();
                }
            }
        })
        .detach();

        view
    }

    pub fn set_available_size(&mut self, width: f32, height: f32) {
        self.available_width = width.max(200.0);
        self.available_height = height.max(100.0);
    }

    pub fn dimensions(&self) -> (usize, usize) {
        self.backend.dimensions()
    }

    fn on_key(&mut self, event: &KeyDownEvent, _window: &mut Window, _cx: &mut Context<Self>) {
        let bytes = keystroke_to_bytes(event);
        if !bytes.is_empty() {
            self.backend.write(&bytes);
        }
    }

    fn sync_size(&mut self) {
        let cell_width = FONT_SIZE_PX * 0.62;
        let cols = ((self.available_width - 16.0) / cell_width)
            .floor()
            .max(20.0) as usize;
        let rows = ((self.available_height - 16.0) / LINE_HEIGHT_PX)
            .floor()
            .max(5.0) as usize;
        if self.backend.resize(cols, rows) {
            log::debug!("Terminal resized to {}x{}", cols, rows);
        }
    }
}

impl Focusable for TerminalView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for TerminalView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.sync_size();

        let default_fg = rgb_hsla(212, 212, 212);
        let default_bg = rgb_hsla(30, 30, 30);
        let content = self.backend.term().renderable_content();
        let cursor = content.cursor;

        let mut by_line: BTreeMap<i32, Vec<_>> = BTreeMap::new();
        for indexed in content.display_iter {
            by_line
                .entry(indexed.point.line.0)
                .or_default()
                .push((indexed.point, indexed.cell));
        }

        let mut rows = Vec::new();
        for (_, cells) in by_line {
            let mut text = String::new();
            let mut highlights: Vec<(std::ops::Range<usize>, HighlightStyle)> = Vec::new();
            let mut current: Option<(Hsla, Hsla, CellStyle, usize)> = None;

            for (point, cell) in cells {
                if cell.flags.contains(Flags::WIDE_CHAR_SPACER) {
                    continue;
                }
                let ch = cell.c;
                if ch == '\0' || ch == '\n' || ch == '\r' {
                    continue;
                }

                let is_cursor = point == cursor.point
                    && !matches!(
                        cursor.shape,
                        alacritty_terminal::vte::ansi::CursorShape::Hidden
                    );
                let mut fg = to_hsla(cell.fg, default_fg);
                let mut bg = to_hsla(cell.bg, default_bg);
                let mut style = CellStyle {
                    bold: cell.flags.contains(Flags::BOLD),
                    italic: cell.flags.contains(Flags::ITALIC),
                    underline: cell.flags.contains(Flags::UNDERLINE)
                        || cell.flags.contains(Flags::DOUBLE_UNDERLINE),
                    strike: cell.flags.contains(Flags::STRIKEOUT),
                    dim: cell.flags.contains(Flags::DIM),
                    inverse: cell.flags.contains(Flags::INVERSE),
                };

                if style.inverse {
                    std::mem::swap(&mut fg, &mut bg);
                    style.inverse = false;
                }
                if is_cursor {
                    std::mem::swap(&mut fg, &mut bg);
                }
                if cell.flags.contains(Flags::HIDDEN) {
                    fg = bg;
                }

                let start = text.len();
                let changed = current
                    .as_ref()
                    .map(|(cf, cb, cs, _)| *cf != fg || *cb != bg || *cs != style)
                    .unwrap_or(true);
                if changed {
                    if let Some((cf, cb, cs, run_start)) = current.take() {
                        if run_start < start {
                            highlights.push((run_start..start, to_highlight(cf, cb, cs)));
                        }
                    }
                    current = Some((fg, bg, style, start));
                }
                text.push(ch);
            }
            if let Some((fg, bg, style, run_start)) = current {
                if run_start < text.len() {
                    highlights.push((run_start..text.len(), to_highlight(fg, bg, style)));
                }
            }

            let text_style = TextStyle {
                color: default_fg,
                font_family: SharedString::from(FONT_FAMILY),
                font_size: px(FONT_SIZE_PX).into(),
                line_height: DefiniteLength::from(px(LINE_HEIGHT_PX)),
                white_space: WhiteSpace::Nowrap,
                ..Default::default()
            };

            rows.push(
                div()
                    .h(px(LINE_HEIGHT_PX))
                    .w_full()
                    .overflow_hidden()
                    .child(StyledText::new(text).with_default_highlights(&text_style, highlights)),
            );
        }

        let focused = self.focus_handle.is_focused(window);
        div()
            .id("terminal-view")
            .relative()
            .flex()
            .flex_col()
            .size_full()
            .bg(default_bg)
            .p_2()
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::on_key))
            .on_mouse_down(gpui::MouseButton::Left, cx.listener(|this, _, window, cx| {
                this.focus_handle.focus(window, cx);
            }))
            .border_1()
            .border_color(if focused {
                rgb_hsla(92, 138, 195)
            } else {
                rgb_hsla(50, 50, 50)
            })
            .children(rows)
    }
}

fn to_highlight(fg: Hsla, bg: Hsla, style: CellStyle) -> HighlightStyle {
    HighlightStyle {
        color: Some(fg),
        background_color: Some(bg),
        font_weight: if style.bold {
            Some(FontWeight::BOLD)
        } else {
            None
        },
        font_style: if style.italic {
            Some(FontStyle::Italic)
        } else {
            None
        },
        underline: if style.underline {
            Some(UnderlineStyle {
                thickness: px(1.0),
                color: None,
                wavy: false,
            })
        } else {
            None
        },
        strikethrough: if style.strike {
            Some(StrikethroughStyle {
                thickness: px(1.0),
                color: None,
            })
        } else {
            None
        },
        fade_out: if style.dim { Some(0.5) } else { None },
    }
}

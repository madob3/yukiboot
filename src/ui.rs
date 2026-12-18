//! Console boot menu. Entry indices are menu positions, never EFI IDs.
use std::io::{self, IsTerminal, Read, Write};
use std::os::fd::AsFd;
use std::time::{Duration, Instant};

use ratatui::backend::TermionBackend;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::termion::{self, clear, cursor, event::Key, raw::IntoRawMode, screen};
use ratatui::text::Line;
use ratatui::widgets::{List, ListState};
use ratatui::{Frame, Terminal, TerminalOptions, Viewport};

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum Choice {
    Continue,
    Reset,
    Entry(usize),
    Firmware,
}

struct Menu<'a> {
    items: Vec<(&'a str, Choice)>,
    state: ListState,
    width: u16,
}

impl<'a> Menu<'a> {
    fn new(labels: &[&'a str], default: Option<usize>, firmware: bool) -> Self {
        let mut items = vec![("Continue booting", Choice::Reset)];
        items.extend(
            labels
                .iter()
                .enumerate()
                .map(|(i, &s)| (s, Choice::Entry(i))),
        );
        if firmware {
            items.push(("Reboot Into Firmware Interface", Choice::Firmware));
        }
        let selected = default.filter(|&i| i < labels.len()).map_or(0, |i| i + 1);
        let width = items
            .iter()
            .map(|(s, _)| Line::from(*s).width())
            .max()
            .unwrap_or(0);
        Self {
            items,
            state: ListState::default().with_selected(Some(selected)),
            width: u16::try_from(width + 6).unwrap_or(u16::MAX),
        }
    }

    fn selected(&self) -> Choice {
        self.items[self.state.selected().unwrap_or(0)].1
    }

    fn timeout(&self) -> Choice {
        // Only an explicit selection of Continue clears the saved default.
        match self.selected() {
            Choice::Reset => Choice::Continue,
            choice => choice,
        }
    }

    fn key(&mut self, key: Key, page: usize) -> Option<Choice> {
        use Key::*;
        let index = self.state.selected().unwrap_or(0);
        let last = self.items.len() - 1;
        let next = match key {
            Up | Char('k') => index.saturating_sub(1),
            Down | Char('j') => (index + 1).min(last),
            PageUp => index.saturating_sub(page),
            PageDown => (index + page).min(last),
            Home => 0,
            End => last,
            Char('\n') | Right => return Some(self.selected()),
            Char('0') => return Some(Choice::Reset),
            Char(n @ '1'..='9') => {
                let choice = self.items.get(n as usize - '0' as usize)?.1;
                return matches!(choice, Choice::Entry(_)).then_some(choice);
            }
            Char('f') | F(2 | 10) | Delete if self.items[last].1 == Choice::Firmware => {
                return Some(Choice::Firmware);
            }
            _ => return None,
        };
        self.state.select(Some(next));
        None
    }

    fn draw(&mut self, frame: &mut Frame, remaining: Option<u64>) -> usize {
        let area = frame.area();
        // Reserve the footer even after cancellation so the selection stays put.
        let footer = if area.height >= 3 { 2 } else { 0 };
        let rows = self.items.len().min((area.height - footer) as usize) as u16;
        let width = self.width.min(area.width);
        let x = area.x + (area.width - width) / 2;
        let y = area.y + (area.height - rows - footer) / 2;
        let list = List::new(self.items.iter().map(|(s, _)| Line::from(*s).centered()))
            .highlight_style(Style::new().reversed());
        frame.render_stateful_widget(list, Rect::new(x, y, width, rows), &mut self.state);
        if footer != 0
            && let Some(seconds) = remaining
        {
            let rule = width.saturating_add(6).min(area.width);
            let left = area.x + (area.width - rule) / 2;
            frame.render_widget(
                Line::from("─".repeat(rule.into())),
                Rect::new(left, y + rows, rule, 1),
            );
            frame.render_widget(
                Line::from(format!("Boot in {seconds}s")).centered(),
                Rect::new(left, y + rows + 1, rule, 1),
            );
        }
        rows.into()
    }
}

pub struct Console {
    restore: bool,
}

impl Console {
    pub fn keep_screen(mut self) {
        self.restore = false;
    }
}

impl Drop for Console {
    fn drop(&mut self) {
        if !self.restore {
            return;
        }
        let mut out = io::stdout().lock();
        let _ = write!(
            out,
            "{}{}{}{}",
            clear::All,
            cursor::Goto(1, 1),
            screen::ToMainScreen,
            cursor::Show
        );
        let _ = out.flush();
    }
}

// Serial reads can split an escape sequence. Keep partial keys across polls
// without letting a blocking input iterator stall the VT refresh timer.
#[derive(Default)]
struct Decoder {
    escape: Vec<u8>,
}

impl Decoder {
    fn push(&mut self, byte: u8) -> Option<Key> {
        if byte == 0x1b {
            self.escape.clear();
            self.escape.push(byte);
            return None;
        }
        if self.escape.is_empty() {
            return Some(Key::Char(if byte == b'\r' { '\n' } else { byte as char }));
        }
        if self.escape.len() < 8 {
            self.escape.push(byte);
        }
        if matches!(&self.escape[1..], b"[" | b"O" | b"[[") || (0x20..=0x3f).contains(&byte) {
            return None;
        }
        let key = match &self.escape[1..] {
            b"[A" | b"OA" => Some(Key::Up),
            b"[B" | b"OB" => Some(Key::Down),
            b"[C" | b"OC" => Some(Key::Right),
            b"[H" | b"OH" | b"[1~" | b"[7~" => Some(Key::Home),
            b"[F" | b"OF" | b"[4~" | b"[8~" => Some(Key::End),
            b"[5~" => Some(Key::PageUp),
            b"[6~" => Some(Key::PageDown),
            b"[3~" => Some(Key::Delete),
            b"OQ" | b"[[B" | b"[12~" => Some(Key::F(2)),
            b"[21~" => Some(Key::F(10)),
            _ => None,
        };
        self.escape.clear();
        key
    }
}

// Poll stdin directly: initrd processes may not have a controlling /dev/tty.
fn readable(wait: Duration) -> io::Result<bool> {
    let mut fd = libc::pollfd {
        fd: libc::STDIN_FILENO,
        events: libc::POLLIN,
        revents: 0,
    };
    let ms = wait.as_nanos().div_ceil(1_000_000) as i32;
    match unsafe { libc::poll(&mut fd, 1, ms) } {
        -1 => {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted {
                Ok(false)
            } else {
                Err(error)
            }
        }
        0 => Ok(false),
        _ if fd.revents & libc::POLLIN != 0 => Ok(true),
        _ => Err(io::Error::other("console disconnected")),
    }
}

// Kernel and initrd messages can scroll a Linux VT behind Ratatui's back.
fn text_console() -> bool {
    const KDGETMODE: libc::c_ulong = 0x4b3b;
    let mut mode: libc::c_int = -1;
    unsafe { libc::ioctl(1, KDGETMODE as _, &raw mut mode) == 0 && mode == 0 }
}

pub fn prompt(
    labels: &[&str],
    default: Option<usize>,
    firmware: bool,
    seconds: u32,
) -> io::Result<(Choice, Console)> {
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        return Err(io::Error::other("no interactive console"));
    }
    // Use an unbuffered handle so poll sees every pending keystroke.
    let mut input =
        std::fs::File::from(io::stdin().as_fd().try_clone_to_owned()?).into_raw_mode()?;
    let mut out = io::stdout();
    let console = Console { restore: true };
    write!(out, "{}{}", screen::ToAlternateScreen, clear::All)?;
    // Serial consoles in the initrd often report a zero-sized window.
    let viewport = match termion::terminal_size()? {
        (0, _) | (_, 0) => Viewport::Fixed(Rect::new(0, 0, 80, 24)),
        _ => Viewport::Fullscreen,
    };
    let mut terminal =
        Terminal::with_options(TermionBackend::new(&mut out), TerminalOptions { viewport })?;
    let repair = text_console();
    let mut bytes = [0; 128];
    let mut decoder = Decoder::default();
    let mut menu = Menu::new(labels, default, firmware);
    let mut deadline = (seconds != 0).then(|| Instant::now() + Duration::from_secs(seconds.into()));
    loop {
        let (remaining, tick) = if let Some(end) = deadline {
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok((menu.timeout(), console));
            }
            let seconds = left.as_secs() + u64::from(left.subsec_nanos() != 0);
            (Some(seconds), Some(end - Duration::from_secs(seconds - 1)))
        } else {
            (None, None)
        };
        let mut page = 0;
        terminal.draw(|frame| page = menu.draw(frame, remaining))?;
        // Termion has no resize events. Redraw periodically to pick up size changes.
        let refresh = Duration::from_millis(250);
        let wait = tick.map_or(refresh, |t| {
            t.saturating_duration_since(Instant::now()).min(refresh)
        });
        if !readable(wait)? {
            // A standalone Escape must not swallow the next keystroke.
            decoder.escape.clear();
            if repair {
                // Resize also invalidates the back buffer, without clear()'s
                // cursor query (Termion opens /dev/tty, absent in the initrd).
                terminal.resize(terminal.size()?.into())?;
            }
            continue;
        }
        let n = input.read(&mut bytes)?;
        if n == 0 {
            return Err(io::Error::other("console disconnected"));
        }
        deadline = None;
        for &byte in &bytes[..n] {
            if let Some(key) = decoder.push(byte)
                && let Some(choice) = menu.key(key, page)
            {
                return Ok((choice, console));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Choice, Decoder, Key::*, Menu, Terminal};
    use ratatui::backend::TestBackend;
    use ratatui::{buffer::Buffer, layout::Rect, style::Style};

    #[test]
    fn decode_serial_keys_across_reads() {
        let mut decoder = Decoder::default();
        let mut keys = Vec::new();
        for chunk in [b"j\x1b[".as_slice(), b"B\x1b[1", b"5~\x1b[6~\r"] {
            keys.extend(chunk.iter().filter_map(|&byte| decoder.push(byte)));
        }
        assert_eq!(keys, [Char('j'), Down, PageDown, Char('\n')]);
    }

    #[test]
    fn timeout_and_explicit_continue_are_distinct() {
        let mut menu = Menu::new(&[], Some(0), false);
        assert_eq!(menu.timeout(), Choice::Continue);
        assert_eq!(menu.key(Char('\n'), 1), Some(Choice::Reset));
        assert_eq!(menu.key(Char('f'), 1), None);
        let mut menu = Menu::new(&["Linux"], Some(0), true);
        assert_eq!(menu.timeout(), Choice::Entry(0));
        assert_eq!(menu.key(Char('2'), 3), None);
        assert_eq!(menu.key(Char('f'), 3), Some(Choice::Firmware));
    }

    #[test]
    fn navigate_beyond_the_old_shortcut_limit() {
        let mut menu = Menu::new(&["Linux"; 50], Some(45), true);
        for key in [Down, Char('j'), Up, Char('k')] {
            assert_eq!(menu.key(key, 5), None);
        }
        assert_eq!(menu.key(Right, 5), Some(Choice::Entry(45)));
        menu.key(PageDown, 5);
        assert_eq!(menu.selected(), Choice::Firmware);
        menu.key(PageUp, 5);
        assert_eq!(menu.selected(), Choice::Entry(45));
        menu.key(Home, 5);
        assert_eq!(menu.selected(), Choice::Reset);
        menu.key(End, 5);
        assert_eq!(menu.key(Char('\n'), 5), Some(Choice::Firmware));
    }

    #[test]
    fn centered_menu_and_countdown() {
        let mut menu = Menu::new(&["Arch Linux"], Some(0), false);
        let mut terminal = Terminal::new(TestBackend::new(32, 8)).unwrap();
        terminal
            .draw(|frame| {
                menu.draw(frame, Some(10));
            })
            .unwrap();
        let mut expected = Buffer::with_lines([
            "                                ",
            "                                ",
            "        Continue booting        ",
            "           Arch Linux           ",
            "  ────────────────────────────  ",
            "          Boot in 10s           ",
            "                                ",
            "                                ",
        ]);
        expected.set_style(Rect::new(5, 3, 22, 1), Style::new().reversed());
        terminal.backend().assert_buffer(&expected);
    }
}

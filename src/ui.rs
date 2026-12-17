//! Console interaction. Entry indices are menu positions, never EFI IDs.
use std::io::{self, Error, IsTerminal, Write};
use std::time::{Duration, Instant};

const KEYS: &[u8] = b"123456789abcdeghijklmnopqrstuvwxyz";

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum Choice {
    Continue,
    Reset,
    Entry(usize),
    Firmware,
}

fn choice(key: u8, count: usize, firmware: bool) -> Option<Choice> {
    match key {
        b'0' | b'\r' | b'\n' => Some(Choice::Reset),
        b'f' if firmware => Some(Choice::Firmware),
        _ => KEYS
            .iter()
            .take(count)
            .position(|&k| k == key)
            .map(Choice::Entry),
    }
}

pub fn prompt(
    labels: &[&str],
    default: Option<usize>,
    firmware: bool,
    seconds: u32,
) -> io::Result<Choice> {
    if !io::stdout().is_terminal() {
        return Err(Error::other("no output console"));
    }
    let _terminal = Terminal::enter()?;
    let mut out = io::stdout().lock();
    let default = default.filter(|&i| i < labels.len().min(KEYS.len()));
    writeln!(
        out,
        "yukiboot  v{}\n---\n0. <Enter> Continue booting\n",
        env!("CARGO_PKG_VERSION")
    )?;
    for (key, label) in KEYS.iter().zip(labels) {
        writeln!(out, "{}. {label}", *key as char)?;
    }
    if labels.len() > KEYS.len() {
        writeln!(out, "Only the first {} entries are shown.", KEYS.len())?;
    }
    if firmware {
        writeln!(out, "\nf. UEFI Firmware")?;
    }
    writeln!(out, "---")?;
    let action = default.map_or_else(
        || "continue".to_owned(),
        |i| format!("boot {}", KEYS[i] as char),
    );
    let what = if labels.len() <= 9 {
        "a number"
    } else {
        "a key"
    };
    let deadline = Instant::now() + Duration::from_secs(seconds.into());
    let mut paused = seconds == 0;
    let mut escape = Escape::None;
    let mut previous = String::new();
    let selected = loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if !paused && left.is_zero() {
            break default.map_or(Choice::Continue, Choice::Entry);
        }
        let ms = left.as_nanos().div_ceil(1_000_000);
        let remaining = ms.div_ceil(1000);
        let (line, wait) = if paused {
            (format!("Type {what}: "), -1)
        } else {
            let unit = if remaining == 1 { "second" } else { "seconds" };
            (
                format!("Type {what} or {action} in {remaining} {unit}: "),
                ((ms - 1) % 1000 + 1) as i32,
            )
        };
        if previous != line {
            write!(out, "\r{line:width$}", width = previous.len())?;
            out.flush()?;
            previous = line;
        }
        if !readable(wait)? {
            continue;
        }
        // A buffered reader could hide the next keystroke from poll().
        let mut key = 0u8;
        match unsafe { libc::read(0, (&raw mut key).cast(), 1) } {
            -1 => return Err(Error::last_os_error()),
            0 => return Err(Error::other("console disconnected")),
            _ => {}
        }
        if !escape.consume(key)
            && let Some(selected) = choice(key, labels.len(), firmware)
        {
            break selected;
        }
        paused = true;
    };
    writeln!(out)?;
    Ok(selected)
}

enum Escape {
    None,
    Start,
    Sequence,
}

impl Escape {
    // Don't treat the digits in terminal function-key sequences as selections.
    fn consume(&mut self, byte: u8) -> bool {
        *self = match (&self, byte) {
            (_, 0x1b) => Self::Start,
            (Self::Start, b'[' | b'O') => Self::Sequence,
            (Self::Sequence, 0x20..=0x3f) => Self::Sequence,
            (Self::Sequence, _) => Self::None,
            _ => {
                *self = Self::None;
                return false;
            }
        };
        true
    }
}

fn readable(timeout: i32) -> io::Result<bool> {
    let mut fd = libc::pollfd {
        fd: 0,
        events: libc::POLLIN,
        revents: 0,
    };
    match unsafe { libc::poll(&mut fd, 1, timeout) } {
        -1 => {
            let e = Error::last_os_error();
            if e.kind() == io::ErrorKind::Interrupted {
                Ok(false)
            } else {
                Err(e)
            }
        }
        0 => Ok(false),
        _ if fd.revents & libc::POLLIN != 0 => Ok(true),
        _ => Err(Error::other("console disconnected")),
    }
}

struct Terminal(libc::termios);

impl Terminal {
    fn enter() -> io::Result<Self> {
        let mut original = std::mem::MaybeUninit::uninit();
        if unsafe { libc::tcgetattr(0, original.as_mut_ptr()) } != 0 {
            return Err(Error::last_os_error());
        }
        let original = unsafe { original.assume_init() };
        let mut mode = original;
        unsafe { libc::cfmakeraw(&mut mode) };
        mode.c_oflag = original.c_oflag;
        if unsafe { libc::tcsetattr(0, libc::TCSAFLUSH, &mode) } != 0 {
            return Err(Error::last_os_error());
        }
        Ok(Self(original))
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        unsafe {
            libc::tcsetattr(0, libc::TCSAFLUSH, &self.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shortcuts() {
        assert_eq!(choice(b'9', 8, true), None);
        assert_eq!(choice(b'9', 9, true), Some(Choice::Entry(8)));
        assert_eq!(choice(b'a', 10, true), Some(Choice::Entry(9)));
        assert_eq!(choice(b'f', 30, false), None);
        assert_eq!(choice(b'f', 30, true), Some(Choice::Firmware));
        assert_eq!(choice(b'g', 30, true), Some(Choice::Entry(14)));
        for &key in b"0\r\n" {
            assert_eq!(choice(key, 0, false), Some(Choice::Reset));
        }
    }

    #[test]
    fn skip_terminal_sequences() {
        let mut escape = Escape::None;
        for &key in b"\x1b[15~\x1b[1;2A\x1bOP" {
            assert!(escape.consume(key));
        }
        assert!(!escape.consume(b'1'));
    }
}

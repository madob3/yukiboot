mod efi;
mod entry;
mod ui;

use std::io::{self, Write};
use std::process::Command;

const DEFAULT_PATH: &str = "/usr/bin:/usr/sbin:/bin:/sbin";
const USAGE: &str = "Usage: yukiboot [--timeout SECONDS] [--reboot syscall|systemd|reboot]";

#[derive(Debug, PartialEq)]
enum RebootMode {
    Syscall,
    Systemd,
    Executable,
}

#[derive(Debug, PartialEq)]
struct Settings {
    timeout: u32,
    reboot_mode: RebootMode
}

impl RebootMode {
    fn request(self) -> io::Result<()> {
        match self {
            Self::Syscall => {
                unsafe {
                    libc::sync();
                    libc::reboot(libc::RB_AUTOBOOT);
                }
                Err(io::Error::last_os_error())
            }
            // BootNext and firmware setup require a trip through UEFI.
            Self::Systemd => run_command(
                Command::new("systemctl")
                    .arg("reboot")
                    .env("SYSTEMCTL_SKIP_AUTO_KEXEC", "1")
                    .env("SYSTEMCTL_SKIP_AUTO_SOFT_REBOOT", "1"),
            ),
            Self::Executable => run_command(&mut Command::new("reboot")),
        }
    }
}

fn run_command(command: &mut Command) -> io::Result<()> {
    if std::env::var_os("PATH").is_none_or(|path| path.is_empty()) {
        command.env("PATH", DEFAULT_PATH);
    }
    let name = command.get_program().to_string_lossy().into_owned();
    let status = command
        .status()
        .map_err(|e| io::Error::new(e.kind(), format!("{name}: {e}")))?;
    if status.success() {
        Ok(())
    } else {
        Err(io::Error::other(format!("{name} failed with {status}")))
    }
}

fn options(args: &[String]) -> io::Result<Settings> {
    let mut seconds = None;
    let mut reboot = None;
    for pair in args.chunks(2) {
        match pair {
            [arg, n] if arg == "--timeout" && seconds.is_none() => {
                seconds = Some(
                    n.parse()
                        .map_err(|_| io::Error::other("expected whole seconds"))?,
                );
            }
            [arg, mode] if arg == "--reboot" && reboot.is_none() => {
                reboot = Some(match mode.as_str() {
                    "syscall" => RebootMode::Syscall,
                    "systemd" => RebootMode::Systemd,
                    "reboot" => RebootMode::Executable,
                    _ => return Err(io::Error::other(USAGE)),
                });
            }
            _ => return Err(io::Error::other(USAGE)),
        }
    }
    Ok(Settings{timeout: seconds.unwrap_or(10), reboot_mode: reboot.unwrap_or(RebootMode::Syscall)})
}

fn run() -> io::Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let settings = options(&args)?;
    let efi = efi::Efi::open()?;
    let entries = efi.entries()?;
    let labels: Vec<_> = entries.iter().map(|e| e.label.as_str()).collect();
    let default = efi
        .default_id()?
        .and_then(|id| entries.iter().position(|e| e.id == id));
    let (choice, console) =
        ui::prompt(&labels, default, efi.firmware_supported()?, settings.timeout)?;
    let target = match choice {
        ui::Choice::Continue => return Ok(()),
        ui::Choice::Reset => return efi.clear_default(),
        ui::Choice::Entry(index) => Some(entries[index].id),
        ui::Choice::Firmware => None,
    };
    efi.boot(target, || settings.reboot_mode.request())?;
    // Reboot helpers can return before shutdown. Don't reveal the previous screen.
    console.keep_screen();
    Ok(())
}

fn main() {
    if let Err(e) = run() {
        let _ = writeln!(io::stderr(), "yukiboot: {e}. Continuing boot.");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &str) -> io::Result<Settings> {
        options(
            &args
                .split_whitespace()
                .map(String::from)
                .collect::<Vec<_>>(),
        )
    }

    #[test]
    fn reboot_options() {
        assert_eq!(parse("").unwrap(), Settings{timeout: 10, reboot_mode: RebootMode::Syscall});
        assert_eq!(
            parse("--reboot syscall").unwrap(),
            Settings{timeout: 10, reboot_mode: RebootMode::Syscall}
        );
        assert_eq!(
            parse("--reboot systemd --timeout 0").unwrap(),
            Settings{timeout: 0, reboot_mode: RebootMode::Systemd}
        );
        assert_eq!(
            parse("--timeout 4 --reboot reboot").unwrap(),
            Settings{timeout: 4, reboot_mode: RebootMode::Executable}
        );
        assert!(parse("--reboot").is_err());
        assert!(parse("--reboot unknown").is_err());
        assert!(parse("--reboot reboot --reboot syscall").is_err());
    }

    #[test]
    fn command_must_start_and_succeed() {
        run_command(&mut Command::new("/bin/true")).unwrap();
        assert!(run_command(&mut Command::new("/bin/false")).is_err());
        assert_eq!(
            run_command(&mut Command::new("/dev/null/missing"))
                .unwrap_err()
                .kind(),
            io::ErrorKind::NotADirectory
        );
    }
}

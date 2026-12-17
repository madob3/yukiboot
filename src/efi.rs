//! Linux efivarfs. Each file starts with a little-endian u32 attributes word.
use crate::entry::{self, Entry};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Error, ErrorKind, Write};
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};

const ROOT: &str = "/sys/firmware/efi/efivars";
const GLOBAL: &str = "8be4df61-93ca-11d2-aa0d-00e098032b8c";
const LAST: &str = "YukibootLast-07bda3d6-ae1e-4c9e-b2a1-8626479fd95a";
const FW_UI: u64 = 1;
const ATTRS: u32 = 7; // nonvolatile, boot-service and runtime access

pub struct Efi {
    root: PathBuf,
    mounted_here: bool,
}

impl Efi {
    pub fn open() -> io::Result<Self> {
        const EFIVARFS_MAGIC: u32 = 0xde5e81e4;
        let root = c"/sys/firmware/efi/efivars";
        let mut stat = std::mem::MaybeUninit::uninit();
        if unsafe { libc::statfs(root.as_ptr(), stat.as_mut_ptr()) } != 0 {
            return Err(Error::last_os_error());
        }
        let mounted_here = unsafe { stat.assume_init() }.f_type as u32 != EFIVARFS_MAGIC;
        if mounted_here {
            let kind = c"efivarfs".as_ptr();
            let flags = libc::MS_NOSUID | libc::MS_NODEV | libc::MS_NOEXEC;
            if unsafe { libc::mount(kind, root.as_ptr(), kind, flags, std::ptr::null()) } != 0 {
                return Err(Error::last_os_error());
            }
        }
        Ok(Self {
            root: ROOT.into(),
            mounted_here,
        })
    }

    fn path(&self, name: &str) -> PathBuf {
        if name == LAST {
            self.root.join(LAST)
        } else {
            self.root.join(format!("{name}-{GLOBAL}"))
        }
    }

    fn read(&self, name: &str) -> io::Result<Option<Vec<u8>>> {
        match fs::read(self.path(name)) {
            Ok(data) => Ok(Some(data)),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    fn value<const N: usize>(&self, name: &str) -> io::Result<Option<[u8; N]>> {
        self.read(name)?
            .map(|data| {
                data.get(4..)
                    .and_then(|v| v.try_into().ok())
                    .ok_or_else(|| Error::new(ErrorKind::InvalidData, format!("invalid {name}")))
            })
            .transpose()
    }

    pub fn entries(&self) -> io::Result<Vec<Entry>> {
        let Some(raw) = self.read("BootOrder")? else {
            return Ok(vec![]);
        };
        let order = raw
            .get(4..)
            .filter(|v| v.len() % 2 == 0)
            .ok_or_else(|| Error::new(ErrorKind::InvalidData, "invalid BootOrder"))?;
        let devices = entry::devices();
        let mut entries = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for &pair in order.as_chunks::<2>().0 {
            let id = u16::from_le_bytes(pair);
            if seen.insert(id)
                && let Some(raw) = self.read(&format!("Boot{id:04X}"))?
                && let Some(entry) = raw.get(4..).and_then(|v| entry::decode(id, v, &devices))
            {
                entries.push(entry);
            }
        }
        Ok(entries)
    }

    pub fn default_id(&self) -> io::Result<Option<u16>> {
        let last = self.value(LAST)?.map(u16::from_le_bytes);
        let current = self.value("BootCurrent")?.map(u16::from_le_bytes);
        Ok(last.filter(|_| current.is_some() && current != last))
    }

    pub fn firmware_supported(&self) -> io::Result<bool> {
        Ok(self
            .value("OsIndicationsSupported")?
            .is_some_and(|v| u64::from_le_bytes(v) & FW_UI != 0))
    }

    pub fn clear_default(&self) -> io::Result<()> {
        if self.read(LAST)?.is_some() {
            self.write(LAST, None)?;
        }
        Ok(())
    }

    // A failed reboot must not leave a surprise BootNext or firmware request.
    pub fn boot(&self, id: Option<u16>, reboot: impl FnOnce() -> io::Result<()>) -> io::Result<()> {
        let mut changes = Vec::new();
        if let Some(id) = id {
            let data = variable(&id.to_le_bytes());
            changes.push((LAST, data.clone()));
            changes.push(("BootNext", data));
        } else {
            if !self.firmware_supported()? {
                return Err(Error::new(
                    ErrorKind::Unsupported,
                    "firmware setup unavailable",
                ));
            }
            let flags = self
                .value("OsIndications")?
                .map(u64::from_le_bytes)
                .unwrap_or(0);
            changes.push(("OsIndications", variable(&(flags | FW_UI).to_le_bytes())));
        }

        let mut undo = Vec::new();
        let result = (|| {
            for (name, data) in changes {
                let old = self.read(name)?;
                if old.as_ref() != Some(&data) {
                    undo.push((name, old));
                    self.write(name, Some(&data))?;
                }
            }
            reboot()
        })();
        if result.is_err() {
            for (name, old) in undo.into_iter().rev() {
                if self.read(name).ok().as_ref() != Some(&old)
                    && let Err(e) = self.write(name, old.as_deref())
                {
                    let _ = writeln!(io::stderr(), "yukiboot could not restore {name}: {e}");
                }
            }
        }
        result
    }

    fn write(&self, name: &str, data: Option<&[u8]>) -> io::Result<()> {
        let path = self.path(name);
        // Linux marks private variables immutable on mount. Only unlock our own.
        let _guard = if name == LAST {
            Immutable::unlock(&path)?
        } else {
            None
        };
        if let Some(data) = data {
            // efivarfs requires the attributes and entire payload in one write.
            let mut file = OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(false)
                .open(path)?;
            if file.write(data)? != data.len() {
                return Err(Error::new(ErrorKind::WriteZero, "short EFI write"));
            }
        } else {
            fs::remove_file(path)?;
        }
        Ok(())
    }
}

fn variable(payload: &[u8]) -> Vec<u8> {
    [&ATTRS.to_le_bytes()[..], payload].concat()
}

impl Drop for Efi {
    fn drop(&mut self) {
        if self.mounted_here && unsafe { libc::umount(c"/sys/firmware/efi/efivars".as_ptr()) } != 0
        {
            let _ = writeln!(
                io::stderr(),
                "yukiboot could not unmount efivarfs: {}",
                Error::last_os_error()
            );
        }
    }
}

struct Immutable(File, libc::c_int);

impl Immutable {
    fn unlock(path: &Path) -> io::Result<Option<Self>> {
        const IMMUTABLE: libc::c_int = 0x10;
        let file = match File::open(path) {
            Ok(file) => file,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        };
        let fd = file.as_raw_fd();
        let mut flags: libc::c_int = 0;
        if unsafe { libc::ioctl(fd, libc::FS_IOC_GETFLAGS, &mut flags) } < 0 {
            return Err(Error::last_os_error());
        }
        if flags & IMMUTABLE == 0 {
            return Ok(None);
        }
        if unsafe { libc::ioctl(fd, libc::FS_IOC_SETFLAGS, &(flags & !IMMUTABLE)) } < 0 {
            return Err(Error::last_os_error());
        }
        Ok(Some(Self(file, flags)))
    }
}

impl Drop for Immutable {
    fn drop(&mut self) {
        unsafe {
            libc::ioctl(self.0.as_raw_fd(), libc::FS_IOC_SETFLAGS, &self.1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(test: impl FnOnce(&Efi)) {
        let root = std::env::temp_dir().join(format!(
            "yukiboot-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        fs::create_dir(&root).unwrap();
        test(&Efi {
            root: root.clone(),
            mounted_here: false,
        });
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn order_skips_duplicates_missing_hidden_and_inactive() {
        fixture(|efi| {
            fs::write(
                efi.path("BootOrder"),
                variable(&[15, 0, 1, 0, 2, 0, 3, 0, 4, 0, 15, 0]),
            )
            .unwrap();
            for (id, attrs) in [(15, 1), (2, 9), (3, 0), (4, 1)] {
                fs::write(
                    efi.path(&format!("Boot{id:04X}")),
                    variable(&[attrs, 0, 0, 0, 0, 0, 0, 0]),
                )
                .unwrap();
            }
            let entries = efi.entries().unwrap();
            assert_eq!(
                entries.iter().map(|entry| entry.id).collect::<Vec<_>>(),
                [15, 4]
            );
            assert_eq!(entries[0].label, "Boot000F");
        });
    }

    #[test]
    fn failed_reboot_restores_old_values_and_removes_new_ones() {
        fixture(|efi| {
            fs::write(efi.path("BootNext"), variable(&[5, 0])).unwrap();
            let result = efi.boot(Some(0xabcd), || {
                assert_eq!(efi.read("BootNext")?, Some(vec![7, 0, 0, 0, 0xcd, 0xab]));
                assert_eq!(efi.value(LAST)?, Some([0xcd, 0xab]));
                Err(Error::other("reboot failed"))
            });
            assert!(result.is_err());
            assert_eq!(efi.value("BootNext").unwrap(), Some([5, 0]));
            assert!(efi.read(LAST).unwrap().is_none());
        });
    }

    #[test]
    fn firmware_preserves_other_bits_and_selection() {
        fixture(|efi| {
            assert!(efi.boot(None, || panic!()).is_err());
            fs::write(
                efi.path("OsIndicationsSupported"),
                variable(&1u64.to_le_bytes()),
            )
            .unwrap();
            fs::write(efi.path("OsIndications"), variable(&8u64.to_le_bytes())).unwrap();
            fs::write(efi.path(LAST), variable(&[3, 0])).unwrap();
            efi.boot(None, || Ok(())).unwrap();
            assert_eq!(
                efi.value("OsIndications").unwrap(),
                Some(9u64.to_le_bytes())
            );
            assert_eq!(efi.value(LAST).unwrap(), Some([3, 0]));
            assert!(efi.read("BootNext").unwrap().is_none());
        });
    }
}

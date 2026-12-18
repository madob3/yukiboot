//! Decode EFI_LOAD_OPTION payloads and match hard-drive nodes to Linux partitions.
use std::{collections::HashMap, fs, thread, time::Duration};
use uefi::proto::device_path::{
    DevicePath,
    media::{FilePath, HardDrive, PartitionSignature},
};

pub struct Entry {
    pub id: u16,
    pub label: String,
    partuuid: Option<String>,
}

type Devices = HashMap<String, String>;

// Coldplug may still be discovering disks when BootOrder is read. Share
// one retry budget across entries, including stale firmware options.
pub fn resolve(entries: &mut [Entry]) {
    let scans = (0..=10).map(|attempt| {
        if attempt > 0 {
            thread::sleep(Duration::from_millis(100));
        }
        devices()
    });
    resolve_with(entries, scans);
}

fn resolve_with(entries: &mut [Entry], scans: impl IntoIterator<Item = Devices>) {
    if entries.iter().all(|e| e.partuuid.is_none()) {
        return;
    }
    let mut devices = Devices::new();
    for scan in scans {
        devices = scan;
        if entries
            .iter()
            .filter_map(|e| e.partuuid.as_ref())
            .all(|id| devices.contains_key(id))
        {
            break;
        }
    }
    for entry in entries {
        if let Some(id) = entry.partuuid.take() {
            match devices.get(&id) {
                Some(name) => entry.label.push_str(&format!(" (/dev/{name})")),
                None => entry.label.push_str(&format!(" (PARTUUID={id})")),
            }
        }
    }
}

fn devices() -> Devices {
    let mut devices = Devices::new();
    // Newer kernels expose PARTUUID directly, even before udev starts.
    for block in directory("/sys/class/block") {
        let Ok(event) = fs::read_to_string(block.path().join("uevent")) else {
            continue;
        };
        if let Some(uuid) = event.lines().find_map(|s| s.strip_prefix("PARTUUID=")) {
            devices.insert(
                uuid.to_ascii_lowercase(),
                block.file_name().to_string_lossy().into_owned(),
            );
        }
    }
    for link in directory("/dev/disk/by-partuuid") {
        if let Ok(target) = fs::read_link(link.path())
            && let Some(name) = target.file_name()
        {
            devices
                .entry(link.file_name().to_string_lossy().to_ascii_lowercase())
                .or_insert_with(|| name.to_string_lossy().into_owned());
        }
    }
    devices
}

fn directory(path: &str) -> impl Iterator<Item = fs::DirEntry> {
    fs::read_dir(path).into_iter().flatten().flatten()
}

/** C
 * typedef struct _EFI_LOAD_OPTION {
 *     UINT32 Attributes;
 *     UINT16 FilePathListLength;
 *     // CHAR16 Description[];
 *     // EFI_DEVICE_PATH_PROTOCOL FilePathList[];
 *     // UINT8 OptionalData[];
 * } EFI_LOAD_OPTION;
 */
pub fn decode(id: u16, data: &[u8]) -> Option<Entry> {
    // Attributes bitmasks
    const ACTIVE: u32 = 1;
    const HIDDEN: u32 = 8;
    const CATEGORY: u32 = 0x1f00;

    let attrs = u32::from_le_bytes(data.get(..4)?.try_into().ok()?);
    // Display only active, non-hidden, boot-category entries
    if attrs & (ACTIVE | HIDDEN | CATEGORY) != ACTIVE {
        return None;
    }

    // FilePathListLength, in bytes
    let path_len = u16::from_le_bytes(data.get(4..6)?.try_into().ok()?) as usize;

    // Get an iterator over UTF-16 units beginning at description
    let units = data[6..]
        .as_chunks::<2>()
        .0
        .iter()
        .copied()
        .map(u16::from_le_bytes);
    // Find the null terminator
    let label_end = units.clone().position(|u| u == 0)?;
    // Now we have the start and the end, convert from UTF-16 to String
    let mut label = String::from_utf16_lossy(&units.take(label_end).collect::<Vec<_>>());
    // Strip control characters
    label.retain(|c| !c.is_control());
    // If Description after stripping control and whitespace is empty, call it its bootnum
    if label.trim().is_empty() {
        label = format!("Boot{id:04X}");
    }

    // (offset of Description) + (label length + null terminator) * 2
    // Times two because this is a byte offset, whereas label_end is in UTF-16 units
    let path_start = 6 + (label_end + 1) * 2;
    let path = data.get(path_start..path_start + path_len)?;
    Some(Entry {
        id,
        label,
        partuuid: partition(path),
    })
}

fn partition(path: &[u8]) -> Option<String> {
    let path: &DevicePath = path.try_into().ok()?;
    path.instance_iter().find_map(|instance| {
        let mut nodes = instance.node_iter();
        let drive: &HardDrive = nodes.find_map(|node| node.try_into().ok())?;
        // A loader path may span multiple null-terminated FilePath nodes.
        let mut loader = Vec::new();
        for node in nodes {
            let file: &FilePath = node.try_into().ok()?;
            loader.extend(file.path_name());
            if loader.pop() != Some(0) {
                return None;
            }
        }
        if !is_fallback(&String::from_utf16(&loader).ok()?) {
            return None;
        }
        match drive.partition_signature() {
            PartitionSignature::Guid(guid) => Some(guid.to_string()),
            PartitionSignature::Mbr(signature) => Some(format!(
                "{:08x}-{:02x}",
                u32::from_le_bytes(signature),
                drive.partition_number()
            )),
            PartitionSignature::None | PartitionSignature::Unknown { .. } => None,
        }
    })
}

// UEFI 2.10 §3.5.1.1: default filenames for all supported architectures.
fn is_fallback(loader: &str) -> bool {
    let path = loader.replace('/', "\\").to_ascii_uppercase();
    matches!(
        path.strip_prefix(r"\EFI\BOOT\BOOT")
            .and_then(|s| s.strip_suffix(".EFI")),
        Some(
            "IA32"
                | "X64"
                | "IA64"
                | "ARM"
                | "AA64"
                | "RISCV32"
                | "RISCV64"
                | "RISCV128"
                | "LOONGARCH32"
                | "LOONGARCH64"
        )
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn option(flags: u8, path: &[u8]) -> Vec<u8> {
        let mut data = vec![flags, 0, 0, 0];
        data.extend((path.len() as u16).to_le_bytes());
        data.extend("雪\x1b\n\0".encode_utf16().flat_map(u16::to_le_bytes));
        data.extend(path);
        data
    }

    fn ended(path: &[u8]) -> Vec<u8> {
        [path, &[0x7f, 0xff, 4, 0]].concat()
    }

    #[test]
    fn description_and_bounds() {
        let data = option(1, &[0x7f, 0xff, 4, 0]);
        assert_eq!(decode(0, &data).unwrap().label, "雪");
        for end in 0..data.len() {
            assert!(decode(0, &data[..end]).is_none());
        }
        assert!(decode(0, &option(0, &[])).is_none());
        assert!(decode(0, &option(9, &[])).is_none());
    }

    fn file_node(name: &str) -> Vec<u8> {
        let mut node = vec![4, 4];
        node.extend((6 + 2 * name.encode_utf16().count() as u16).to_le_bytes());
        node.extend(name.encode_utf16().chain([0]).flat_map(u16::to_le_bytes));
        node
    }

    #[test]
    fn fallback_paths() {
        for arch in [
            "iA32",
            "x64",
            "ia64",
            "aRm",
            "aa64",
            "rIScv32",
            "risCv64",
            "rIscv128",
            "LOONGARCH32",
            "loongarch64",
        ] {
            assert!(is_fallback(&format!("/EFI/Boot/boot{arch}.efi")));
        }
        for path in [
            r"\EFI\vendor\BOOTX64.EFI",
            r"\EFI\BOOT\BOOTOTHER.EFI",
            r"\EFI\BOOT\BOOTX64.EFI.bak",
        ] {
            assert!(!is_fallback(path));
        }
    }

    #[test]
    fn gpt_and_mbr_partition_names() {
        let mut node = [0u8; 42];
        node[..5].copy_from_slice(&[4, 1, 42, 0, 10]);
        node[24..40].copy_from_slice(&[0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15]);
        node[41] = 2;
        let devices = Devices::from([(
            "03020100-0504-0706-0809-0a0b0c0d0e0f".into(),
            "nvme1n1p1".into(),
        )]);
        assert!(partition(&ended(&node)).is_none());
        let vendor = ended(&[&node[..], &file_node(r"\EFI\Microsoft\Boot\bootmgfw.efi")].concat());
        let mut ordinary = [decode(6, &option(1, &vendor)).unwrap()];
        resolve_with(&mut ordinary, [Devices::new()]);
        assert_eq!(ordinary[0].label, "雪");
        let path = ended(
            &[
                &[1, 1, 6, 0, 0, 0][..],
                &node,
                &file_node(r"\EFI\BOOT\"),
                &file_node("BOOTX64.EFI"),
            ]
            .concat(),
        );
        let mut entries = [decode(7, &option(1, &path)).unwrap()];
        resolve_with(&mut entries, [Devices::new(), devices]);
        assert_eq!(entries[0].label, "雪 (/dev/nvme1n1p1)");
        node[41] = 1;
        assert!(partition(&node).is_none());
        let path = ended(&[&node[..], &file_node("/efi/boot/bootaa64.efi")].concat());
        let mut missing = [decode(8, &option(1, &path)).unwrap()];
        resolve_with(&mut missing, [Devices::new()]);
        assert_eq!(missing[0].label, "雪 (PARTUUID=03020100-0a)");
        node[2] = 0;
        assert!(partition(&ended(&node)).is_none());
    }
}

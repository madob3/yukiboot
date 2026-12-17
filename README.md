# yukiboot ❄️

Your next bootloader is not a bootloader.

## Why?

In an encrypted, secure boot enabled GNU/Linux + Windows dual boot setup, most distro defaults cause Windows to stop working correctly.

Windows, by default, [refuses to bind](https://learn.microsoft.com/en-us/troubleshoot/windows-server/setup-upgrade-and-drivers/pcr7-configuration-binding-not-possible) to [TPM PCR7](https://wiki.archlinux.org/title/Trusted_Platform_Module#Accessing_PCR_registers) when it's chainloaded from another bootloader (such as GRUB or systemd-boot).

Consequences:

- If you set up BitLocker without PCR7 available, Windows will bind to PCRs 0, 2, 4, 11. This will cause recovery prompts when:
  - You update the firmware
  - You add, change or remove hardware
  - You update the bootloader
  - And, depending on the firmware implementation, other things

- If BitLocker is already set up and binds to PCR7, you will get a prompt every time you chainload.

- Certain anti-cheats will detect it and [refuse to start](https://steamcommunity.com/app/4262460/discussions/0/564801369037357443/), especially [if your bootloader is self-signed](https://support.faceit.com/hc/en-us/articles/20669555338268-TPM-attestation-failed) (as you SHOULD do instead of using Microsoft third-party UEFI CA, if you are using full-disk encryption on Linux as well).

## How?

Instead of chainloading, have the "bootloader" use `BootNext` to reboot to the target OS. GRUB already [implements it](https://www.gnu.org/software/grub/manual/grub/html_node/bootnext.html), but it's [unused](
https://bugzilla.redhat.com/show_bug.cgi?id=2049849) in many distributions; systemd-boot's current implementation [is](https://github.com/systemd/systemd/issues/30470) [broken](https://github.com/systemd/systemd/issues/32230).

yukiboot takes it one step further: it runs in Linux userland, so you can use a Unified Kernel Image (UKI) and ditch the traditional bootloader. It can run in the initrd and present a boot menu.

## Use

### Arch Linux with mkinitcpio

Build and install `yukiboot-git` from the repository root as a regular user.
The package builds the latest upstream Git revision.

```sh
cd package/arch
makepkg -si
```

Add `yukiboot` to the existing `HOOKS` array in `/etc/mkinitcpio.conf`.
Keep the other hooks your system needs.

- **BusyBox** — place it after `udev`, `keyboard` and any `keymap` hook,
  before `encrypt` or `resume`.
- **systemd** — place it after `systemd`, `keyboard` and any `sd-vconsole`
  hook, before `sd-encrypt`. The hook enables the service inside the initrd
  automatically.

Keep the `block` hook to include storage drivers. Its position relative to
`yukiboot` does not control when the kernel discovers partitions.

Use ↑/↓ or `k`/`j` to move, Home/End to jump to either end, and Page Up/Down
to move a page at a time. Press Enter or → to boot the highlighted entry.
Any key cancels the countdown. Selecting **Continue booting** clears the saved
choice. Shortcuts: `0` to continue, `1`–`9` for the first nine EFI entries,
and `f` for the firmware interface when available.

Edit `/etc/default/yukiboot` to configure yukiboot with whitespace-separated arguments.
For example, to wait five seconds and request an orderly reboot via systemd,
use the following line.

```text
--timeout 5 --reboot systemd
```

Run `sudo mkinitcpio -P` to rebuild your images. Repeat after changing
`/etc/default/yukiboot` or upgrading `yukiboot-git`.

### Other

Follow [Develop/Build](#build) to build and copy yukiboot to your initrd.

Substitute the options, add to your init script in the appropriate place:
```sh
/bin/yukiboot [--timeout timeout] [--reboot syscall|systemd|reboot] </dev/console >/dev/console 2>&1
```

The default timeout is 10 seconds. Use `--timeout 0` to wait indefinitely for a selection.

Both initrd hooks default to `syscall`. After writing the EFI selection,
yukiboot calls `sync` and reboots directly without returning control to
systemd or running shutdown units. Use this early in the initrd, before
mounting writable filesystems. Other jobs can still run until the kernel
starts the reboot. The `systemd` mode runs `systemctl reboot`. The `reboot`
mode runs the `reboot` binary in PATH, falling back to
`/usr/bin:/usr/sbin:/bin:/sbin` if PATH is unset or empty.

If the console, EFI access or reboot fails, yukiboot reports the error, attempts
to undo pending changes and exits with status 0 so startup can proceed.

The private EFI variable
`YukibootLast-07bda3d6-ae1e-4c9e-b2a1-8626479fd95a` holds the last requested
`Boot####` ID as a little-endian u16.

## Develop

### Build

```sh
cargo build --locked --release

# optional: static musl build
rustup target add x86_64-unknown-linux-musl
cargo build --locked --release --target x86_64-unknown-linux-musl
```

Copy `target/release/yukiboot` (or `target/x86_64-unknown-linux-musl/release/yukiboot`) to `/bin/yukiboot` in the initrd. To persist it across initrd generations, you need install yukiboot to the running system and make your initrd copy it upon generation.

Include and load the kernel's `efivarfs` module if it is modular. yukiboot mounts efivarfs at `/sys/firmware/efi/efivars` when needed and unmounts its own mount on return.

### Test

```sh
cargo test --locked
tests/qemu.sh
INTERACTIVE=1 tests/qemu.sh
```

The script downloads and verifies Alpine virt 3.20.2 x86_64, builds two FAT
images with an Alpine initramfs and systemd-boot, and uses a private copy of
OVMF variables under `target/qemu`. It requires QEMU x86_64, OVMF, systemd-boot,
curl, sha256sum, bsdtar, 7z, cpio, gzip, mkfs.fat, mtools and Python 3.
Override `OVMF` with the directory containing `OVMF_CODE.4m.fd` and
`OVMF_VARS.4m.fd`, or `BOOT_EFI` with the absolute path to
`systemd-bootx64.efi`.

The automated serial test checks behavior without a console, invalid input,
the countdown, keyboard navigation, persistent defaults, reset with `0`,
and entry into the OVMF menu. Continuing on disk A opens a second
menu with `--timeout 0` to test manual selection. The VM also checks that
the paused menu recovers after log output scrolls it off a virtual console.

## Implementation references

- [Linux efivarfs layout and mount behavior](https://docs.kernel.org/filesystems/efivarfs.html)
- [UEFI hard drive device paths](https://uefi.org/specs/UEFI/2.10/10_Protocols_Device_Path_Protocol.html#hard-drive)
- [UEFI 2.10, chapters 3 and 8, boot management and OS indications](https://uefi.org/sites/default/files/resources/UEFI_Spec_2_10_Aug29.pdf)

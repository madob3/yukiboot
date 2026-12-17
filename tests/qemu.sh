#!/bin/sh
# Run from the repository root. All writable VM state lives in target/qemu.
set -eu
target=x86_64-unknown-linux-musl
cargo build --locked --release --target "$target"
mkdir -p target/qemu
cd target/qemu
if [ ! -e alpine.iso ]; then
    curl -fL -o alpine.iso https://dl-cdn.alpinelinux.org/alpine/v3.20/releases/x86_64/alpine-virt-3.20.2-x86_64.iso
fi
echo '22517c6591ea092b1e0abbf012c1e9cc36ea0137d5968aaaa83c6518a7ba0c09  alpine.iso' | sha256sum -c -
bsdtar xf alpine.iso boot/initramfs-virt boot/vmlinuz-virt boot/modloop-virt
7z e -y boot/modloop-virt -r efivarfs.ko >/dev/null
cp ../"$target"/release/yukiboot .
cat > init <<'INIT'
#!/bin/sh
export PATH=/bin:/sbin
/bin/busybox --install -s /bin
mount -t devtmpfs devtmpfs /dev
mount -t proc proc /proc
mount -t sysfs sysfs /sys
ln -sf /bin/kmod /bin/insmod
insmod /efivarfs.ko
/yukiboot --timeout 0 </dev/null 2>/console-error
if [ "$?" = 0 ] && [ -s /console-error ]; then echo "No console check passed"; fi
echo "Alpine $(cat /proc/cmdline)"
case "$(cat /proc/cmdline)" in
    *testdisk=B*) /yukiboot ;;
    *) /yukiboot --timeout 3 ;;
esac
echo "Continued ($?)"
case "$(cat /proc/cmdline)" in
    *testdisk=A*)
        /yukiboot --timeout 0
        echo "Manual choice ($?)"
        # Scroll the paused menu off a Linux VT and inspect the screen buffer.
        /yukiboot --timeout 0 </dev/tty1 >/dev/tty1 &
        pid=$!
        sleep 1
        yes "boot log" | head -n 100 >/dev/tty1
        sleep 1
        if grep -q 'Continue booting' /dev/vcs1 && grep -q 'Reboot Into Firmware Interface' /dev/vcs1; then
            echo "VT redraw passed"
        fi
        kill "$pid"
        ;;
esac
poweroff -f
INIT
chmod +x init
printf '%s\n' init yukiboot efivarfs.ko | cpio -o -H newc > extra.cpio
cp boot/initramfs-virt initrd
gzip -c extra.cpio >> initrd
for disk in A B; do
    image="$disk.img"
    mkfs.fat -C "$image.tmp" 65536 >/dev/null
    mv "$image.tmp" "$image"
    mmd -i "$image" ::EFI ::EFI/BOOT ::loader ::loader/entries
    mcopy -i "$image" "${BOOT_EFI:-/usr/lib/systemd/boot/efi/systemd-bootx64.efi}" ::EFI/BOOT/BOOTX64.EFI
    mcopy -i "$image" boot/vmlinuz-virt ::linux.efi
    mcopy -i "$image" initrd ::initrd
    cat > alpine.conf <<CFG
title Alpine $disk
linux /linux.efi
initrd /initrd
options console=ttyS0 quiet panic=-1 testdisk=$disk
CFG
    mcopy -i "$image" alpine.conf ::loader/entries/alpine.conf
done
ovmf=${OVMF:-/usr/share/edk2/x64}
cp "$ovmf/OVMF_VARS.4m.fd" vars.fd
set -- qemu-system-x86_64 -machine q35 -m 512 -nic none -display none -serial stdio -monitor none \
    -drive if=pflash,format=raw,readonly=on,file="$ovmf/OVMF_CODE.4m.fd" \
    -drive if=pflash,format=raw,file=vars.fd \
    -drive if=virtio,format=raw,file=A.img -drive if=virtio,format=raw,file=B.img
if [ "${INTERACTIVE:-0}" = 1 ]; then
    exec "$@"
fi
exec python3 ../../tests/console.py "$@"

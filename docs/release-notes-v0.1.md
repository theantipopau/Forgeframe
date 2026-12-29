# Forgeframe 0.1 preview release notes

> **Early preview. Not for daily use.**
>
> Forgeframe 0.1 is an early development preview of the desktop. It has no
> installer, no Windows program support and no verified real-hardware support.
> Use it only in a virtual machine to look at the desktop and try the sample
> apps. Do not put important files on it, and do not use it as a daily
> operating system or server.

Status: **QEMU only.** The release image is tested in QEMU on NVMe, AHCI
(SATA) and virtio-blk disks. VirtualBox and VMware are **UNTESTED**; see
[`virtualbox.md`](virtualbox.md) for the expected settings.

## What is in the release

The release folder `build/release/` holds these files (created by
`scripts/make_release.sh`):

| File | Use |
| --- | --- |
| `forgeframe-0.1.0.img` | Raw GPT boot disk: UEFI, FAT32 EFI System Partition and a 64 MiB read-only FAT32 data partition. |
| `forgeframe-0.1.0.vdi` | The same disk converted for VirtualBox. |
| `forgeframe-0.1.0.vmdk` | The same disk converted for VMware (untested). |
| `SHA256SUMS` | SHA-256 checksums of the three files. |

The boot disk uses UEFI firmware only (Limine `BOOTX64.EFI`); legacy BIOS boot
is not supported. The data partition mounts as `/disk` and holds:

- `bin/files`, `bin/editor`, `bin/terminal`, `bin/settings` (installed apps);
- `bin/ping`, `bin/ipconfig`, `bin/nslookup`, `bin/hostname` (network tools);
- `system/fonts/forgeframe-sans-{100,125,150,200}.fffont` (M4V UI font atlases)
  and `system/icons/forgeframe-icons-{100,125,150,200}.fficon` (M4V FFICON2
  icons), which the compositor and apps share read-only;
- `hello.txt`, `docs/notes.txt`, `docs/readme.txt` and an empty `pictures/`
  folder.

The data partition has the GPT read-only attribute set, so `/disk` is
read-only in this preview on every disk type. The apps and sample files can be
opened and run, but files cannot be saved, and Settings changes apply only
until reboot.

## What works

These features are covered by the automated gates in `scripts/test.sh`:

- **Boot and desktop:** UEFI boot with the Forgeframe boot screen, then the
  desktop shell: wallpaper, centred taskbar, Start menu, search, Quick
  Settings, notifications, clock, tray network status and PS/2 mouse and
  keyboard input.
- **Display:** 1280x800 desktop (and other UEFI GOP modes), 100/125/150/200
  percent display scaling, dark, light and high-contrast themes, eight accent
  colours and default or solid wallpapers. The M4V visual refresh is included:
  Inter 4.1 UI text shared read-only from `/disk/system/fonts`, a
  premultiplied anti-aliased renderer with layered surfaces, 1 px strokes,
  elevation shadows, mica and acrylic, clock-driven window and flyout motion,
  shared FFICON2 full-colour icons, an anti-aliased cursor and calm native
  wallpapers.
- **Apps:** Files (browse, copy, rename, new folder, delete, Recycle Bin,
  context menus), Editor (typing, selection, cut/copy/paste, undo/redo, word
  wrap, save and Save As, UTF-8 and LF/CRLF handling, 64 KiB file limit),
  Terminal (built-in file commands, running `/disk/bin` programs over pipes,
  Ctrl+C to stop a program, scrollback), Settings (theme, accent and wallpaper
  with live preview and read-only warning).
- **Storage:** FAT32 read and write on virtio-blk, NVMe and AHCI (SATA) disk
  drivers, read-only GPT parsing, mount write protection for NVMe and SATA
  disks, and clean/unclean volume handling.
- **Network:** Intel e1000 and e1000e adapters, QEMU user-mode networking
  (DHCP), ARP, IPv4, ICMP `ping`, DNS `nslookup`, `ipconfig` and `hostname`.
- **USB input:** xHCI (USB 3.0) keyboard and mouse.
- **System:** ACPI shutdown and restart, process list and kill, wait events,
  pipes and standard input/output redirection.

The release image is built from the same kernel and user programs that pass
the automated suite in `scripts/test.sh`: all gates pass at 256 and 512 MiB,
and the compiler-warning check passes with 0 warnings across 61 build
configurations (55 kernel, 6 user).

## What does not work

- **No Windows programs.** There is no compatibility layer yet, so no `.exe`
  or Windows app runs. The compatibility list is empty.
- **No real hardware validation.** Only QEMU has been tested. VirtualBox,
  VMware and physical PCs are unverified. Real NVMe, SATA, network and USB
  hardware have not been tested.
- **No installer.** The release is a disk image only. There is no partition
  editor, upgrade path or disk installer.
- **No persistent `/disk` in the release image.** `/disk` is read-only, so
  Settings do not persist, Files cannot create or delete files, and Editor
  cannot save. Write access on NVMe or SATA needs a Forgeframe-GUID GPT disk
  and the `forgeframe.nvme_write=<serial>` boot option (see
  [`nvme.md`](nvme.md) and [`virtualbox.md`](virtualbox.md)); the release
  image does not set this.
- **No full network stack or browser.** DHCP, UDP, DNS and ICMP work; TCP,
  HTTP, TLS, SMB and RDP do not exist yet. The pinned Browser app is not
  installed, so launching it reports that it is unavailable.
- **Single CPU.** The kernel starts the bootstrap CPU only; `-smp 1` is
  required.
- **No audio.** There is no sound driver.
- **Limited USB.** Only xHCI (USB 3.0) controllers work; OHCI (USB 1.1) and
  EHCI (USB 2.0) are not supported.
- **No IDE/ATA or AMD PCnet support.** The boot disk must be on NVMe, AHCI
  (SATA) or virtio-blk; the network adapter must be e1000/e1000e or virtio-net.
- **Terminal is not a full terminal emulator.** It runs the shell's built-in
  commands and `/disk/bin` programs with scrollback and copy/paste, without
  full VT/ANSI escape support.
- **Display-only network tile.** The Quick Settings network tile and tray
  network tooltip show status only. Do Not Disturb is an interactive toggle;
  there is no volume control.
- **No power management beyond ACPI shutdown/restart.** No sleep, hibernate or
  battery support.

## Tested environments

| Environment | Status | Details |
| --- | --- | --- |
| QEMU 10.2.0 on Windows 11 x86_64 | **Tested** | TCG, 512 MiB, 1 vCPU, `qemu64,+smep,+smap`, OVMF `edk2-stable202611-r1`, 1280x800 VGA, e1000 NIC. The release gate boots the `.img` on NVMe, AHCI and virtio-blk disks. |
| QEMU gates at 256 and 512 MiB | **Tested** | The automated suite in `scripts/test.sh` uses QEMU TCG at 256 and 512 MiB with OVMF and the pinned devices. |
| VirtualBox | **Untested** | Expected settings (EFI on, SATA or NVMe disk, Intel PRO/1000 NIC, USB 3.0 xHCI, VMSVGA) are in [`virtualbox.md`](virtualbox.md). Attach `forgeframe-0.1.0.vdi`. |
| VMware Workstation/Player | **Untested** | Expected devices are similar; attach `forgeframe-0.1.0.vmdk` or convert the `.img`. No VMware run has been done. |
| Physical hardware | **Untested** | No physical PC boot has been done. |

## How to run

### QEMU on Windows

In Git Bash, fetch the pinned tools once and build the release:

```bash
scripts/fetch-deps.sh
scripts/make_release.sh
```

Then run `run-forgeframe.cmd` from the repository root (double-click it in
Explorer, or run it from `cmd`). It starts the pinned QEMU with the tested
settings: 512 MiB, 1 vCPU, TCG, OVMF, the release `.img` on an AHCI disk, an
Intel e1000 NIC with user-mode networking, 1280x800 display and COM1 serial
output in `build\release\forgeframe-serial.log`. Pass an image path as the
first argument to boot a different file.

### VirtualBox and VMware

Follow [`virtualbox.md`](virtualbox.md). Attach `forgeframe-0.1.0.vdi` to a
SATA (IntelAHCI) or NVMe controller with EFI on, and do not attach it to IDE.
VMware and VirtualBox are both untested; record the result before you rely on
them.

## Known issues

- **Read-only `/disk`:** expected for this preview (GPT read-only attribute).
  Files cannot be changed and Settings do not persist across reboot.
- **VirtualBox NVMe:** the NVMe controller is in the VirtualBox base package
  from 7.2 and in the Extension Pack for 7.0/7.1. Use SATA (AHCI) if your
  VirtualBox build has no NVMe controller.
- **VirtualBox network adapter:** the default AMD PCnet adapter is not
  supported. Select Intel PRO/1000 MT Desktop (82540EM), T Server (82543GC) or
  MT Server (82545EM).
- **Booting from the wrong controller:** IDE/ATA disks and legacy BIOS boot are
  not supported. NVMe boot requires EFI.
- **Slow first boot under TCG:** software emulation takes several seconds to
  reach the desktop. A hardware-accelerated VM (not tested for this release)
  may boot faster.
- **Image size:** the raw image is 130 MiB (64 MiB FAT32 ESP plus 64 MiB FAT32
  data partition). The VDI and VMDK files use sparse blocks.
- **Sample apps are preview builds:** the apps are static test/profile builds
  of the Forgeframe user programs, not a full app suite. The compatibility
  list is still empty.

## Checksums

`build/release/SHA256SUMS` lists the SHA-256 hashes of the `.img`, `.vdi` and
`.vmdk` files. Check a download from Git Bash with:

```bash
cd build/release
sha256sum -c SHA256SUMS
```

The release gate also converts the `.vdi` back to raw and requires the SHA-256
to equal the `.img`.

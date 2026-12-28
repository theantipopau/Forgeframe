# VirtualBox and VMware notes

Status: **UNTESTED in VirtualBox.** Forgeframe has not been booted in
VirtualBox yet. This document gives the settings that are expected to work,
based on the drivers in the kernel and their QEMU gates. Treat every item as
expected, not verified. Change this status line only after a real VirtualBox
run.

## Why these settings

The kernel has drivers for these devices:

| Kernel driver | PCI match | VirtualBox device | QEMU gate |
| --- | --- | --- | --- |
| AHCI (SATA) | class 01/06/01 | SATA controller (IntelAHCI) | `ahci-gate-test` |
| NVMe | class 01/08/02 | NVMe controller | `nvme-gate-test` |
| e1000 / e1000e | class 02/00/00, Intel 8086 | Intel PRO/1000 adapters | `e1000-gate-test` |
| xHCI | class 0C/03/30 | USB 3.0 (xHCI) controller | `m6-usb-gate-test` |

The kernel also uses the UEFI GOP framebuffer, ACPI, the I/O APIC, the PS/2
controller and the COM1 serial port. Limine boots the kernel through UEFI.

The kernel has **no** driver for these devices. Do not select them:

- IDE/ATA disks (the VirtualBox default IDE controller is not a boot device).
- AMD PCnet NICs (the VirtualBox default adapter type on many guest types).
- virtio-net, virtio-blk, virtio-scsi or VMware VMXNET3 adapters.
- OHCI (USB 1.1) or EHCI (USB 2.0) controllers. The USB stack binds only xHCI.
- BIOS (legacy) boot. Limine is installed as `BOOTX64.EFI` only.

## Exact VirtualBox settings

Create a 64-bit guest (for example type `Other_64`). Use the settings below.

| VirtualBox page | Setting | Value | Reason |
| --- | --- | --- | --- |
| System > Motherboard | Base Memory | 512 MB or more (1024 MB recommended) | Gates run at 256 and 512 MB. |
| System > Motherboard | Processors | 1 | The kernel starts the bootstrap CPU only. |
| System > Motherboard | Enable EFI (special OSes only) | **On** | Limine and the framebuffer need UEFI. NVMe boot needs EFI because the VirtualBox BIOS has no NVMe driver. |
| System > Motherboard | Chipset | **ICH9** for NVMe; PIIX3 or ICH9 for SATA | ICH9 gives the NVMe controller MSI support. On PIIX3 the NVMe driver is expected to fall back to INTx or polling. |
| System > Motherboard | Secure Boot | **Off** (if your build shows this option) | Limine is not signed. |
| System > Motherboard | TPM | None | Not used. |
| System > Motherboard | Pointing Device | PS/2 Mouse | The PS/2 mouse needs no USB controller. A USB Tablet needs the USB 3.0 controller below. |
| Storage | Boot disk controller | **SATA (IntelAHCI)**, port 0, or **NVMe**, port 0 | Both are supported. Do not attach the boot disk to IDE. |
| Storage | Boot disk medium | `forgeframe.vdi` (see below) | Raw boot image converted to VDI. |
| Storage | Optional data disk | 64 MiB FAT32 VDI on SATA port 1 or on NVMe | Becomes `/disk`. Read-only unless the write rule (below) is met. |
| Network > Adapter 1 | Enable Network Adapter | **On** | For DHCP, ping and DNS. |
| Network > Adapter 1 | Attached to | NAT (default) or Bridged | NAT gives 10.0.2.15 and gateway 10.0.2.2. |
| Network > Adapter 1 | Adapter Type | **Intel PRO/1000 MT Desktop (82540EM)** | Binds to the `e1000` driver. PRO/1000 T Server (82543GC) and PRO/1000 MT Server (82545EM) also bind to `e1000`. |
| Network > Adapter 1 | Advanced > Promiscuous Mode | Deny (default) | Not used. |
| USB | Enable USB Controller | **On**, **USB 3.0 (xHCI) Controller** | The USB stack binds only xHCI. |
| Display | Graphics Controller | **VMSVGA** (VBoxSVGA is also expected to work) | The kernel draws to the UEFI GOP framebuffer. It does not drive a VMware SVGA device. |
| Display | Video Memory | 128 MB | 64 MB is the expected minimum. |
| Display | Enable 3D Acceleration | **Off** | Not used. |
| Display | Monitor 1 resolution | 1024x768 minimum; 1280x800 or larger recommended | Desktop gates use 1280x800. |
| Audio | Enable Audio | Off | No audio driver. |
| Serial Ports > Port 1 | Enable Serial Port | On, COM1, Port Mode **Raw File**, path `build\vbox-serial.log` | Captures kernel logs for checks. |

VirtualBox version notes:

- The NVMe controller is in the open-source base package from VirtualBox 7.2.
  VirtualBox 7.0 and 7.1 manuals list it as part of the Extension Pack. If your
  build does not offer an NVMe controller, install the Extension Pack that
  matches the VirtualBox version, or use the SATA (AHCI) controller.
- The USB 3.0 (xHCI) controller is in the base package from VirtualBox 7.0.
  Older builds need the Extension Pack that matches the version.
- Keep USB filters empty unless you test a USB keyboard or mouse.

## Make the disk image

The build makes one raw boot image. Run these commands from the repository
root in Git Bash:

```bash
# First time only: fetch pinned Limine, OVMF and QEMU into tools/
scripts/fetch-deps.sh

# Build the kernel and the bootable image
scripts/build.sh
```

`scripts/build.sh` writes `build/forgeframe.img` (34,603,008 bytes, 33 MiB):

- Protective MBR with one partition entry, type `0xEF` (EFI System
  Partition), at LBA 2048 with 65,536 sectors (32 MiB).
- FAT16 file system with `/EFI/BOOT/BOOTX64.EFI` (Limine),
  `/EFI/BOOT/limine.conf` and `/FORGE/KERNEL.ELF`.
- Limine configuration: `graphics: yes`, kernel `boot():/FORGE/KERNEL.ELF`,
  command line `forgeframe.milestone=0 forgeframe.boot=limine`.

Convert the raw image to a VDI file for VirtualBox:

```bash
VBoxManage convertfromraw build/forgeframe.img build/forgeframe.vdi --format VDI
```

If `VBoxManage` is not on `PATH` in Git Bash, use the full path, for example:

```bash
"/c/Program Files/Oracle/VirtualBox/VBoxManage.exe" convertfromraw \
    build/forgeframe.img build/forgeframe.vdi --format VDI
```

Attach `build/forgeframe.vdi` to the SATA controller (port 0) or to the NVMe
controller (port 0) in the VM Storage settings. Do not attach it to IDE. Run
`VBoxManage convertfromraw` again after each kernel rebuild, because
`build/forgeframe.img` changes.

## Optional VBoxManage commands

The GUI settings above are the primary instructions. If you prefer the command
line, this sequence creates the same VM with a SATA boot disk and NAT Intel
NIC:

```bash
VBoxManage createvm --name Forgeframe --ostype Other_64 --register
VBoxManage modifyvm Forgeframe \
    --memory 512 --cpus 1 --firmware efi --chipset ich9 --mouse ps2 \
    --nic1 nat --nictype1 82540EM --usb-xhci on \
    --graphicscontroller vmsvga --vram 128 --accelerate3d off \
    --uart1 0x3F8 4 --uartmode1 file "$PWD/build/vbox-serial.log"
VBoxManage storagectl Forgeframe --name "SATA" --add sata \
    --controller IntelAhci --portcount 2 --bootable on
VBoxManage storageattach Forgeframe --storagectl "SATA" --port 0 --device 0 \
    --type hdd --medium build/forgeframe.vdi
```

For an NVMe boot disk, add an NVMe controller and attach a converted copy of
the boot image to it instead of the SATA boot disk:

```bash
VBoxManage storagectl Forgeframe --name "NVMe" --add pcie \
    --controller NVMe --portcount 1 --bootable on
VBoxManage storageattach Forgeframe --storagectl "NVMe" --port 0 --device 0 \
    --type hdd --medium build/forgeframe-nvme.vdi
```

If your VirtualBox version rejects a `modifyvm` option, set the same item in
the GUI.

## The `/disk` volume and write protection

The boot image is not a `/disk` volume. Its only partition has type `0xEF`,
and the FAT mount code on NVMe and SATA accepts only MBR type `0x0B` or `0x0C`
or a GPT Forgeframe partition. When the boot disk is on SATA or NVMe, the
kernel logs a refused mount with reason `unsupported-partition-type`, leaves
`/disk` unmounted and continues to boot. The desktop and the shell start, but
programs stored on `/disk` are not available without a data disk.

To add a `/disk` volume, make a 64 MiB FAT32 image and convert it to VDI:

```bash
python scripts/fat32_image.py --out build/forgeframe-data.img
VBoxManage convertfromraw build/forgeframe-data.img build/forgeframe-data.vdi --format VDI
```

Attach `build/forgeframe-data.vdi` to SATA port 1, or add it as a second disk
on the NVMe controller.

On NVMe and SATA disks the kernel protects writes. A data disk mounts
read-only by default and writes nothing. Read-write access needs all of these:

1. A GPT disk with the Forgeframe partition type GUID
   `F08E6A52-4B1D-4C8E-9A37-6D2F1C5B8E40` (built by
   `python scripts/fat32_image.py --gpt --out build/forgeframe-rw.img`).
2. The exact disk serial from the Identify command in the boot log
   (`FORGEFRAME: nvme init ... serial=...` or `FORGEFRAME: ahci init ...
   serial=...`).
3. The option `forgeframe.nvme_write=<serial>` in the Limine command line.
   Edit `boot/limine.conf`, append the option to the existing `cmdline:` line,
   then run `scripts/build.sh` and convert the new image again. The option name
   is the same for NVMe and AHCI disks.

Keep the data disk read-only for the first VirtualBox run. Read the serial from
the serial log first.

## Logs to check on the first run

Write the COM1 output to `build/vbox-serial.log` with the Raw File serial port.
Check these lines (field order can vary; the prefix is fixed):

- `FORGEFRAME: nvme init ... serial=...` or `FORGEFRAME: ahci init ...
  serial=...` for the boot disk. An absent boot controller logs
  `FORGEFRAME: nvme absent reason=no-device ...` or
  `FORGEFRAME: ahci absent reason=no-device ...`.
- `FORGEFRAME: ahci init ... completion=msi` on SATA with ICH9, or
  `completion=intx` / `polled=yes` with `fallback-reason=...` on PIIX3.
- `FORGEFRAME: e1000 init ... completion=msi|intx polled=no|yes link=up
  mac-source=eeprom|ral-rah ...`. An absent NIC logs `FORGEFRAME: e1000 absent
  reason=no-device ...` when the adapter type is AMD PCnet or virtio-net.
- `FORGEFRAME: m5b net driver backend=e1000 ...`.
- `FORGEFRAME: m6 usb controller ... bound=xhci ...` for the USB 3.0
  controller. Without xHCI: `FORGEFRAME: m6 usb controller absent
  reason=no-xhci-controller driver=none action=continue`.
- `FORGEFRAME: m3d fat mount refused ... reason=unsupported-partition-type`
  for the `0xEF` boot partition, followed by a normal desktop boot.
- `FORGEFRAME: nvme mount-rule ...` or `FORGEFRAME: ahci mount-rule ...` for
a data disk. A default data disk shows `write-protect=yes`
`action=read-only reason=partition-type-not-forgeframe`.

## Troubleshooting

| Symptom | Check |
| --- | --- |
| VirtualBox firmware/EFI screen shows no boot device | EFI is on. The VDI is attached to SATA or NVMe, not IDE. The boot image is `build/forgeframe.vdi` from the current build. |
| "FATAL: No bootable medium found" | EFI is off (BIOS cannot boot the NVMe disk), or no controller has the boot VDI. |
| Black screen or no desktop | Display controller is VMSVGA or VBoxSVGA, video memory is 64 MB or more, 3D acceleration is off. Check the serial log for framebuffer lines. |
| No network | Adapter type is Intel PRO/1000 MT Desktop, T Server or MT Server. AMD PCnet and virtio-net are not supported. Check for `FORGEFRAME: e1000 init ... link=up`. |
| USB keyboard or mouse does not work | USB controller is USB 3.0 (xHCI). OHCI and EHCI are not supported. A PS/2 mouse works without USB. |
| `/disk` is missing | The boot image partition has type `0xEF` and is not a data volume. Attach a second FAT32 disk (see above). |
| `ping` or `ipconfig` not found in the shell | Those programs live on `/disk`. The `/disk` volume is not mounted. |
| `/disk` is read-only | Expected for NVMe and SATA disks without a Forgeframe GPT disk and a matching `forgeframe.nvme_write=<serial>` option. |

## VMware note

VMware Workstation and VMware Player use similar emulated devices: UEFI
firmware, a SATA (AHCI) or NVMe virtual disk, an e1000 or e1000e network
adapter, a USB 3.x (xHCI) controller and an SVGA/VMSVGA display with a GOP
framebuffer. These VMware settings are also **UNTESTED**. No VMware-specific
steps are verified.

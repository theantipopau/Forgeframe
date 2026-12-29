# First boot on Matt's PC

This is the step-by-step plan for the first Forgeframe boot on Matt's PC:
Ryzen 7 9800X3D, Radeon RX 9070 XT, NVMe SSD, UEFI firmware. This is a plan,
not a result. All real-hardware statements are unverified until a named run is
recorded (see [`hardware-bringup-plan.md`](hardware-bringup-plan.md) and
[`hardware-observability.md`](hardware-observability.md)).

## Safety rules: read these first

- **Write only the USB stick.** Rufus erases the whole device that you select.
  Check the device name and size before you click START. Do not select the NVMe
  drive or any other disk.
- **The main drive is never touched by Forgeframe.** Forgeframe mounts only a
  GPT partition with the Forgeframe type GUID
  `F08E6A52-4B1D-4C8E-9A37-6D2F1C5B8E40`. It ignores the Windows EFI System
  Partition, MSR, NTFS data and Recovery partitions. If no partition on a disk
  has this GUID, Forgeframe mounts nothing from that disk and logs
  `reason=gpt-no-forgeframe-partition`. It never writes to another disk.
- **NVMe and SATA disks are read-only by default.** Forgeframe mounts such a
  disk read-write only when the command line has
  `forgeframe.nvme_write=<exact disk serial>` for that disk. Do not add that
  option during this test. The release data partition also has the GPT
  read-only attribute (bit 60) set.
- **The image is not an installer.** Forgeframe runs from the USB stick. It
  does not install to the NVMe drive.
- **Unplug other USB storage.** Keep only the target USB stick connected, so
  that you cannot select the wrong device by mistake.

## 1. Prepare the USB stick

You need:

- The release image `forgeframe-0.1.0.img` (136 MiB; SHA-256 in
  `SHA256SUMS` beside it).
- A USB stick of 256 MB or larger. Rufus erases all data on it.
- Rufus for Windows.

Steps:

1. Check the image hash. In PowerShell:
   `Get-FileHash .\forgeframe-0.1.0.img -Algorithm SHA256`
   and compare it with `SHA256SUMS`.
2. Plug in the USB stick. Close all windows that use it.
3. Start Rufus.
4. In **Device**, select the USB stick only. Check the drive letter and size.
5. Click **SELECT** (or **Disk or ISO image** -> **SELECT**) and choose
   `forgeframe-0.1.0.img`.
6. Set **Partition scheme** to **GPT** and **Target system** to
   **UEFI (non CSM)**.
7. If Rufus shows an image mode choice, select **Write in DD Image mode**.
   Rufus writes a raw `.img` file in DD mode; do not switch to ISO mode.
8. Click **START**. Confirm the erase warning. Wait until the status is
   **READY**.
9. Close Rufus and eject the USB stick.

Do not copy files to the stick with Windows Explorer. The raw image contains
its own GPT, EFI System Partition, Limine, kernel and read-only data partition.

## 2. Check the UEFI firmware settings

Restart the PC and enter firmware setup (usually **Del** or **F2** at power on).
The menu names differ by board vendor; find the equivalent items.

1. **Boot mode:** UEFI only. Set **CSM** (Compatibility Support Module) to
   **Disabled** / **Off**.
2. **Secure Boot:** set to **Disabled**. Limine is not signed. If the firmware
   has a UEFI-only key mode, leave the keys as they are unless the firmware
   requires a change.
3. **Fast Boot:** set to **Disabled** if the boot menu is hard to reach.
4. **SATA mode:** **AHCI** if the board has a SATA mode item (RAID/RST is not
   supported by the AHCI driver; NVMe does not use this setting).
5. Save and exit (usually **F10**). Insert the USB stick before the next power
   on.

## 3. Select the USB stick from the boot menu

1. Power on the PC and press the one-time boot menu key (often **F11**,
   **F12**, **F8** or **Esc**; check the board manual).
2. Select the entry that starts with **UEFI:** and names the USB stick, for
   example **UEFI: SanDisk Cruzer** or **UEFI OS (USB stick)**.
3. Do not select **Windows Boot Manager** or the NVMe drive.
4. If the boot menu does not list the stick, enter firmware setup and check
   that USB boot is enabled, then try again. Use a USB port directly on the
   rear panel of the motherboard, not a front-panel hub.

The Limine menu stays for 1 second and then boots entry 1 by default. Press an
arrow key in that second to stop the countdown.

## 4. What success looks like

The expected order is:

1. The Limine menu shows the Forgeframe entries, then the kernel starts.
2. With the normal entry, the Forgeframe boot screen shows the logo and the
   frame/status summary text.
3. The desktop starts: the Forgeframe wallpaper, a taskbar with the Start
   button and a clock.
4. The mouse cursor moves and the keyboard works. Start opens the Start menu.

What is expected to be missing on this first boot:

- **`/disk` may be unmounted.** Forgeframe has no USB storage driver. The USB
  stick is read by the UEFI firmware to load Limine and the kernel, but the
  kernel does not see the stick as a block disk. The Windows NVMe layout has
  no Forgeframe partition, so the kernel correctly mounts nothing from it.
  Therefore the desktop and the embedded shell still start, but the programs
  in `/disk/bin` (Files, Terminal, Editor, Settings) will not start. This is
  expected in this preview, not a boot failure. Do not add
  `forgeframe.nvme_write=` to try to mount the main drive.
- **No network.** There is no Wi-Fi driver. Wired networking works only if the
  NIC matches the drivers in this build and is unverified on real hardware.

If the desktop starts and the keyboard and mouse work, the boot succeeded for
this preview even if `/disk` programs are unavailable.

## 5. If it stops: what to photograph

Serial output is not available on this PC. The screen is the only record.

If the boot stops, hangs, restarts, or shows an error, photograph:

1. The whole screen, including any firmware or Limine message.
2. A close-up of the **last 3 to 5 lines** on the screen. Include the complete
   text, including any `FATAL`, `PANIC` or `EXCEPTION` line.
3. The boot menu entry that you selected (if the failure is in firmware or
   Limine).
4. The screen with the on-screen boot log if you used the diagnostic entry
   (see the next section). The last `> stage` line shows where it stopped.

Record the date, firmware version, USB stick model, which video port you used
(HDMI or DisplayPort), and whether the keyboard and mouse worked. Photograph
the screen before you power off. Hold the power button for 4 seconds to turn
off the PC if the normal shutdown does not work.

After the test, remove the USB stick and restore any firmware settings that
you changed.

## 6. On-screen boot log (`forgeframe.bootlog=screen`)

The kernel has an optional boot log on the framebuffer. Add
`forgeframe.bootlog=screen` to the kernel command line to enable it. The
desktop Limine configuration in this source tree has a second menu entry for
this:

- `/Forgeframe OS (desktop, boot log on screen)` has
  `forgeframe.bootlog=screen` on its `cmdline:` line.
- `/Forgeframe OS (Milestone 4A desktop)` is entry 1 and boots normally.

At the Limine menu, press **Down** in the 1-second countdown, select the entry
with **boot log on screen**, and press **Enter**. If the image was built before
this entry was added, the menu has only the normal entry; a debug build from
this source tree (`./scripts/build.sh --desktop`, image
`build/forgeframe-desktop.img`) includes the second entry. You can also add
`forgeframe.bootlog=screen` to the `cmdline:` line in `EFI/BOOT/limine.conf`
on a writable ESP copy.

When the option is active:

- The normal logo boot screen is skipped.
- The screen shows the header
  `FORGEFRAME BOOT LOG - forgeframe.bootlog=screen` and one line per completed
  stage, for example `> memory-map`.
- Serial (when present) also logs `FORGEFRAME: bootlog enabled mode=screen ...`
  and `FORGEFRAME: bootlog stage=<name>`.

Stages, in order:

| Stage line | Meaning |
| --- | --- |
| `limine-handoff` | Limine passed control to the kernel and the command line was copied |
| `base-revision-ok` | The Limine base revision was accepted |
| `exception-tables-ready` | GDT, TSS and IDT are installed and verified |
| `memory-map` | The memory map was read from the bootloader |
| `frames` | The physical frame allocator is initialised |
| `page-tables` | Kernel page tables are installed and the framebuffer is mapped |
| `stack` | The guarded kernel stack is active |
| `heap` | The kernel heap is initialised |
| `acpi` | ACPI tables (MADT/FADT/DSDT/SSDT) and `_S5` are parsed |
| `pci` | PCI devices are enumerated |
| `disk` | Disk drivers and mounts are probed |
| `net` | Network devices are probed |
| `usb` | xHCI USB controllers and devices are probed |
| `timer` | The local APIC timer is running |
| `rtc` | The CMOS real-time clock is read |
| `display` | The framebuffer and resolution are set up |
| `scheduler` | Processes, VFS and scheduler are ready |
| `hello` | The embedded hello program ran once |
| `boot-complete` | Kernel boot completed |
| `supervisor` | The user-space shell and compositor are starting |

If the last line is `> memory-map`, the next step (the frame allocator)
failed or the boot is stuck there. If the header is not on the screen, the
kernel did not reach the boot log; look at the firmware and Limine messages.
The on-screen boot log is gated in QEMU (`BOOTLOG` gate,
`scripts/bootlog_test.py`) and is unverified on real hardware.

## 7. Known risks and limits

- **GPU is framebuffer-only.** There is no Forgeframe Radeon driver for the
  RX 9070 XT. The display depends on the UEFI GOP linear framebuffer that the
  firmware leaves at handoff. Forgeframe accepts only RGB framebuffers with
  16, 24 or 32 bits per pixel and valid channel masks. It does no modesetting,
  has no GPU acceleration and maps the framebuffer uncached. If the firmware
  does not provide a supported framebuffer, the screen stays blank or the boot
  screen falls back to serial-only.
- **USB is tested only in QEMU.** xHCI controllers, hubs, keyboard and mouse
  pass gates against QEMU `qemu-xhci` only. A real xHCI controller may behave
  differently. Use a keyboard and mouse directly on rear USB ports. Forgeframe
  has no USB storage driver, so the USB stick's data partition is not mounted
  as `/disk`.
- **No Wi-Fi.** There is no wireless driver. Do not expect network access on
  Wi-Fi. A wired NIC works only if it matches a driver in this build and is
  unverified on real hardware.
- **Memory above 4 GiB.** This PC likely has more than 4 GiB of RAM. The
  current frame allocator fails closed when usable memory ends above the
  4096 MiB metadata limit (`FORGEFRAME: FATAL: usable memory ends at ... above
  the 4096 MiB metadata limit`). If that happens, boot stops during the
  frames stage, and `> memory-map` is the last on-screen log line. This is a
  known blocker in [`hardware-bringup-plan.md`](hardware-bringup-plan.md); the
  release image has no workaround.
- **Real NVMe is unverified.** The NVMe driver and its read-only GPT mount
  rules pass QEMU gates only. On the Windows-style NVMe layout, nothing is
  mounted (`reason=gpt-no-forgeframe-partition`) and the disk is unchanged.
- **Shutdown and restart are unverified.** Power off uses the ACPI PM1 control
  block and `_S5` (from the DSDT, or from an SSDT when the DSDT has none). If
  no table has `_S5`, the kernel falls back to QEMU shutdown ports, which do
  nothing on a real PC; hold the power button in that case.
- **First boot is unverified overall.** Every QEMU gate is evidence for QEMU
  only. Record the test-PC run separately from VM results.

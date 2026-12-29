#!/usr/bin/env python3
"""Build the versioned Forgeframe release disk image.

The image uses GPT with two FAT32 partitions:

  * partition 1: EFI System Partition (type C12A7328-F81F-11D2-BA4B-00A0C93EC93B),
    holding /EFI/BOOT/BOOTX64.EFI (Limine), /EFI/BOOT/limine.conf and
    /FORGE/KERNEL.ELF;
  * partition 2: Forgeframe data partition (type F08E6A52-4B1D-4C8E-9A37-6D2F1C5B8E40),
    holding the installed apps under bin/, sample files in docs/ and
    hello.txt, an empty pictures/ folder, and the per-scale UI font and
    FFICON2 icon blobs under system/fonts/ and system/icons/.

The data partition has GPT attribute bit 60 set, so the preview mounts /disk
read-only on every disk backend. Both FAT32 volumes are built with FatBuilder
from scripts/fat32_image.py; the GPT header, entries and protective MBR are
written here so no host partitioning tool is needed.
"""

from __future__ import annotations

import argparse
import os
import struct
import sys
import zlib

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(HERE)
sys.path.insert(0, HERE)

import fat32_image as fat  # noqa: E402

SECTOR = 512
ESP_START_LBA = 2048
ESP_SECTORS = 131072  # 64 MiB
DATA_START_LBA = ESP_START_LBA + ESP_SECTORS
DATA_SECTORS = 131072  # 64 MiB
TAIL_SECTORS = 2048
TOTAL_SECTORS = DATA_START_LBA + DATA_SECTORS + TAIL_SECTORS

# GPT partition type GUIDs in on-disk mixed-endian byte order.
EFI_SYSTEM_GUID = bytes.fromhex("28732ac11ff8d211ba4b00a0c93ec93b")
FORGEFRAME_DATA_GUID = fat.GPT_FORGEFRAME_DATA_GUID
DISK_GUID = bytes(range(0x10, 0x20))
ESP_UNIQUE_GUID = bytes(range(0x20, 0x30))
DATA_UNIQUE_GUID = bytes(range(0x30, 0x40))

BIN_SOURCES = (
    ("files", "m4c-files.elf"),
    ("editor", "editor.elf"),
    ("terminal", "terminal.elf"),
    ("settings", "settings.elf"),
    ("ping", "ping.elf"),
    ("ipconfig", "ipconfig.elf"),
    ("nslookup", "nslookup.elf"),
    ("hostname", "hostname.elf"),
)
UI_FONT_SCALES = (100, 125, 150, 200)


def fat32_volume(
    files: list[tuple[str, bytes]],
    directories: list[str],
    total_sectors: int,
    hidden_lba: int,
) -> bytes:
    builder = fat.FatBuilder(total_sectors, mbr=False)
    fat.build_tree(builder, files, directories)
    builder.finalize_layout()
    image = bytearray(builder.image)
    # A partition volume records its start LBA in the BPB hidden-sectors field
    # of both the primary and backup boot sectors.
    for sector in (0, fat.BACKUP_BOOT_SECTOR):
        offset = sector * SECTOR
        struct.pack_into("<I", image, offset + 28, hidden_lba)
    return bytes(image)


def read_file(path: str) -> bytes:
    if not os.path.isfile(path):
        raise SystemExit(f"error: missing input file: {path}")
    with open(path, "rb") as handle:
        return handle.read()


def sample_files(
    user_dir: str, generated_dir: str, version: str
) -> tuple[list[tuple[str, bytes]], list[str]]:
    files: list[tuple[str, bytes]] = []
    for name, source in BIN_SOURCES:
        files.append((f"bin/{name}", read_file(os.path.join(user_dir, source))))
    # The M4V UI font and FFICON2 icons live on /disk per display scale; the
    # compositor and apps load and share them read-only. Without these files
    # the desktop falls back to the console font and embedded FFICON1 icons.
    for percent in UI_FONT_SCALES:
        files.append(
            (
                f"system/fonts/forgeframe-sans-{percent}.fffont",
                read_file(os.path.join(generated_dir, f"ui_font-{percent}.fffont")),
            )
        )
        files.append(
            (
                f"system/icons/forgeframe-icons-{percent}.fficon",
                read_file(
                    os.path.join(
                        generated_dir, "icons", f"forgeframe-icons-{percent}.fficon"
                    )
                ),
            )
        )
    tagline = f"Forgeframe {version} preview".encode("ascii")
    files.append(
        (
            "hello.txt",
            b"Forgeframe " + version.encode("ascii") + b" preview\r\n\r\n"
            b"Hello from the Forgeframe sample disk.\r\n"
            b"This /disk volume is read-only in this preview.\r\n",
        )
    )
    files.append(("docs/notes.txt", b"alpha\nbeta\ngamma\n"))
    files.append(
        (
            "docs/readme.txt",
            tagline + b"\r\n\r\n"
            b"Sample files for the early preview.\r\n"
            b"Installed apps are in /disk/bin: Files, Editor, Terminal, Settings,\r\n"
            b"ping, ipconfig, nslookup and hostname.\r\n",
        )
    )
    return files, [
        "bin",
        "docs",
        "pictures",
        "system",
        "system/fonts",
        "system/icons",
    ]


def gpt_entry(
    type_guid: bytes,
    unique_guid: bytes,
    first_lba: int,
    last_lba: int,
    attributes: int,
    name: str,
) -> bytes:
    entry = bytearray(128)
    entry[0:16] = type_guid
    entry[16:32] = unique_guid
    struct.pack_into("<QQQ", entry, 32, first_lba, last_lba, attributes)
    encoded = name.encode("utf-16-le")[:72]
    entry[56 : 56 + len(encoded)] = encoded
    return bytes(entry)


def gpt_header(current_lba: int, backup_lba: int, entries_lba: int, entries_crc: int) -> bytes:
    header = bytearray(SECTOR)
    header[0:8] = b"EFI PART"
    struct.pack_into("<I", header, 8, 0x00010000)
    struct.pack_into("<I", header, 12, 92)
    struct.pack_into("<Q", header, 24, current_lba)
    struct.pack_into("<Q", header, 32, backup_lba)
    struct.pack_into("<Q", header, 40, 34)
    struct.pack_into("<Q", header, 48, TOTAL_SECTORS - 34)
    header[56:72] = DISK_GUID
    struct.pack_into("<Q", header, 72, entries_lba)
    struct.pack_into("<I", header, 80, 128)
    struct.pack_into("<I", header, 84, 128)
    struct.pack_into("<I", header, 88, entries_crc)
    struct.pack_into("<I", header, 16, zlib.crc32(header[:92]) & 0xFFFFFFFF)
    return bytes(header)


def build_disk(
    esp_bytes: bytes,
    data_bytes: bytes,
) -> tuple[bytes, bytes]:
    entries = bytearray(128 * 128)
    entries[0:128] = gpt_entry(
        EFI_SYSTEM_GUID,
        ESP_UNIQUE_GUID,
        ESP_START_LBA,
        ESP_START_LBA + ESP_SECTORS - 1,
        0,
        "EFI System",
    )
    entries[128:256] = gpt_entry(
        FORGEFRAME_DATA_GUID,
        DATA_UNIQUE_GUID,
        DATA_START_LBA,
        DATA_START_LBA + DATA_SECTORS - 1,
        1 << 60,
        "Forgeframe",
    )
    entries_crc = zlib.crc32(entries) & 0xFFFFFFFF
    backup_lba = TOTAL_SECTORS - 1
    backup_entries_lba = backup_lba - 32
    primary_header = gpt_header(1, backup_lba, 2, entries_crc)
    backup_header = gpt_header(backup_lba, 1, backup_entries_lba, entries_crc)

    mbr = bytearray(SECTOR)
    entry = 446
    mbr[entry + 1 : entry + 4] = bytes([0x00, 0x02, 0x00])
    mbr[entry + 4] = 0xEE
    mbr[entry + 5 : entry + 8] = bytes([0xFF, 0xFF, 0xFF])
    struct.pack_into("<II", mbr, entry + 8, 1, min(TOTAL_SECTORS - 1, 0xFFFFFFFF))
    mbr[510:512] = b"\x55\xAA"

    image = bytearray(TOTAL_SECTORS * SECTOR)
    image[0:SECTOR] = mbr
    image[SECTOR : 2 * SECTOR] = primary_header
    image[2 * SECTOR : 34 * SECTOR] = entries
    esp_offset = ESP_START_LBA * SECTOR
    image[esp_offset : esp_offset + len(esp_bytes)] = esp_bytes
    data_offset = DATA_START_LBA * SECTOR
    image[data_offset : data_offset + len(data_bytes)] = data_bytes
    image[backup_entries_lba * SECTOR : (backup_entries_lba + 32) * SECTOR] = entries
    image[backup_lba * SECTOR : (backup_lba + 1) * SECTOR] = backup_header
    return bytes(image), bytes(entries)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--kernel", required=True, help="desktop kernel ELF")
    parser.add_argument("--limine", required=True, help="Limine BOOTX64.EFI")
    parser.add_argument("--config", required=True, help="limine.conf for the desktop profile")
    parser.add_argument("--user-dir", default=os.path.join("build", "user"), help="built user ELF directory")
    parser.add_argument(
        "--generated-dir",
        default=os.path.join("build", "generated"),
        help="built UI font and FFICON2 icon directory",
    )
    parser.add_argument("--version", default="0.1.0")
    parser.add_argument("--out", required=True)
    args = parser.parse_args()

    kernel = read_file(args.kernel)
    if kernel[:4] != b"\x7fELF":
        raise SystemExit(f"error: {args.kernel} is not an ELF file")
    limine = read_file(args.limine)
    config = read_file(args.config)

    esp_files = [
        ("EFI/BOOT/BOOTX64.EFI", limine),
        ("EFI/BOOT/limine.conf", config),
        ("FORGE/KERNEL.ELF", kernel),
    ]
    esp_dirs = ["EFI", "EFI/BOOT", "FORGE"]
    data_files, data_dirs = sample_files(args.user_dir, args.generated_dir, args.version)

    esp_bytes = fat32_volume(esp_files, esp_dirs, ESP_SECTORS, ESP_START_LBA)
    data_bytes = fat32_volume(data_files, data_dirs, DATA_SECTORS, DATA_START_LBA)
    image, entries = build_disk(esp_bytes, data_bytes)

    out_dir = os.path.dirname(os.path.abspath(args.out))
    os.makedirs(out_dir, exist_ok=True)
    with open(args.out, "wb") as handle:
        handle.write(image)

    esp_used = sum(len(data) for _, data in esp_files)
    data_used = sum(len(data) for _, data in data_files)
    print(
        f"wrote {args.out}: {len(image)} bytes, {TOTAL_SECTORS} sectors, GPT 128x128 entries"
    )
    print(
        f"  ESP  LBA {ESP_START_LBA}+{ESP_SECTORS} ({ESP_SECTORS * SECTOR} bytes, FAT32), "
        f"files={len(esp_files)} bytes={esp_used}"
    )
    print(
        f"  data LBA {DATA_START_LBA}+{DATA_SECTORS} ({DATA_SECTORS * SECTOR} bytes, FAT32, "
        f"read-only attribute), files={len(data_files)} bytes={data_used}"
    )
    print(f"  /EFI/BOOT/BOOTX64.EFI   {len(limine)} bytes")
    print(f"  /EFI/BOOT/limine.conf   {len(config)} bytes")
    print(f"  /FORGE/KERNEL.ELF       {len(kernel)} bytes")
    print(
        "  /disk sample files: hello.txt, docs/notes.txt, docs/readme.txt, pictures/, "
        "bin/, system/fonts/ and system/icons/ (UI font and FFICON2 icons at 100/125/150/200%)"
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())

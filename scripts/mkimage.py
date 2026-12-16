#!/usr/bin/env python3
"""Build the Forgeframe OS UEFI-bootable disk image.

Output: a raw disk image with an MBR, one EFI System Partition (type 0xEF)
holding a FAT16 filesystem, and this layout:

    /EFI/BOOT/BOOTX64.EFI   Limine (UEFI x86_64), the bootloader
    /EFI/BOOT/limine.conf   bootloader configuration
    /FORGE/KERNEL.ELF       the kernel

No external tools are needed: the FAT16 formatter, the long-filename writer, and
the file writer are all in this file. Only the writer's VFAT long-name entries
are used where an 8.3 name is not possible (`limine.conf`).

The writer validates geometry before writing: cluster count must be in the
FAT16 range, the FAT must hold every cluster, and directories must fit.
"""

from __future__ import annotations

import argparse
import struct
import sys

SECTOR = 512
PART_START_LBA = 2048
PART_SECTORS = 65536  # 32 MiB partition
RESERVED_SECTORS = 4
NUM_FATS = 2
ROOT_ENTRIES = 512
SECTORS_PER_CLUSTER = 8  # 4 KiB clusters
VOLUME_LABEL = b"FORGEFRAME "
VOLUME_ID = 0x46464730  # fixed, for reproducible images
ALLOWED_83 = set("ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789_-~!#$%&'()@^`{}")

ROOT_DIR_SECTORS = (ROOT_ENTRIES * 32 + SECTOR - 1) // SECTOR


def _fat_size_sectors() -> int:
    """FAT16 FAT size, from the Microsoft fatgen formula."""
    tmp1 = PART_SECTORS - (RESERVED_SECTORS + ROOT_DIR_SECTORS)
    tmp2 = (256 * SECTORS_PER_CLUSTER + NUM_FATS) // 2
    return (tmp1 + tmp2 - 1) // tmp2


FAT_SECTORS = _fat_size_sectors()
DATA_START_SECTOR = RESERVED_SECTORS + NUM_FATS * FAT_SECTORS + ROOT_DIR_SECTORS
DATA_SECTORS = PART_SECTORS - DATA_START_SECTOR
CLUSTER_COUNT = DATA_SECTORS // SECTORS_PER_CLUSTER
CLUSTER_BYTES = SECTORS_PER_CLUSTER * SECTOR
MAX_CLUSTER = CLUSTER_COUNT + 1


def put16(buf: bytearray, offset: int, value: int) -> None:
    struct.pack_into("<H", buf, offset, value)


def put32(buf: bytearray, offset: int, value: int) -> None:
    struct.pack_into("<I", buf, offset, value)


def lba_to_chs(lba: int) -> bytes:
    heads, sectors = 64, 32
    cylinder = lba // (heads * sectors)
    remainder = lba % (heads * sectors)
    head = remainder // sectors
    sector = remainder % sectors + 1
    if cylinder > 1023:
        return bytes((0xFE, 0xFF, 0xFF))
    return bytes((head & 0xFF, ((cylinder >> 2) & 0xC0) | (sector & 0x3F), cylinder & 0xFF))


def split_name(name: str) -> tuple[str, str]:
    upper = name.upper()
    if "." in upper:
        base, ext = upper.rsplit(".", 1)
    else:
        base, ext = upper, ""
    return base, ext


def short_name(name: str, used: set[str]) -> tuple[bytes, bool]:
    """Return (11-byte short name, needs_long_name_entry).

    Windows and UEFI both require a short name for every entry; when the real
    name does not fit or is not already uppercase, a VFAT long-name entry
    carries it and the short name becomes a `~N` alias.
    """
    base, ext = split_name(name)
    fits = 1 <= len(base) <= 8 and len(ext) <= 3 and all(c in ALLOWED_83 for c in base + ext)
    candidate = base.ljust(8) + ext.ljust(3)
    needs_lfn = (not fits) or name != name.upper() or candidate in used
    if needs_lfn:
        clean = "".join(c for c in base if c in ALLOWED_83) or "FILE"
        counter = 1
        while True:
            suffix = f"~{counter}"
            alias = (clean[: max(1, 8 - len(suffix))] + suffix).ljust(8)
            candidate = alias + ext[:3].ljust(3)
            if candidate not in used:
                break
            counter += 1
    # Padding is spaces; the name characters themselves were validated above.
    if len(candidate) != 11:
        raise ValueError(f"bad short name length for {name!r}")
    used.add(candidate)
    return candidate.encode("ascii"), needs_lfn


def lfn_entries(name: str, short: bytes) -> bytes:
    """VFAT long-name directory entries for `name`, in on-disk order."""
    checksum = 0
    for byte in short:
        checksum = (((checksum & 1) << 7) + (checksum >> 1) + byte) & 0xFF

    units = [ord(c) for c in name]
    if len(units) % 13 == 0:
        units.append(0)  # terminator chunk
    else:
        units += [0] * (13 - len(units) % 13)
    while len(units) % 13:
        units.append(0xFFFF)
    units += [0xFFFF] * ((13 - len(units) % 13) % 13)

    chunks = [units[i : i + 13] for i in range(0, len(units), 13)]
    entries = []
    for index in range(len(chunks), 0, -1):
        chunk = chunks[index - 1]
        entry = bytearray(32)
        entry[0] = index | (0x40 if index == len(chunks) else 0)
        for i in range(5):
            put16(entry, 1 + 2 * i, chunk[i])
        entry[11] = 0x0F  # long name
        entry[12] = 0
        entry[13] = checksum
        for i in range(6):
            put16(entry, 14 + 2 * i, chunk[5 + i])
        put16(entry, 26, 0)
        for i in range(2):
            put16(entry, 28 + 2 * i, chunk[11 + i])
        entries.append(bytes(entry))
    return b"".join(entries)


def lfn_entry_count(name: str) -> int:
    return (len(name) + 1 + 12) // 13


def dir_entry(name11: bytes, attr: int, cluster: int, size: int) -> bytes:
    if len(name11) != 11:
        raise ValueError("directory names are 11 bytes")
    entry = bytearray(32)
    entry[0:11] = name11
    entry[11] = attr
    entry[12] = 0  # NT reserved
    entry[13] = 0  # creation time, tenths
    put16(entry, 14, 0)  # creation time 00:00:00
    put16(entry, 16, 0x21)  # creation date 1980-01-01
    put16(entry, 18, 0x21)  # last access date
    put16(entry, 20, 0)  # high cluster word (FAT16: always 0)
    put16(entry, 22, 0)  # write time
    put16(entry, 24, 0x21)  # write date
    put16(entry, 26, cluster & 0xFFFF)
    put32(entry, 28, size)
    return bytes(entry)


class Node:
    def __init__(self, name: str, is_dir: bool, data: bytes = b""):
        self.name = name
        self.is_dir = is_dir
        self.data = data
        self.children: list[Node] = []
        self.cluster = 0
        self.clusters: list[int] = []
        self.short = b""
        self.lfn = b""

    def assign_names(self) -> None:
        if not self.is_dir:
            return
        used: set[str] = set()
        for child in self.children:
            child.short, needs_lfn = short_name(child.name, used)
            child.lfn = lfn_entries(child.name, child.short) if needs_lfn else b""
            child.assign_names()


def build_volume(tree: Node) -> tuple[bytes, bytes, bytes]:
    """Return (FAT bytes, cluster data, root directory bytes)."""
    fat = [0] * (CLUSTER_COUNT + 2)
    fat[0] = 0xFFF8
    fat[1] = 0xFFFF
    state = {"next": 2}

    def alloc(count: int) -> list[int]:
        if count == 0:
            return []
        start = state["next"]
        if start + count > MAX_CLUSTER + 1:
            raise RuntimeError("volume is full")
        chain = list(range(start, start + count))
        for index, cluster in enumerate(chain):
            fat[cluster] = 0xFFFF if index == count - 1 else cluster + 1
        state["next"] += count
        return chain

    def allocate(node: Node) -> None:
        if node.is_dir:
            units = 1 if node.name == "" else 2
            for child in node.children:
                units += 1 + (lfn_entry_count(child.name) if child.lfn else 0)
            node.clusters = alloc((units * 32 + CLUSTER_BYTES - 1) // CLUSTER_BYTES)
            node.cluster = node.clusters[0] if node.clusters else 0
            for child in node.children:
                allocate(child)
        else:
            count = (len(node.data) + CLUSTER_BYTES - 1) // CLUSTER_BYTES
            node.clusters = alloc(count)
            node.cluster = node.clusters[0] if node.clusters else 0

    allocate(tree)

    def serialise(node: Node, parent_cluster: int) -> bytes:
        entries: list[bytes] = []
        if node.name == "":
            entries.append(dir_entry(VOLUME_LABEL, 0x08, 0, 0))
        else:
            entries.append(dir_entry(b".          ", 0x10, node.cluster, 0))
            entries.append(dir_entry(b"..         ", 0x10, parent_cluster, 0))
        for child in node.children:
            if child.lfn:
                entries.append(child.lfn)
            attr = 0x10 if child.is_dir else 0x20
            entries.append(
                dir_entry(
                    child.short,
                    attr,
                    child.cluster,
                    0 if child.is_dir else len(child.data),
                )
            )
        return b"".join(entries)

    data = bytearray(CLUSTER_COUNT * CLUSTER_BYTES)
    root = {"payload": b""}

    def write_clusters(chain: list[int], payload: bytes) -> None:
        for index, cluster in enumerate(chain):
            chunk = payload[index * CLUSTER_BYTES : (index + 1) * CLUSTER_BYTES]
            offset = (cluster - 2) * CLUSTER_BYTES
            data[offset : offset + len(chunk)] = chunk

    def write_tree(node: Node, parent_cluster: int) -> None:
        if node.is_dir:
            payload = serialise(node, parent_cluster)
            if node.name == "":
                if len(payload) > ROOT_DIR_SECTORS * SECTOR:
                    raise RuntimeError("root directory is full")
                root["payload"] = payload
            else:
                write_clusters(node.clusters, payload)
            for child in node.children:
                write_tree(child, node.cluster)
        else:
            write_clusters(node.clusters, node.data)

    write_tree(tree, 0)

    fat_bytes = bytearray(FAT_SECTORS * SECTOR)
    for cluster, value in enumerate(fat):
        if cluster * 2 + 2 > len(fat_bytes):
            break
        struct.pack_into("<H", fat_bytes, cluster * 2, value)

    return bytes(fat_bytes), bytes(data), root["payload"]


def build_image(tree: Node) -> bytes:
    fat_bytes, data, root_payload = build_volume(tree)

    image = bytearray((PART_START_LBA + PART_SECTORS) * SECTOR)

    # MBR with one active EFI System Partition.
    mbr = bytearray(SECTOR)
    entry = bytearray(16)
    entry[0] = 0x80
    entry[1:4] = lba_to_chs(PART_START_LBA)
    entry[4] = 0xEF
    entry[5:8] = lba_to_chs(PART_START_LBA + PART_SECTORS - 1)
    put32(entry, 8, PART_START_LBA)
    put32(entry, 12, PART_SECTORS)
    mbr[446:462] = entry
    mbr[510] = 0x55
    mbr[511] = 0xAA
    image[0:SECTOR] = mbr

    part = PART_START_LBA * SECTOR

    boot = bytearray(SECTOR)
    boot[0:3] = b"\xEB\x3C\x90"
    boot[3:11] = b"FORGEFRM"
    put16(boot, 11, SECTOR)
    boot[13] = SECTORS_PER_CLUSTER
    put16(boot, 14, RESERVED_SECTORS)
    boot[16] = NUM_FATS
    put16(boot, 17, ROOT_ENTRIES)
    put16(boot, 19, 0)  # 16-bit sector count unused: value would overflow
    boot[21] = 0xF8  # fixed disk
    put16(boot, 22, FAT_SECTORS)
    put16(boot, 24, 32)  # sectors per track (geometry only)
    put16(boot, 26, 64)  # heads
    put32(boot, 28, PART_START_LBA)  # hidden sectors
    put32(boot, 32, PART_SECTORS)  # 32-bit sector count
    boot[36] = 0x80
    boot[37] = 0
    boot[38] = 0x29
    put32(boot, 39, VOLUME_ID)
    boot[43:54] = VOLUME_LABEL
    boot[54:62] = b"FAT16   "
    boot[510] = 0x55
    boot[511] = 0xAA
    image[part : part + SECTOR] = boot

    fat_offset = part + RESERVED_SECTORS * SECTOR
    for copy in range(NUM_FATS):
        start = fat_offset + copy * FAT_SECTORS * SECTOR
        image[start : start + len(fat_bytes)] = fat_bytes

    root_offset = part + (RESERVED_SECTORS + NUM_FATS * FAT_SECTORS) * SECTOR
    image[root_offset : root_offset + len(root_payload)] = root_payload

    data_offset = part + DATA_START_SECTOR * SECTOR
    image[data_offset : data_offset + len(data)] = data

    return bytes(image)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", required=True)
    parser.add_argument("--kernel", required=True, help="kernel ELF built by cargo")
    parser.add_argument("--limine", required=True, help="Limine BOOTX64.EFI")
    parser.add_argument("--config", required=True, help="limine.conf")
    args = parser.parse_args()

    if not 4085 <= CLUSTER_COUNT <= 65524:
        print(f"error: FAT16 cluster count {CLUSTER_COUNT} is out of range", file=sys.stderr)
        return 2
    if FAT_SECTORS * SECTOR < (CLUSTER_COUNT + 2) * 2:
        print("error: FAT is too small for the cluster count", file=sys.stderr)
        return 2

    with open(args.kernel, "rb") as handle:
        kernel = handle.read()
    with open(args.limine, "rb") as handle:
        limine = handle.read()
    with open(args.config, "rb") as handle:
        config = handle.read()

    if kernel[:4] != b"\x7fELF":
        print(f"error: {args.kernel} is not an ELF file", file=sys.stderr)
        return 2

    root = Node("", True)
    efi = Node("EFI", True)
    boot = Node("BOOT", True)
    forge = Node("FORGE", True)
    boot.children = [
        Node("BOOTX64.EFI", False, limine),
        Node("limine.conf", False, config),
    ]
    efi.children = [boot]
    forge.children = [Node("KERNEL.ELF", False, kernel)]
    root.children = [efi, forge]
    root.assign_names()

    image = build_image(root)
    with open(args.output, "wb") as handle:
        handle.write(image)

    # Sidecar manifest for scripts/resources.py: the bytes actually used by the
    # files stored on the FAT16 EFI System Partition. A failure to write the
    # manifest is reported but does not fail the image build; the report simply
    # shows unknown values.
    manifest_path = args.output + ".manifest"
    esp_files_bytes = len(limine) + len(config) + len(kernel)
    manifest = [
        f"image-bytes={len(image)}",
        f"esp-files-bytes={esp_files_bytes}",
        f"esp-bootx64-efi-bytes={len(limine)}",
        f"esp-limine-conf-bytes={len(config)}",
        f"esp-kernel-elf-bytes={len(kernel)}",
    ]
    try:
        with open(manifest_path, "w", encoding="utf-8") as handle:
            handle.write("\n".join(manifest) + "\n")
    except OSError as error:
        print(f"warning: could not write {manifest_path}: {error}", file=sys.stderr)

    print(
        f"wrote {args.output}: {len(image)} bytes, FAT16 {CLUSTER_COUNT} clusters, "
        f"partition LBA {PART_START_LBA}+{PART_SECTORS}"
    )
    print(f"  /EFI/BOOT/BOOTX64.EFI   {len(limine)} bytes")
    print(f"  /EFI/BOOT/limine.conf   {len(config)} bytes")
    print(f"  /FORGE/KERNEL.ELF       {len(kernel)} bytes")
    print(f"  files on ESP            {esp_files_bytes} bytes")
    return 0


if __name__ == "__main__":
    sys.exit(main())

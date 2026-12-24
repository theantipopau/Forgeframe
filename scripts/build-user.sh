#!/usr/bin/env bash
# Build the static, non-PIE ELF64 user programs (hello, user, m2c, m3a, the
# M3B built-in shell, the M3C block gate and the M3D VFS/FAT32 gate), the
# malformed-ELF fixture pack, the M3A FFRAMFS1 image plus its malformed test
# pack, and the M3D FAT32 malformed/positive fixture pack. The kernel embeds
# these build/user/ artifacts per gate feature.
set -euo pipefail

ROOT="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

mkdir -p build/user build/generated
STAGE_ROOT="${FORGEFRAME_RUN_DIR:-$ROOT/build/user}"
mkdir -p "$STAGE_ROOT"
if [[ ! -f build/generated/console_font.bin ]]; then
    python scripts/font_asset.py \
        --out build/generated/console_font.bin \
        --manifest build/generated/console_font.txt
fi
<<<<<<< HEAD
rm -f build/user/hello.elf build/user/user.elf build/user/m2c.elf build/user/m3a.elf build/user/m3b.elf build/user/m3c.elf build/user/m3d.elf build/user/m3e.elf build/user/m3e-args.elf build/user/m3e-read.elf build/user/compositor.elf build/user/demo.elf build/user/m4a-probe.elf build/user/m4a-ro-receiver.elf build/user/m4b-probe.elf build/user/toolkit-demo.elf build/user/shell.elf build/user/m4c-files.elf build/user/m4c-test-client.elf build/user/m4e-cap-probe.elf build/user/m4f-probe.elf build/user/m4v-pace.elf build/user/m4v-anon.elf build/user/terminal.elf build/user/m4h-silent.elf build/user/m4l2-hung.elf build/user/m4j-clip-probe.elf build/user/m4k-settings-probe.elf build/user/editor.elf build/user/settings.elf build/user/m5a.elf build/user/m5a-cat.elf build/user/m5a-bigout.elf build/user/m5a-crashout.elf build/user/m5a-killprobe.elf build/user/m5b-busy.elf build/user/m5c.elf build/user/m5c-child.elf build/user/m5c-busy.elf build/user/m5p.elf build/user/m5p-child.elf build/user/m5p-compositor.elf build/user/ping.elf build/user/ipconfig.elf build/user/nslookup.elf build/user/hostname.elf build/user/m5b2.elf build/user/malformed.pack build/user/ramfs.img build/user/ramfs_bad.pack build/user/ramfs_bad_manifest.txt build/user/fat32_bad.pack build/user/fat32_bad_manifest.txt
=======
if [[ ! -f build/generated/ui_font.fffont ]]; then
    python scripts/ui_font_asset.py \
        --out build/generated/ui_font.fffont \
        --manifest build/generated/ui_font.txt \
        --fixtures-dir fonts/ui/fixtures \
        --specimen fonts/ui/specimen.png
fi
rm -f build/user/hello.elf build/user/user.elf build/user/m2c.elf build/user/m3a.elf build/user/m3b.elf build/user/m3c.elf build/user/m3d.elf build/user/m3e.elf build/user/m3e-args.elf build/user/m3e-read.elf build/user/compositor.elf build/user/demo.elf build/user/m4a-probe.elf build/user/m4b-probe.elf build/user/toolkit-demo.elf build/user/shell.elf build/user/m4c-files.elf build/user/m4c-test-client.elf build/user/m4e-cap-probe.elf build/user/m4f-probe.elf build/user/m4v-pace.elf build/user/m4v-anon.elf build/user/terminal.elf build/user/m4h-silent.elf build/user/m4l2-hung.elf build/user/m4j-clip-probe.elf build/user/m4k-settings-probe.elf build/user/editor.elf build/user/settings.elf build/user/m5a.elf build/user/m5a-cat.elf build/user/m5a-bigout.elf build/user/m5a-crashout.elf build/user/m5a-killprobe.elf build/user/m5b-busy.elf build/user/m5c.elf build/user/m5c-child.elf build/user/m5c-busy.elf build/user/m5p.elf build/user/m5p-child.elf build/user/m5p-compositor.elf build/user/ping.elf build/user/ipconfig.elf build/user/nslookup.elf build/user/hostname.elf build/user/m5b2.elf build/user/malformed.pack build/user/ramfs.img build/user/ramfs_bad.pack build/user/ramfs_bad_manifest.txt build/user/fat32_bad.pack build/user/fat32_bad_manifest.txt
>>>>>>> 03952c4 (M4V-1 Part B: FFFONT2 UI font, loader, fallback and Files sheet)
(
    cd user
    CARGO_TARGET_DIR=../build/user-target \
        cargo build --release --target x86_64-unknown-none --bins
)
cp build/user-target/x86_64-unknown-none/release/forgeframe-hello build/user/hello.elf
cp build/user-target/x86_64-unknown-none/release/forgeframe-user build/user/user.elf
cp build/user-target/x86_64-unknown-none/release/forgeframe-m2c build/user/m2c.elf
cp build/user-target/x86_64-unknown-none/release/forgeframe-m3a build/user/m3a.elf
cp build/user-target/x86_64-unknown-none/release/forgeframe-m3b build/user/m3b.elf
cp build/user-target/x86_64-unknown-none/release/forgeframe-m3c build/user/m3c.elf
cp build/user-target/x86_64-unknown-none/release/forgeframe-m3d build/user/m3d.elf
cp build/user-target/x86_64-unknown-none/release/forgeframe-m3e build/user/m3e.elf
cp build/user-target/x86_64-unknown-none/release/forgeframe-nvme build/user/nvme.elf
cp build/user-target/x86_64-unknown-none/release/forgeframe-ahci build/user/ahci.elf
cp build/user-target/x86_64-unknown-none/release/forgeframe-m3e-args build/user/m3e-args.elf
cp build/user-target/x86_64-unknown-none/release/forgeframe-m3e-read build/user/m3e-read.elf
(
    cd user
    CARGO_TARGET_DIR=../build/user-target \
        cargo build --profile compositor --target x86_64-unknown-none --bin forgeframe-compositor
)
cp build/user-target/x86_64-unknown-none/compositor/forgeframe-compositor build/user/compositor.elf
cp build/user-target/x86_64-unknown-none/release/forgeframe-demo build/user/demo.elf
cp build/user-target/x86_64-unknown-none/release/forgeframe-m4a-probe build/user/m4a-probe.elf
cp build/user-target/x86_64-unknown-none/release/forgeframe-m4a-ro-receiver build/user/m4a-ro-receiver.elf
cp build/user-target/x86_64-unknown-none/release/forgeframe-m4b-probe build/user/m4b-probe.elf
cp build/user-target/x86_64-unknown-none/release/forgeframe-toolkit-demo build/user/toolkit-demo.elf
cp build/user-target/x86_64-unknown-none/release/forgeframe-shell build/user/shell.elf

cp build/user-target/x86_64-unknown-none/release/forgeframe-m4c-test-client build/user/m4c-test-client.elf
cp build/user-target/x86_64-unknown-none/release/forgeframe-m4e-cap-probe build/user/m4e-cap-probe.elf
cp build/user-target/x86_64-unknown-none/release/forgeframe-m4f-probe build/user/m4f-probe.elf
cp build/user-target/x86_64-unknown-none/release/forgeframe-m4f-stress build/user/m4f-stress.elf
cp build/user-target/x86_64-unknown-none/release/forgeframe-m4v-pace build/user/m4v-pace.elf
cp build/user-target/x86_64-unknown-none/release/forgeframe-m4v-anon build/user/m4v-anon.elf
cp build/user-target/x86_64-unknown-none/release/forgeframe-m6-probe build/user/m6-probe.elf
cp build/user-target/x86_64-unknown-none/release/forgeframe-terminal build/user/terminal.elf
cp build/user-target/x86_64-unknown-none/release/forgeframe-m4h-silent build/user/m4h-silent.elf
cp build/user-target/x86_64-unknown-none/release/forgeframe-m4l2-hung build/user/m4l2-hung.elf
cp build/user-target/x86_64-unknown-none/release/forgeframe-m5a build/user/m5a.elf
cp build/user-target/x86_64-unknown-none/release/forgeframe-m5a-cat build/user/m5a-cat.elf
cp build/user-target/x86_64-unknown-none/release/forgeframe-m5a-bigout build/user/m5a-bigout.elf
cp build/user-target/x86_64-unknown-none/release/forgeframe-m5a-crashout build/user/m5a-crashout.elf
cp build/user-target/x86_64-unknown-none/release/forgeframe-m5a-killprobe build/user/m5a-killprobe.elf
cp build/user-target/x86_64-unknown-none/release/forgeframe-m5b-busy build/user/m5b-busy.elf
cp build/user-target/x86_64-unknown-none/release/forgeframe-m5c build/user/m5c.elf
cp build/user-target/x86_64-unknown-none/release/forgeframe-m5c-child build/user/m5c-child.elf
cp build/user-target/x86_64-unknown-none/release/forgeframe-m5c-busy build/user/m5c-busy.elf
cp build/user-target/x86_64-unknown-none/release/forgeframe-m5p build/user/m5p.elf
cp build/user-target/x86_64-unknown-none/release/forgeframe-m5p-child build/user/m5p-child.elf
cp build/user-target/x86_64-unknown-none/release/forgeframe-m5p-compositor build/user/m5p-compositor.elf
cp build/user-target/x86_64-unknown-none/release/forgeframe-ping build/user/ping.elf
cp build/user-target/x86_64-unknown-none/release/forgeframe-ipconfig build/user/ipconfig.elf
cp build/user-target/x86_64-unknown-none/release/forgeframe-nslookup build/user/nslookup.elf
cp build/user-target/x86_64-unknown-none/release/forgeframe-hostname build/user/hostname.elf
cp build/user-target/x86_64-unknown-none/release/forgeframe-m5b2 build/user/m5b2.elf
cp build/user-target/x86_64-unknown-none/release/forgeframe-m4j-clip-probe build/user/m4j-clip-probe.elf
(
    cd user
    CARGO_TARGET_DIR=../build/user-target         cargo build --profile files --target x86_64-unknown-none --bin forgeframe-m4c-files
)
cp build/user-target/x86_64-unknown-none/files/forgeframe-m4c-files build/user/m4c-files.elf
(
    cd user
    CARGO_TARGET_DIR=../build/user-target \
        cargo build --profile editor --target x86_64-unknown-none --bin forgeframe-editor
)
cp build/user-target/x86_64-unknown-none/editor/forgeframe-editor build/user/editor.elf
(
    cd user
    CARGO_TARGET_DIR=../build/user-target \
        cargo build --profile settings --target x86_64-unknown-none --bin forgeframe-settings
)
cp build/user-target/x86_64-unknown-none/settings/forgeframe-settings build/user/settings.elf
(
    cd user
    CARGO_TARGET_DIR=../build/user-target \
        cargo build --profile settings --target x86_64-unknown-none --bin forgeframe-m4k-settings-probe
)
cp build/user-target/x86_64-unknown-none/settings/forgeframe-m4k-settings-probe build/user/m4k-settings-probe.elf
python scripts/ramfs_image.py \
    --source-dir user/ramfs \
    --out build/user/ramfs.img \
    --hash-out build/user/ramfs_hashes.txt \
    --bad-pack build/user/ramfs_bad.pack \
    --bad-manifest build/user/ramfs_bad_manifest.txt
rm -rf build/user/malformed
python scripts/m2b_fixtures.py \
    --base build/user/user.elf \
    --out-dir build/user/malformed \
    --pack build/user/malformed.pack
rm -rf "$STAGE_ROOT/m3e-disk"
python scripts/m3e_fixtures.py \
    --base build/user/user.elf \
    --args build/user/m3e-args.elf \
    --readfile build/user/m3e-read.elf \
    --out-dir "$STAGE_ROOT/m3e-disk"
python scripts/fat32_image.py \
    --bad-pack build/user/fat32_bad.pack \
    --bad-manifest build/user/fat32_bad_manifest.txt
rm -rf "$STAGE_ROOT/m4c-disk"
mkdir -p "$STAGE_ROOT/m4c-disk/bin"
cp build/user/m4c-files.elf "$STAGE_ROOT/m4c-disk/bin/files"
cp build/user/settings.elf "$STAGE_ROOT/m4c-disk/bin/settings"
rm -rf "$STAGE_ROOT/m4e-disk"
python scripts/m4e_fixtures.py \
    --files build/user/m4c-files.elf \
    --out-dir "$STAGE_ROOT/m4e-disk"
rm -rf "$STAGE_ROOT/m4i-disk"
python scripts/m4i_fixtures.py \
    --files build/user/m4c-files.elf \
    --editor build/user/editor.elf \
    --out-dir "$STAGE_ROOT/m4i-disk"
rm -rf "$STAGE_ROOT/m4j-disk"
python scripts/m4j_fixtures.py     --files build/user/m4c-files.elf     --editor build/user/editor.elf     --terminal build/user/terminal.elf     --helper build/user/m3e-args.elf     --probe build/user/m4j-clip-probe.elf     --settings build/user/settings.elf     --out-dir "$STAGE_ROOT/m4j-disk"
rm -rf "$STAGE_ROOT/desktop-disk"
python scripts/desktop_fixtures.py \
    --font build/generated/ui_font.fffont \
    --files build/user/m4c-files.elf \
    --terminal build/user/terminal.elf \
    --editor build/user/editor.elf \
    --silent build/user/m4h-silent.elf \
    --settings build/user/settings.elf \
    --out-dir "$STAGE_ROOT/desktop-disk"
mkdir -p "$STAGE_ROOT/desktop-disk/bin"
cp build/user/ping.elf "$STAGE_ROOT/desktop-disk/bin/ping"
cp build/user/ipconfig.elf "$STAGE_ROOT/desktop-disk/bin/ipconfig"
cp build/user/nslookup.elf "$STAGE_ROOT/desktop-disk/bin/nslookup"
cp build/user/hostname.elf "$STAGE_ROOT/desktop-disk/bin/hostname"
rm -rf "$STAGE_ROOT/m4k-disk"
python scripts/m4k_fixtures.py \
    --files build/user/m4c-files.elf \
    --terminal build/user/terminal.elf \
    --editor build/user/editor.elf \
    --settings build/user/settings.elf \
    --probe build/user/m4k-settings-probe.elf \
    --out-dir "$STAGE_ROOT/m4k-disk"
rm -rf "$STAGE_ROOT/m4l-disk"
python scripts/m4l_fixtures.py     --files build/user/m4c-files.elf     --out-dir "$STAGE_ROOT/m4l-disk"
rm -rf "$STAGE_ROOT/m4l2-disk"
python scripts/m4l2_fixtures.py \
    --files build/user/m4c-files.elf \
    --editor build/user/editor.elf \
    --terminal build/user/terminal.elf \
    --settings build/user/settings.elf \
    --hung build/user/m4l2-hung.elf \
    --out-dir "$STAGE_ROOT/m4l2-disk"
rm -rf "$STAGE_ROOT/m4l3-disk"
python scripts/m4l3_fixtures.py \
    --files build/user/m4c-files.elf \
    --editor build/user/editor.elf \
    --terminal build/user/terminal.elf \
    --settings build/user/settings.elf \
    --stdin build/user/m5a-cat.elf \
    --bigout build/user/m5a-bigout.elf \
    --crashout build/user/m5a-crashout.elf \
    --ping build/user/ping.elf \
    --ipconfig build/user/ipconfig.elf \
    --nslookup build/user/nslookup.elf \
    --hostname build/user/hostname.elf \
    --out-dir "$STAGE_ROOT/m4l3-disk"
rm -rf "$STAGE_ROOT/m5b2-disk"
mkdir -p "$STAGE_ROOT/m5b2-disk/bin"
cp build/user/ping.elf "$STAGE_ROOT/m5b2-disk/bin/ping"
cp build/user/ipconfig.elf "$STAGE_ROOT/m5b2-disk/bin/ipconfig"
cp build/user/nslookup.elf "$STAGE_ROOT/m5b2-disk/bin/nslookup"
cp build/user/hostname.elf "$STAGE_ROOT/m5b2-disk/bin/hostname"
cp build/user/m5b-busy.elf "$STAGE_ROOT/m5b2-disk/bin/busy"
rm -rf "$STAGE_ROOT/m5a-disk"
python scripts/m5a_fixtures.py \
    --out-dir "$STAGE_ROOT/m5a-disk" \
    --cat build/user/m5a-cat.elf \
    --bigout build/user/m5a-bigout.elf \
    --crashout build/user/m5a-crashout.elf \
    --killprobe build/user/m5a-killprobe.elf

rm -rf "$STAGE_ROOT/m5c-disk"
python scripts/m5c_fixtures.py \
    --out-dir "$STAGE_ROOT/m5c-disk" \
    --child build/user/m5c-child.elf \
    --busy build/user/m5c-busy.elf

rm -rf "$STAGE_ROOT/m5p-disk"
python scripts/m5p_fixtures.py \
    --out-dir "$STAGE_ROOT/m5p-disk" \
    --child build/user/m5p-child.elf

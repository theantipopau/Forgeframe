#!/usr/bin/env bash
# Build the versioned Forgeframe preview release artefacts.
#
#   scripts/make_release.sh            build the image, VDI/VMDK and run the gate
#   scripts/make_release.sh --no-check build only
#
# Outputs in build/release/:
#   forgeframe-<version>.img   raw GPT disk: FAT32 ESP + FAT32 data partition
#   forgeframe-<version>.vdi   VirtualBox disk
#   forgeframe-<version>.vmdk  VMware disk
#   SHA256SUMS                 SHA-256 checksums of the three files
set -euo pipefail

ROOT="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

RUN_CHECK=1
for arg in "$@"; do
    case "$arg" in
        --no-check) RUN_CHECK=0 ;;
        -h|--help)
            sed -n '2,10p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'
            exit 0
            ;;
        *)
            echo "usage: $0 [--no-check]" >&2
            exit 2
            ;;
    esac
done

VERSION="${FORGEFRAME_VERSION:-0.1.0}"
OUT_DIR="build/release"
NAME="forgeframe-${VERSION}"
QEMU_IMG="${QEMU_IMG:-tools/qemu/qemu-img.exe}"
if [[ ! -x "$QEMU_IMG" ]]; then
    if [[ -x tools/qemu/qemu-img ]]; then
        QEMU_IMG="tools/qemu/qemu-img"
    else
        echo "error: qemu-img not found (run scripts/fetch-deps.sh)" >&2
        exit 2
    fi
fi

echo "== release ${VERSION}: build the desktop image =="
./scripts/build.sh --desktop

echo "== release ${VERSION}: build the GPT image with FAT32 ESP and data partition =="
mkdir -p "$OUT_DIR"
rm -f "$OUT_DIR/${NAME}.img"
python scripts/release_image.py \
    --kernel kernel/target/x86_64-unknown-none/release/forgeframe-kernel \
    --limine tools/limine-binary/limine-binary/BOOTX64.EFI \
    --config boot/limine-desktop.conf \
    --user-dir build/user \
    --version "$VERSION" \
    --out "$OUT_DIR/${NAME}.img"

echo "== release ${VERSION}: convert VDI and VMDK =="
rm -f "$OUT_DIR/${NAME}.vdi" "$OUT_DIR/${NAME}.vmdk"
"$QEMU_IMG" convert -f raw -O vdi "$OUT_DIR/${NAME}.img" "$OUT_DIR/${NAME}.vdi"
"$QEMU_IMG" convert -f raw -O vmdk "$OUT_DIR/${NAME}.img" "$OUT_DIR/${NAME}.vmdk"

echo "== release ${VERSION}: SHA-256 checksums =="
(
    cd "$OUT_DIR"
    sha256sum "${NAME}.img" "${NAME}.vdi" "${NAME}.vmdk" > SHA256SUMS
)
cat "$OUT_DIR/SHA256SUMS"

if [[ $RUN_CHECK -eq 1 ]]; then
    echo ""
    echo "== release ${VERSION}: gate (QEMU NVMe, AHCI and virtio-blk boots; VDI round trip) =="
    python scripts/release_check.py \
        --image "$OUT_DIR/${NAME}.img" \
        --vdi "$OUT_DIR/${NAME}.vdi" \
        --vmdk "$OUT_DIR/${NAME}.vmdk"
fi

echo ""
echo "release ${VERSION} artefacts:"
ls -l "$OUT_DIR/${NAME}.img" "$OUT_DIR/${NAME}.vdi" "$OUT_DIR/${NAME}.vmdk" "$OUT_DIR/SHA256SUMS"

#!/usr/bin/env bash
# Fetch the pinned build dependencies into tools/ (which is gitignored).
#
# Nothing is installed system-wide. Limine and OVMF are unpacked from their
# release archives. QEMU is extracted from the publisher's installer with 7-Zip,
# so the installer never runs and the registry is not touched. Every download is
# checked against a hash recorded here. See docs/dependencies.md.
set -euo pipefail

ROOT="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

LIMINE_VERSION="12.11.3"
LIMINE_URL="https://github.com/Limine-Bootloader/Limine/releases/download/v${LIMINE_VERSION}/limine-binary.zip"
LIMINE_SHA256="e441f2c36038c3f59077f3ca0c4f1c67b90044353fad091d1ea2781f40d85cdd"

OVMF_RELEASE="edk2-stable202611-r1"
OVMF_URL="https://github.com/rust-osdev/ovmf-prebuilt/releases/download/${OVMF_RELEASE}/${OVMF_RELEASE}-bin.tar.xz"
OVMF_SHA256="b8d88df5e1e8c485b133e704bb8c2bf73b054fb721de6832e8f926319a923554"

QEMU_BUILD="20251224" # QEMU 10.2.0 for Windows x86_64
QEMU_FILE="qemu-w64-setup-${QEMU_BUILD}.exe"
QEMU_URL="https://qemu.weilnetz.de/w64/2025/${QEMU_FILE}"
QEMU_SHA512="f37d9ee8f498879b7ca92a9959d30ce7971f9894f584de574f2ac6f5ba925a7265e9d8556d0f56bc75e4e384fc7cac6baed78a89c2e42cdbef109724f01ec16c"

SEVENZIP="${SEVENZIP:-/c/Program Files/7-Zip/7z.exe}"
if [[ ! -x "$SEVENZIP" ]]; then
    echo "error: 7-Zip not found at $SEVENZIP" >&2
    echo "       set SEVENZIP to 7z.exe; it is needed to unpack QEMU and OVMF" >&2
    exit 2
fi

mkdir -p tools/downloads tools/limine-binary tools/ovmf

if [[ ! -f tools/limine-binary/limine-binary/BOOTX64.EFI ]]; then
    echo "== limine ${LIMINE_VERSION} =="
    curl -L --fail -o tools/downloads/limine-binary.zip "$LIMINE_URL"
    echo "${LIMINE_SHA256}  tools/downloads/limine-binary.zip" | sha256sum -c -
    unzip -o -q tools/downloads/limine-binary.zip -d tools/limine-binary
else
    echo "limine ${LIMINE_VERSION}: already present"
fi

if [[ ! -f tools/ovmf/code.fd || ! -f tools/ovmf/vars.fd ]]; then
    echo "== ovmf ${OVMF_RELEASE} =="
    curl -L --fail -o tools/downloads/ovmf.tar.xz "$OVMF_URL"
    echo "${OVMF_SHA256}  tools/downloads/ovmf.tar.xz" | sha256sum -c -
    rm -rf tools/downloads/ovmf-unpack
    mkdir -p tools/downloads/ovmf-unpack
    "$SEVENZIP" x -y -o"tools/downloads/ovmf-unpack" tools/downloads/ovmf.tar.xz >/dev/null
    "$SEVENZIP" x -y -o"tools/downloads/ovmf-unpack" tools/downloads/ovmf-unpack/ovmf.tar >/dev/null
    cp "tools/downloads/ovmf-unpack/${OVMF_RELEASE}-bin/x64/code.fd" tools/ovmf/code.fd
    cp "tools/downloads/ovmf-unpack/${OVMF_RELEASE}-bin/x64/vars.fd" tools/ovmf/vars.fd
else
    echo "ovmf ${OVMF_RELEASE}: already present"
fi

if [[ ! -f tools/qemu/qemu-system-x86_64.exe ]]; then
    echo "== qemu ${QEMU_BUILD} =="
    curl -L --fail -o "tools/downloads/${QEMU_FILE}" "$QEMU_URL"
    ACTUAL="$(sha512sum "tools/downloads/${QEMU_FILE}" | cut -d' ' -f1)"
    if [[ "$ACTUAL" != "$QEMU_SHA512" ]]; then
        echo "error: SHA-512 mismatch for ${QEMU_FILE}" >&2
        echo "  expected $QEMU_SHA512" >&2
        echo "  actual   $ACTUAL" >&2
        exit 1
    fi
    mkdir -p tools/qemu
    "$SEVENZIP" x -y -o"tools/qemu" "tools/downloads/${QEMU_FILE}" >/dev/null
else
    echo "qemu ${QEMU_BUILD}: already present"
fi

echo ""
echo "dependencies ready:"
echo "  limine:   tools/limine-binary/limine-binary/BOOTX64.EFI"
echo "  ovmf:     tools/ovmf/code.fd + tools/ovmf/vars.fd (${OVMF_RELEASE})"
"${QEMU:-tools/qemu/qemu-system-x86_64.exe}" --version | head -1

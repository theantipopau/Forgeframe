//! Milestone 6 gate: xHCI USB enumeration, HID input, hot-plug, fixtures and
//! tickless idle. The host harness (scripts/m6_test.py) drives QMP input.

use crate::arch::x86_64::qemu_test_exit;
use crate::kprintln;
use crate::usb;

pub fn run_gate() -> ! {
    let fixtures_ok = usb::run_fixtures();
    kprintln!(
        "FORGEFRAME: m6 gate fixture-pass={} kbd-drivers={} mouse-drivers={}",
        if fixtures_ok { "yes" } else { "no" },
        usb::driver_count(usb::descriptors::DRIVER_KEYBOARD),
        usb::driver_count(usb::descriptors::DRIVER_MOUSE)
    );
    kprintln!("FORGEFRAME: M6 STAGE stub");
    // SAFETY: qemu-test-exit feature only; QEMU isa-debug-exit is attached.
    unsafe { qemu_test_exit(crate::arch::x86_64::QEMU_M6_EXIT_CODE) }
}

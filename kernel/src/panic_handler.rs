//! Kernel panic handler.
//!
//! A panic is a hard stop in Milestone 0: there is no scheduler, no recoverable
//! fault path, and no other CPU to take over. The handler prints a marker the
//! smoke test looks for, then halts.

use core::panic::PanicInfo;

use crate::arch::x86_64::halt_forever;
use crate::kprintln;

#[panic_handler]
fn panic(info: &PanicInfo<'_>) -> ! {
    kprintln!("FORGEFRAME: PANIC");
    if let Some(location) = info.location() {
        kprintln!(
            "FORGEFRAME: panic location={}:{}:{}",
            location.file(),
            location.line(),
            location.column()
        );
    }
    kprintln!("FORGEFRAME: panic message={}", info.message());
    halt_forever()
}

/* Forgeframe OS kernel link script (Limine executable format, ELF64).
 *
 * The kernel is linked in the higher half at -2 GiB. Limine loads every
 * PT_LOAD segment and applies a slide if the image is relocatable; the
 * build keeps the image static (no PIE), so the addresses here are final.
 *
 * The .limine_requests area must be writable: Limine stores a pointer to
 * each response structure inside the request structure at load time.
 */

OUTPUT_FORMAT(elf64-x86-64)
ENTRY(_start)

PHDRS
{
    requests PT_LOAD FLAGS(6); /* RW: bootloader writes response pointers here */
    text     PT_LOAD FLAGS(5); /* RX */
    rodata   PT_LOAD FLAGS(4); /* R  */
    data     PT_LOAD FLAGS(6); /* RW */
}

SECTIONS
{
    . = 0xffffffff80000000;
    __kernel_start = .;

    .limine_requests : ALIGN(8)
    {
        KEEP(*(.limine_requests_start))
        KEEP(*(.limine_requests))
        KEEP(*(.limine_requests_end))
    } :requests

    . = ALIGN(4096);
    .text :
    {
        KEEP(*(.text._start))
        *(.text .text.*)
    } :text

    . = ALIGN(4096);
    .rodata :
    {
        *(.rodata .rodata.*)
    } :rodata

    . = ALIGN(4096);
    .data :
    {
        *(.data .data.*)
    } :data

    .bss (NOLOAD) :
    {
        __bss_start = .;
        *(.bss .bss.*)
        *(COMMON)
        __bss_end = .;
    } :data

    . = ALIGN(4096);
    __kernel_end = .;

    /DISCARD/ :
    {
        *(.eh_frame .eh_frame_hdr)
        *(.note .note.*)
        *(.comment)
        *(.llvm_addrsig)
    }
}

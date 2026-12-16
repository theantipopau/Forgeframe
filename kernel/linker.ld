/* Forgeframe OS kernel link script (Limine executable format, ELF64).
 *
 * The kernel is linked in the higher half at -2 GiB. Limine loads every
 * PT_LOAD segment and applies a slide if the image is relocatable; the
 * build keeps the image static (no PIE), so the addresses here are final.
 *
 * .limine_requests must be writable: Limine stores a pointer to each response
 * structure inside the request structure at load time.
 *
 * Every section boundary that M1C maps is page aligned. That lets the kernel
 * map .text, .rodata, .data and .bss page by page without two sections sharing
 * a page with different permissions. The IST guard page is a linker-reserved
 * hole: no input section is placed there.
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
    __text_start = .;
    .text :
    {
        KEEP(*(.text._start))
        *(.text .text.*)
    } :text
    . = ALIGN(4096);
    __text_end = .;

    __rodata_start = .;
    .rodata :
    {
        *(.rodata .rodata.*)
    } :rodata
    . = ALIGN(4096);
    __rodata_end = .;

    __data_start = .;
    .data :
    {
        *(.data .data.*)
    } :data
    . = ALIGN(4096);
    __data_end = .;

    .bss (NOLOAD) :
    {
        __bss_start = .;
        *(.bss .bss.*)
        *(COMMON)

        /* IST guards: one page below each IST stack that no object may use.
         * M1C leaves both unmapped. Each stack is page aligned and exactly
         * 16 KiB, in its own input section, so no other object shares its
         * pages. IST1 is the double-fault stack; IST2 is the NMI stack. */
        . = ALIGN(4096);
        __ist_guard_start = .;
        . += 4096;
        __ist_stack_start = .;
        KEEP(*(.ist_stack))
        . = ALIGN(4096);
        __ist_stack_end = .;

        . = ALIGN(4096);
        __nmi_guard_start = .;
        . += 4096;
        __nmi_stack_start = .;
        KEEP(*(.nmi_stack))
        . = ALIGN(4096);
        __nmi_stack_end = .;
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

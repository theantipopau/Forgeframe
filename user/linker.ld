/* Forgeframe Milestone 2A user program link script.
 *
 * Fixed lower-half address 0x400000. The program is pure code and read-only
 * data; the kernel maps one RX user code region and one RW NX user stack page
 * and maps nothing else. There is no writable data or bss in the user image.
 */

OUTPUT_FORMAT(elf64-x86-64)
ENTRY(_start)

PHDRS
{
    text PT_LOAD FLAGS(5);   /* RX */
    rodata PT_LOAD FLAGS(4); /* R  */
}

SECTIONS
{
    . = 0x400000;
    __user_start = .;

    .text : ALIGN(16)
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
    __user_end = .;

    /DISCARD/ :
    {
        *(.eh_frame .eh_frame_hdr)
        *(.note .note.*)
        *(.comment)
        *(.llvm_addrsig)
        *(.data .data.*)
        *(.bss .bss.*)
        *(.got .got.*)
    }
}

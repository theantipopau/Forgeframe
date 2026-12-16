/* Forgeframe Milestone 2B user program link script.
 *
 * Static, non-PIE ELF64 ET_EXEC at the fixed lower-half address 0x400000.
 * Three page-aligned PT_LOAD segments give the loader one RX segment, one
 * read-only segment and one RW data segment (which also holds .bss).
 */

OUTPUT_FORMAT(elf64-x86-64)
ENTRY(_start)

PHDRS
{
    text   PT_LOAD FLAGS(5); /* R X */
    rodata PT_LOAD FLAGS(4); /* R   */
    data   PT_LOAD FLAGS(6); /* R W */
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
        *(.data.rel.ro .data.rel.ro.*)
    } :rodata

    /* Compiler-builtin helpers (memcpy/memset/memcmp) are called through GOT
     * slots in the precompiled compiler-builtins crate. Keep .got in the
     * read-only PT_LOAD segment so those calls resolve; discarding it made
     * them load a function pointer from address 0. */
    .got :
    {
        *(.got .got.*)
    } :rodata

    . = ALIGN(4096);
    __rw_start = .;
    .data :
    {
        *(.data .data.*)
    } :data

    .bss (NOLOAD) :
    {
        *(.bss .bss.*)
        *(COMMON)
    } :data
    __rw_end = .;

    /DISCARD/ :
    {
        *(.eh_frame .eh_frame_hdr)
        *(.note .note.*)
        *(.comment)
        *(.llvm_addrsig)
    }
}

/* SPDX-License-Identifier: GPL-2.0-only */

ENTRY(_boot);

MEMORY
{
    FLASH_BOOT (rx) : ORIGIN = 0x00000000, LENGTH = 0x00038000
    DRAM (rwx)      : ORIGIN = 0x40110000, LENGTH = 0x000F0000
}

SECTIONS
{
    .text :
    {
        _stext = .;
        KEEP(*(.text.boot));
        *(.text .text.*);
        . = ALIGN(8);
    } > FLASH_BOOT

    .rodata :
    {
        . = ALIGN(8);
        *(.rodata .rodata.*);
        . = ALIGN(8);
    } > FLASH_BOOT

    _sidata = LOADADDR(.data);

    .data :
    {
        . = ALIGN(8);
        _sdata = .;
        *(.data .data.*);
        . = ALIGN(8);
        _edata = .;
    } > DRAM AT > FLASH_BOOT

    _bt0_flash_end = _sidata + (_edata - _sdata);

    .bss (NOLOAD) :
    {
        . = ALIGN(16);
        _sbss = .;
        *(.sbss .sbss.*)
        *(.bss .bss.*)
        *(COMMON)
        . = ALIGN(16);
        _ebss = .;
    } > DRAM

    .stack (NOLOAD) :
    {
        . = ALIGN(16);
        _estack = .;
        . += 128 * 1024;
        . = ALIGN(16);
        _stack = .;
    } > DRAM

    .stack_sizes (INFO) :
    {
        KEEP(*(.stack_sizes));
    }

    /DISCARD/ :
    {
        *(.comment)
        *(.gnu*)
        *(.note*)
        *(.eh_frame*)
    }
}

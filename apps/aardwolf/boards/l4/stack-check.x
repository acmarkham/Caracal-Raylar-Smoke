/* CPU stack in physical SRAM2; every SD/audio DMA buffer stays in SRAM1. */
MEMORY { STACKRAM (rwx) : ORIGIN = 0x10000000, LENGTH = 32K }
_stack_start = ORIGIN(STACKRAM) + LENGTH(STACKRAM);
_stack_end = ORIGIN(STACKRAM);
ASSERT(__euninit <= 0x20018000, "Aardwolf L4 exceeds 96 KiB SRAM1");
ASSERT(_stack_start == 0x10008000 && _stack_end == 0x10000000, "L4 stack must use SRAM2");
/* The final two independent erase pages contain the configuration journal. */
ASSERT(ADDR(.text) + SIZEOF(.text) <= 0x080FF000, "L4 code overlaps configuration flash");
ASSERT(ADDR(.rodata) + SIZEOF(.rodata) <= 0x080FF000, "L4 constants overlap configuration flash");
ASSERT(LOADADDR(.data) + SIZEOF(.data) <= 0x080FF000, "L4 data image overlaps configuration flash");

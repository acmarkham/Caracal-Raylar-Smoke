/* Match the L4 recording port: CPU stack in SRAM2, DMA/static data in SRAM1. */
MEMORY { STACKRAM (rwx) : ORIGIN = 0x10000000, LENGTH = 32K }
_stack_start = ORIGIN(STACKRAM) + LENGTH(STACKRAM);
_stack_end = ORIGIN(STACKRAM);
ASSERT(__euninit <= 0x20018000, "GNSS RF test exceeds 96 KiB SRAM1");

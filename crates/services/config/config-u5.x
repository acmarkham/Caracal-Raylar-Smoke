/* Keep the final two STM32U595 erase pages out of every loadable image. */
/* Use deferred section addresses: Cargo supplies this before link.x defines
   MEMORY. Geometry is additionally checked by U5Flash::new. */
ASSERT(ADDR(.vector_table) == 0x08000000 || ADDR(.vector_table) == 0x0C000000, "Unexpected U5 flash alias");
ASSERT(ADDR(.text) + SIZEOF(.text) <= ADDR(.vector_table) + 0x3FC000, "Code overlaps configuration flash");
ASSERT(ADDR(.rodata) + SIZEOF(.rodata) <= ADDR(.vector_table) + 0x3FC000, "Constants overlap configuration flash");
ASSERT(LOADADDR(.data) + SIZEOF(.data) <= ADDR(.vector_table) + 0x3FC000, "Data image overlaps configuration flash");
ASSERT(ADDR(.gnu.sgstubs) + SIZEOF(.gnu.sgstubs) <= ADDR(.vector_table) + 0x3FC000, "Secure gateway overlaps configuration flash");

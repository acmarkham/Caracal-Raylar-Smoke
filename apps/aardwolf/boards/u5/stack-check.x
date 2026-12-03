/* Constructing the common application's startup futures needs stack space
   in addition to the statically allocated task pools and PCM ring. */
ASSERT(_stack_start - (ADDR(.uninit) + SIZEOF(.uninit)) >= 512K, "U5 startup requires 512 KiB stack headroom");

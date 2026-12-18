# Embassy STM32 0.6.0 local patch

Copied from the crates.io 0.6.0 release; upstream revision is retained in
`.cargo_vcs_info.json`. The upstream crate is licensed MIT OR Apache-2.0.

Only the Cargo feature lists and `src/sdmmc/sd.rs` differ from the release:

- Feature `sdmmc-timed-write-wait` enables timed post-write CMD13 polling,
  allowing ordinary executor sleep during SD programming. Checks are spaced
  by 500 us with a 1 s programming timeout. Aardwolf L4 alone opts in. Compile-time
  selection avoids storing runtime policy in nested filesystem futures on this
  RAM-limited target. Other builds preserve upstream polling.
- Both single-sector CMD24 and multiblock CMD25/CMD12 use the same wait policy.
  It is inline in the existing write state machines to avoid another nested
  async future on L4.
  CRC, DMA, command errors and the enclosing RCC wake guard are preserved.

Card idle-clock saving is enabled by the Caracal Evo adapter after acquisition,
not globally in the HAL. Other boards retain their existing configuration.

# Configuration service validation — 2026-12-01

The portable service and U5 startup integration implement the
[configuration ADR](../../SpecAndDesign/ADR/services/config/service%20config.md).

Host validation:

```powershell
rtk cargo test -p raylar-audio-recorder-service -p raylar-audio-service -p raylar-config-service -p aardwolf-common -p raylar-rpc-service --lib --target x86_64-pc-windows-msvc --offline
```

Result: **76 tests passed**. This includes bounded parsing and service validation,
SD/default/flash precedence, deterministic execution, rollback, flash corruption,
all 65 erase/program interruption boundaries and the optimized FIR's bit-exact
comparison against direct convolution.

The attached STM32U595 passed the real SD/shared-RPC/internal-flash test:

```powershell
rtk proxy powershell -ExecutionPolicy Bypass -File scripts/test_config.ps1 -Probe 0483:374b:0667FF505277504867014435
```

Test ID `1796154919` completed both boots. [First boot](u5-boot-1.txt) checks
declarative and explicit setters, partial overrides against compiled defaults,
rejected configuration fallback and unchanged-write detection. [Second boot](u5-boot-2.txt)
restores the committed sentinel before SD initialization, then restores the original
effective configuration from the test's saved snapshot. The user's `/config.caracal`
was not modified. Uniquely named `cfgtest-*` files remain on the SD as evidence.

Both U5 and L4 release images compile. Configuration boot/media integration is
currently enabled on U5; L4 uses the portable service/policy but retains its existing
startup composition.

The complete U5 application was also exercised with its saved 16 kHz, six-channel
FLAC configuration, laboratory time and external-power bench policy. It completed
two one-minute file rotations with **zero capture errors, missing capture frames
and dropped scalar samples**. Initial filter blocks took 26.59–26.61 ms against a
50 ms deadline. [Application trace](u5-application.txt). Tested laboratory ELF SHA-256:
`c6b4de5af475a80aff2f6a5bee446809c0ff1bd72b776662809653f577f3c6e2`.

U5 admission keeps mono's seven rates, four-channel 2/4/8/16 kHz and six-channel
8/16 kHz within output/storage and FIR-work limits. This is a conservative
resource policy; the live continuous-recording qualification above covers the
default six-channel 16 kHz mode.

The board was finally flashed with the normal GPS build (no laboratory-time or
external-power override). Its [20-second startup check](u5-normal-boot.txt) restored
the original effective configuration from flash, mounted the SD card, and started
capture without configuration errors. The normal build remains on the board.

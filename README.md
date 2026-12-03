# Caracal-Raylar-Smoke
Smoke tests for Caracal Raylar boards using Rust Embassy

The single [Aardwolf application](apps/aardwolf/README.md) supports U5 Raylar
and L4 Evo. Build both board images with `rtk proxy python scripts/build_aardwolf.py`
or `rtk proxy powershell -File scripts/firmware.ps1 aardwolf -BuildOnly`.

## Design policies

Shared defaults live in [SpecAndDesign/Policy](SpecAndDesign/Policy/policy_hierarchy.md).
Read the relevant YAML policies when writing an ADR or implementing a service,
driver test, integration test, or application. Use explicit ADR overrides for
target exceptions; do not repeat common startup, GPS indication, error, or
storage rules. The hierarchy is repository default, one optional scoped policy,
then the target ADR.

## Automated firmware loop

Use `scripts/firmware.ps1` to build one firmware package, flash it with
probe-rs, and capture its defmt/RTT output without leaving an unbounded process
running:

```powershell
powershell -ExecutionPolicy Bypass -File scripts/firmware.ps1 `
    -Package unit-smoke-01-helloworld `
    -MonitorSeconds 10
```

The script embeds the package version, source Git identity, UTC build time,
build profile, and board revision from `firmware-metadata.json`. Firmware that
uses the versioning service writes these values to its syslog. A matching JSON
record and a separate archive containing the exact `.elf`, flashable `.bin`,
dependency lockfile and build provenance are created under `firmware-builds/`.
Commit the record and archive for each distributed or field-test image. Earlier
images remain available without rebuilding; see the [firmware archive and USB
DFU instructions](firmware-builds/README.md).

Use `-BuildOnly` when an image should be built and recorded without flashing.
The rust-analyzer **Run** action above a `main` function uses the same metadata
injection automatically, and its Cargo probe runner writes the same build record
and captures target output under `.probe-rs-logs/`.

The command verifies the flash, prints target output, and saves every session
under `.probe-rs-logs/`. The most recent target output is also copied to
`.probe-rs-logs/latest.log` so it can be inspected after the run.

To turn firmware output into an automated pass condition, provide a regular
expression with `-Until`. The command stops successfully as soon as it sees the
expression and exits with code 4 if the timeout expires first:

```powershell
powershell -ExecutionPolicy Bypass -File scripts/firmware.ps1 `
    -Package integration-test-002-monoaudiolog `
    -MonitorSeconds 60 `
    -Until "recording started|TEST PASS"
```

Useful options:

- `-DefmtLog debug` changes the target log filter.
- `-Probe <VID:PID:SERIAL>` selects a probe. `PROBE_RS_PROBE` provides the same
  selection without changing the command.
- `-ConnectUnderReset` helps recover firmware that reconfigures the SWD pins or
  immediately enters a low-power mode.
- `-NoBuild` reflashes the existing artifact, and `-NoVerify` skips read-back
  verification when iteration speed matters more than certainty.
- `-MonitorSeconds 0` streams until probe-rs exits or Ctrl+C is pressed.
- `-CargoArgs <args>` and `-ProbeArgs <args>` pass advanced options through.

The normal `cargo run -p <package> --release` runner is also non-interactive,
verifies flashed firmware, and honors `PROBE_RS_PROBE`. Use the script above for
automation because it adds bounded monitoring and persistent output capture.

## SD-card diagnostics for GPT

`scripts/sd-inspect.ps1` flashes a dedicated read-only diagnostic firmware,
recursively inventories the exFAT card, captures bounded file snippets, and
renders the result as Markdown suitable for deep debugging:

```powershell
powershell -ExecutionPolicy Bypass -File scripts/sd-inspect.ps1
```

The report is printed to the terminal and saved at
`.probe-rs-logs/sd-card-report.md`. It contains file paths, sizes, directory
depths, and both escaped-ASCII and hexadecimal views of the first 256 bytes of
up to 16 files. Traversal is limited to 128 entries, 32 directories, and four
levels; truncation is explicitly reported. The block-device adapter rejects all
writes, so inspection cannot alter the card.

Use `-OutputPath <path>` to keep a named report, `-NoBuild` to reuse the current
diagnostic firmware, or the same `-Probe` and `-ConnectUnderReset` options as the
general firmware script. Because file contents are included, review the card's
sensitivity before sharing the generated report outside the debugging session.

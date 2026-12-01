# ADR: Dynamic Configuration Manager for Caracal Raylar

**Status:** Implemented (portable service and U5 application startup)  
**Date:** 2026-11-30  
**System:** Caracal Raylar Firmware  
**Depends on:** ADR — Static RPC Service for Caracal Raylar

## 1. Context

Caracal Raylar needs to support different operating configurations without requiring separate firmware builds.

The RPC Service ADR establishes a common mechanism for invoking operations exposed by firmware services such as Audio and Recording.

We now need a mechanism for defining which RPC commands should be executed when the device starts, and for remembering the last successfully applied configuration.

Users should be able to configure the device by placing a simple text file on its SD card, rather than recompiling or reflashing firmware.

The device must also retain its configuration when the SD card is absent or no configuration file is provided.

### Initial configurable properties

| Property | Supported values |
|---|---|
| Audio enabled | true / false |
| Sampling rate | 2, 4, 8, 16, 32, 48, 96 kHz (subject to board/resource validation) |
| Channel count | 1, 4 or 6 (hardware-dependent) |
| Recording format | WAV / FLAC |

Radio configuration is explicitly excluded from this iteration.

### Architectural motivation

The Configuration Manager should build on the RPC Service rather than directly modifying individual service properties.

This means configuration can be expressed as a collection of RPC operations.

For example:

```text
audio.set_enabled(true)
audio.set_sampling_rate(16000)
audio.set_channel_count(6)
recording.set_format("flac")
```

The Configuration Manager will be responsible for loading, validating, executing and persisting these operations.

The RPC Service remains responsible only for resolving and dispatching commands to their owning services.

## 2. Decision

We will introduce a **Configuration Manager Service** alongside the existing firmware services.

The Configuration Manager will:

1. Load configuration from the SD card or internal flash.
2. Translate configuration into a collection of RPC commands.
3. Validate the complete proposed configuration.
4. Apply the configuration through the RPC Service.
5. Persist successfully committed configuration in internal flash.

There will be three configuration sources:

1. **Firmware defaults:** The original default configuration compiled into the firmware image.
2. **SD card:** An optional user-provided `config.caracal` file containing JSON configuration.
3. **Internal flash:** A persistent representation of the last successfully committed configuration.

The key rule is that **firmware defaults are always the baseline when processing an SD-card configuration**.

An SD-card configuration replaces the persisted configuration as a whole, with any unspecified properties populated from the firmware defaults.

A previous flash configuration must never be used to fill in missing properties in a new SD-card configuration.

The same underlying RPC execution mechanism will be used regardless of configuration source.

If no valid SD-card configuration is available, the Configuration Manager will fall back to the last successfully committed configuration stored in internal flash.

If neither source provides a valid configuration, the device will use its compiled firmware defaults.

## 3. Service Architecture

### 3.1 Configuration Manager as an independent service

The Configuration Manager will be a first-class firmware service alongside the RPC, Audio, Recording and other services.

```text
          Caracal Raylar Firmware
+------------------------------------------+
|                                          |
|         Configuration Manager            |
|                                          |
|  +------------+  +-------------------+   |
|  | Firmware   |  | SD Card / Flash   |   |
|  | Defaults   |  | Configuration     |   |
|  +------------+  +-------------------+   |
|             \          /                 |
|              v        v                  |
|          Configuration Resolver          |
|                   |                      |
|                   v                      |
|          Configuration Validator         |
|                   |                      |
|                   v                      |
|            RPC Command Plan              |
|                   |                      |
+-------------------|----------------------+
                    |
                    v
               RPC Service
                    |
           +--------+---------+
           |                  |
           v                  v
      Audio Service     Recording Service
```

The diagram illustrates logical responsibilities, not necessarily separate tasks or threads.

The Configuration Manager will depend on the RPC Service for command execution.

It should not maintain a separate mechanism for invoking operations on individual device services.

### 3.2 Separation of responsibilities

| Service | Responsibility |
|---|---|
| Configuration Manager | Configuration sources, resolution, validation, transactions and persistence |
| RPC Service | Command lookup, argument handling, dispatch and results |
| Audio Service | Audio hardware and sampling behaviour |
| Recording Service | Recording and data-format behaviour |

The Configuration Manager decides which configuration should be applied and whether it should be persisted.

The RPC Service executes the requested operations.

Individual services remain responsible for the implementation and service-specific validation of their commands.

## 4. SD-Card Configuration

### 4.1 Configuration file format

Users will provide configuration through a file named:

`config.caracal`

The file will be located in the root directory of the SD card.

The initial format will be JSON.

The preferred representation is a declarative JSON object describing the desired properties of the device.

For example:

```json
{
  "schema_version": 1,
  "audio": {
    "enabled": true,
    "sampling_rate_hz": 16000,
    "channel_count": 6
  },
  "recording": {
    "format": "flac"
  }
}
```

The declarative interface provides a readable and stable configuration format without requiring users to know the exact signatures of the underlying RPC functions.

### 4.2 Mapping configuration to RPC

The Configuration Manager will translate declarative properties into RPC invocations.

| Configuration property | RPC command |
|---|---|
| `audio.enabled` | `audio.set_enabled(value)` |
| `audio.sampling_rate_hz` | `audio.set_sampling_rate(value)` |
| `audio.channel_count` | `audio.set_channel_count(value)` |
| `recording.format` | `recording.set_format(value)` |

This translation layer provides decoupling between the configuration schema and internal RPC names.

Mappings should ideally be declared close to their corresponding service interfaces, avoiding a large collection of hard-coded special cases within the Configuration Manager.

The resulting commands will be collected into a configuration command plan.

### 4.3 Explicit RPC commands

Although declarative JSON is preferred, the configuration file should also support explicit RPC invocations.

For example:

```json
{
  "schema_version": 1,
  "audio": {
    "sampling_rate_hz": 16000,
    "channel_count": 6
  },
  "recording": {
    "format": "flac"
  },
  "rpc_calls": [
    {
      "rpc": "audio.set_enabled(true)"
    }
  ]
}
```

The `rpc_calls` array contains quoted RPC expressions.

These expressions will be resolved against the static registry provided by the RPC Service.

Only a restricted expression grammar will be supported. This is not arbitrary code execution.

For the initial implementation, explicit calls must be registered configuration setters that can be safely validated, replayed and persisted.

Commands with arbitrary side effects will not be accepted as persistent configuration.

Explicit RPC calls participate in the same configuration transaction as declarative properties.

Conflicting assignments to the same property will be rejected.

## 5. Firmware Default Configuration

### 5.1 Source of defaults

The firmware image will define a complete, hardware-appropriate default configuration.

This represents the original operating configuration of the firmware, independent of any previously stored user configuration.

The defaults may be represented as a static configuration structure or as a set of default RPC command values.

They must be available without requiring access to either the SD card or writable flash configuration storage.

### 5.2 Behaviour of partial configurations

A configuration file is not required to define every available property.

**Any property omitted from an SD-card configuration will take its value from the compiled firmware defaults.**

Previously persisted configuration values will never be used when filling in omitted properties.

For example, suppose the compiled firmware defaults are:

```json
{
  "audio": {
    "enabled": true,
    "sampling_rate_hz": 8000,
    "channel_count": 1
  },
  "recording": {
    "format": "wav"
  }
}
```

And the device previously saved this configuration to flash:

```json
{
  "audio": {
    "enabled": true,
    "sampling_rate_hz": 16000,
    "channel_count": 6
  },
  "recording": {
    "format": "flac"
  }
}
```

Now the user places a new `config.caracal` file on the SD card:

```json
{
  "schema_version": 1,
  "audio": {
    "sampling_rate_hz": 32000
  }
}
```

The effective configuration will be:

```json
{
  "audio": {
    "enabled": true,
    "sampling_rate_hz": 32000,
    "channel_count": 1
  },
  "recording": {
    "format": "wav"
  }
}
```

*These example firmware defaults are illustrative and do not prescribe actual Raylar default values.*

The previous flash configuration has no influence on the resulting values.

This ensures that an SD-card configuration is deterministic and does not depend on the device's configuration history.

### 5.3 Firmware updates

Because firmware defaults are compiled into the image, they may change when the device firmware is updated.

When an SD-card file is present, omitted properties will take their values from the defaults in the currently running firmware image.

When no SD-card file is present, the device will attempt to restore the persisted configuration from flash, subject to compatibility validation.

This distinction is intentional.

## 6. Internal Flash Configuration

### 6.1 Persistent representation

The Configuration Manager will maintain a persistent copy of the last successfully committed configuration in internal non-volatile flash memory.

Rather than storing the original SD-card file verbatim, the device will store a canonical, **complete configuration snapshot**.

This representation must contain sufficient information to reconstruct the RPC commands needed to restore the device configuration.

Conceptually, it could represent:

```json
{
  "schema_version": 1,
  "commands": [
    {
      "method": "audio.set_enabled",
      "params": [true]
    },
    {
      "method": "audio.set_sampling_rate",
      "params": [16000]
    },
    {
      "method": "audio.set_channel_count",
      "params": [6]
    },
    {
      "method": "recording.set_format",
      "params": ["flac"]
    }
  ]
}
```

The actual flash representation may be binary or otherwise optimised for embedded storage.

The important requirement is that the persisted configuration is self-contained.

It must not depend on the continued availability of the original SD-card file, nor on previous configuration records.

### 6.2 Why store a complete configuration?

Storing a complete configuration snapshot provides several advantages:

- The original SD-card file does not need to remain available.
- A device can restore its configuration without requiring an SD card.
- Partial SD-card files are resolved against firmware defaults before persistence.
- Previously stored configuration cannot accidentally influence new SD-card configuration.
- Configuration can be reconstructed through the existing RPC Service.
- Saved configuration can be validated against firmware and hardware capabilities.

Only commands suitable for representing persistent configuration should appear in the stored command set.

Each persistent command should correspond to a defined configuration property and be safe to replay during startup.

### 6.3 Flash record metadata

The stored configuration should include:

- Configuration format version.
- Canonical configuration data.
- Configuration length.
- Integrity information, such as a CRC.
- A generation or sequence counter.
- A mechanism for identifying a successfully committed record.

Flash storage must be resilient to interrupted writes.

A suitable implementation would maintain two configuration slots, allowing a new record to be written and verified before the previous valid record is superseded.

Unnecessary flash writes should be avoided when the effective configuration has not changed.

## 7. Configuration Loading and Precedence

### 7.1 Source precedence

The Configuration Manager will follow this precedence:

| Priority | Source | Behaviour |
|---|---|---|
| 1 | SD-card `config.caracal` | Resolve against firmware defaults and apply |
| 2 | Internal flash | Restore last committed complete configuration |
| 3 | Firmware defaults | Use when neither source provides a valid configuration |

These are alternative configuration sources, not cumulative configuration layers.

In particular:

**SD-card configuration + Firmware defaults = Complete candidate configuration**

Not:

~~SD-card configuration + Previous flash configuration~~

Flash is a fallback source, not a baseline for partial SD-card overrides.

### 7.2 Startup behaviour

At startup, the Configuration Manager will establish the firmware defaults.

It will then check whether `config.caracal` exists on the SD card.

**If the SD-card file exists:**

1. Parse the JSON configuration.
2. Start with a complete copy of the firmware defaults.
3. Apply properties specified by the SD-card file to the candidate configuration.
4. Resolve explicit RPC commands.
5. Validate the complete candidate configuration.
6. Execute the configuration through the RPC Service.
7. Persist the complete resulting configuration to flash if it has changed.

**If the SD-card file does not exist:**

1. Attempt to load the last committed configuration from internal flash.
2. Validate the stored configuration.
3. Execute its RPC commands.
4. Fall back to firmware defaults if no valid stored configuration is available.

The overall flow is:

```text
                Device Startup
                      |
                      v
             Load Firmware Defaults
                      |
                      v
          Check SD for config.caracal
                      |
             +--------+--------+
             |                 |
           Present           Absent
             |                 |
             v                 v
         Parse JSON       Load Flash Config
             |                 |
             v                 v
       Apply overrides     Validate Flash
       to firmware         Configuration
       defaults                |
             |                 |
             v                 |
       Validate Candidate      |
             |                 |
             +--------+--------+
                      |
                      v
             Execute via RPC Service
                      |
                      v
            Persist if SD config
            changed and succeeded
                      |
                      v
                 Device Ready
```

Invalid configurations or execution failures will follow the recovery rules defined below.

### 7.3 Invalid SD-card configuration

If `config.caracal` exists but cannot be parsed, validated or successfully applied, the Configuration Manager will reject it.

The device will then attempt to restore the last valid persisted configuration from flash.

If the stored configuration is unavailable or invalid, the device will use the compiled firmware defaults.

The rejected SD-card configuration must never overwrite the stored configuration.

Errors should be reported through available diagnostics.

### 7.4 Missing SD card

The device must not require an SD card to restore its configuration.

If the SD card is absent or `config.caracal` is missing, the Configuration Manager will use the saved flash configuration.

If the flash configuration is invalid or unavailable, it will use the firmware defaults.

### 7.5 Repeated SD-card configuration

When `config.caracal` remains present across multiple boots, it will be evaluated on every startup.

Each evaluation will begin from the compiled firmware defaults.

If the resulting complete configuration matches the one already stored in flash, no flash write is necessary.

This ensures that SD-card configuration remains authoritative while avoiding unnecessary flash wear.

## 8. Transactional Configuration Application

### 8.1 Requirement

A configuration file may change multiple properties across several services.

For example, changing sampling rate, channel count and recording format may require coordinated changes to the Audio and Recording services.

These changes should be treated as a single configuration transaction.

**The device must not persist a partially applied configuration.**

### 8.2 Configuration transaction

The Configuration Manager will follow this sequence:

1. **Load:** Read the selected configuration source.
2. **Parse:** Validate its format and schema.
3. **Resolve:** Construct a complete configuration, using firmware defaults as the baseline for SD-card input.
4. **Stage:** Generate the corresponding RPC command plan without changing active device state.
5. **Validate:** Check arguments, hardware capabilities and cross-service constraints.
6. **Apply:** Invoke the commands through the RPC Service.
7. **Commit:** Persist the complete configuration to flash when applying a valid SD-card configuration.

If validation fails, no configuration changes will be applied.

If application fails, the Configuration Manager must restore the previous valid configuration or enter a defined safe recovery state.

If flash persistence fails, the new configuration must not be reported as successfully committed.

### 8.3 Configuration validation

Validation will include:

**Syntax and schema validation**

The input must conform to a supported configuration format and schema version.

**RPC validation**

Every command must exist in the static RPC registry and accept the supplied arguments.

**Hardware validation**

The configuration must be supported by the specific device hardware.

For example, a four-channel Raylar variant must reject a request for six channels.

**Cross-service validation**

Interactions between properties must also be checked.

For example, certain combinations of sampling rate, channel count and recording format may exceed available resources.

The Configuration Manager is responsible for coordinating complete-configuration validation, while individual services remain responsible for their own constraints.

### 8.4 Execution ordering

The order of configuration operations may matter.

For example, some audio parameters may need to be changed before the audio subsystem is enabled.

The Configuration Manager should therefore execute the resolved RPC commands in a deterministic, dependency-aware order.

The order must not depend solely on the order in which JSON properties happen to appear in the file.

For the initial implementation, configuration will be applied during startup before operational subsystems begin normal operation.

### 8.5 RPC and persistence boundaries

Individual RPC handlers must not independently write the device's persistent configuration to flash.

For example:

```text
audio.set_sampling_rate(16000)
```

requests a change to the Audio Service.

It does not decide whether that change should survive a reboot.

Only the Configuration Manager is responsible for committing persistent configuration.

This distinction allows the RPC Service to be reused later for temporary changes, scheduling and remote commands.

## 9. Configuration Lifecycle

The Configuration Manager will initially operate during device startup.

Its lifecycle will be:

1. Initialise the RPC Service and required service dependencies.
2. Establish the compiled firmware default configuration.
3. Check the SD card for `config.caracal`.
4. Resolve a valid SD-card configuration against firmware defaults, or select the saved flash configuration when necessary.
5. Construct and validate the complete candidate configuration.
6. Apply the configuration through RPC.
7. Persist the complete configuration if a new SD-card configuration was successfully applied.
8. Allow the device to enter normal operation.

The Configuration Manager should expose the result of configuration loading, including whether firmware defaults, flash or SD-card configuration was used.

Runtime reloading of `config.caracal` is not included in this initial implementation.

## 10. Future Extensions

### 10.1 Runtime configuration updates

A future implementation may allow configuration changes while the device is operating.

These updates should retain the same distinction between firmware defaults, complete persistent configuration and transient operating state.

The exact semantics of runtime partial updates will be defined separately.

### 10.2 Scheduled behaviour

A future Scheduler Service may use the RPC Service to apply temporary operating configurations.

These changes should not automatically update the baseline configuration stored in flash.

The distinction between transient RPC invocation and persistent configuration commits must therefore be preserved.

### 10.3 Remote configuration

A future Network Service may allow configuration to be supplied remotely.

Rather than implementing another persistence mechanism, remote configuration could submit configuration changes to the Configuration Manager.

The Configuration Manager would then apply its validation, transaction and persistence rules.

### 10.4 Radio configuration

Radio configuration may be added once its properties and constraints are defined.

It should use the existing RPC and Configuration Manager architecture.

No radio-specific configuration semantics are required for this ADR.

## 11. Consequences

### Benefits

**Deterministic configuration.** A given SD-card configuration produces the same resulting configuration for a given firmware version and hardware variant, regardless of previous user configuration.

**No configuration accumulation.** Properties omitted from successive SD-card files revert to firmware defaults rather than retaining old user settings.

**Persistent configuration.** Devices retain their last committed configuration when the SD card is removed.

**Single source of defaults.** Firmware defines its own complete baseline configuration.

**Reusable RPC infrastructure.** SD-card and flash configuration both use the same RPC invocation mechanism.

**Declarative configuration.** Users can configure the device without needing to know RPC implementation details.

**Transactional updates.** Complete configurations are validated and applied coherently.

**Separation of concerns.** The Configuration Manager owns configuration state and persistence; the RPC Service owns dispatch; individual services own behaviour.

### Costs and trade-offs

**Default changes across firmware versions.** An SD-card file with omitted properties may produce different effective configurations after a firmware update if the compiled defaults change.

**Complete flash snapshots.** The persisted representation must contain all relevant properties, not just user-specified overrides.

**Additional infrastructure.** Parsing, validation, persistence and transactional application require dedicated firmware functionality.

**Flash management.** Persistent configuration must account for corruption, power loss and write endurance.

**Configuration compatibility.** Saved configurations must remain interpretable across firmware updates or be migrated safely.

**Cross-service dependencies.** Some configuration changes require coordinated validation and execution.

## 12. Alternatives Considered

### Merge SD-card configuration with previous flash configuration

Rejected because it makes the resulting device configuration dependent on its configuration history.

A partial SD-card configuration should always resolve against the firmware defaults.

### Load configuration exclusively from SD card

Rejected because configuration would be lost whenever the SD card or configuration file was unavailable.

### Store raw configuration files in flash

Rejected as the preferred design because a complete canonical configuration provides more predictable restoration and validation.

### Store configuration independently of RPC

Rejected because it would introduce a separate mechanism for manipulating service state, bypassing the shared RPC interface.

### Allow RPC setters to persist independently

Rejected because it would make multi-service configuration transactions difficult and would couple persistent configuration to general-purpose RPC operations.

## 13. Initial Implementation Scope

The first implementation will include:

1. A Configuration Manager implemented as an independent firmware service.
2. A complete firmware default configuration.
3. Loading canonical configuration from internal flash.
4. Loading `config.caracal` JSON from the SD card.
5. Declarative JSON-to-RPC mappings.
6. Support for explicit quoted RPC expressions.
7. Resolving partial SD-card configurations exclusively against firmware defaults.
8. Construction of a canonical, complete RPC command plan.
9. Whole-configuration validation.
10. Transactional application through the RPC Service.
11. Persistent storage with integrity checks and power-loss recovery.
12. Recovery to previously committed configuration or firmware defaults.
13. Tests covering configuration precedence, partial overrides, validation, persistence and failures.

Runtime updates, scheduling, network configuration and radio-specific properties are outside the initial scope.

## 14. Implementation Decisions (2026-12-01)

The independent, heapless `raylar-config-service` implements resolution, bounded parsing,
RPC plans, transactions and persistence. The U5 common application's boot composition
loads `/config.caracal` before starting microphone and recording workers. Flash/default
restoration runs before SD initialization, including when the SD card is absent or unusable.
The portable service and policy compile for L4; L4 boot/media integration remains separate.

1. **Canonical representation:** A sorted, complete property/value snapshot is encoded
   as bounded binary data. Property names, scalar types and enum type identities are
   retained. Every current configuration property must be present when restoring flash.
2. **Flash layout:** U595's final two independently erased 8 KiB pages are reserved at
   `0x083FC000` and `0x083FE000` (nonsecure aliases). Each contains one 1024-byte record:
   version, payload length, 64-bit generation, CRC32 and complete snapshot. The final
   16-byte commit marker is programmed only after body readback verification. The old
   slot remains intact. Linker assertions protect the journal from firmware sections;
   mass erase still clears saved configuration. Identical snapshots incur no erase/write.
3. **RPC metadata and mappings:** Setters explicitly opt in using `Configuration`
   metadata beside their service-owned command tables. Metadata supplies the property
   path, dependency order, optional quiescent value and enum names. Other commands
   cannot enter a persistent configuration plan.
4. **Validation:** `Validator` receives the complete candidate without mutating service
   state. RPC signatures and service argument validators run first; the board policy
   then checks hardware and combined resource limits. Unknown fields, duplicate
   assignments (including identical repeats), unsupported values and trailing expressions
   are rejected. Limits are 4096 input bytes, 16 properties/calls and 256 decoded bytes
   per JSON string. These are fixed allocations, not a JSON DOM or scripting engine.
5. **Execution order:** Audio is first quiesced, then rate (10), channels (20), recording
   format (30) and final enabled state (100) are applied through the shared RPC registry.
   Service-owned startup controls hold validated requests until hardware workers are
   constructed. Application or persistence failure replays saved flash, then defaults;
   failed recovery quiesces audio and reports a terminal recovery error.
6. **Compatibility:** Record version 1 and all property/type/value identities must remain
   supported. Incompatible snapshots are rejected and defaults are applied; there is no
   implicit merge or version migration. Generation overflow is rejected without erasing.
7. **Diagnostics:** The boot report exposes selected source, complete snapshot, SD and
   flash errors, and commit/unchanged generation. U5 emits these through defmt/RTT,
   records the final outcome in the system log, and publishes startup state through
   an Embassy watch. Board rejection codes identify channels (1), output/fixed-rate
   limits (2), or FIR workload (3).

### U5 operating policy

Compiled defaults remain enabled, 16 kHz, six channels and FLAC. Mono accepts all seven
rates. Four-channel configurations accept 2/4/8/16 kHz; six-channel configurations
accept 8/16 kHz. Conservative limits are 96,000 output scalar samples/s and 144,000
FIR stage outputs/s across all channels. Lower output rates require more FIR stages,
so six-channel 2/4 kHz configurations exceed the filtering budget. Unsupported combinations fall
back as a complete transaction, even if audio was requested disabled. Four-channel
mode selects MIC1 through MIC4 from the synchronous array. Capture uses the Audio ADR's
quality profiles, including SINC5, reshape and software antialias filtering.

The existing paired spatial recording policy is retained: four/six-channel recordings
contain CRCL spatial data and a MIC1 reference whose container is selected by `format`.
Mono produces an ordinary WAV or FLAC file. Disabling audio suppresses microphone and
recorder startup while other application services continue. Storage admission uses the
selected rate/channel count. No runtime reload is implemented.

### Validation

Host tests cover precedence, default-only partial overrides, declarative/explicit RPC,
schema and capability rejection, deterministic ordering, apply/persistence rollback,
unrecoverable quiescence, every flash write interruption boundary, record corruption,
compatibility and unchanged-write detection. `scripts/test_config.ps1` runs the U5 test
with real SD fixtures, the shared RPC registry and real internal flash, then reconnects
after reset to verify restoration before SD initialization. It restores the original
effective configuration and leaves uniquely named `cfgtest-*` evidence files; it never
replaces the user's root `config.caracal`.

## 15. Decision Summary

Caracal Raylar will implement a **Configuration Manager Service** responsible for loading and applying device configuration through the existing RPC Service.

Configuration will be loaded from either an SD-card `config.caracal` file or a complete configuration snapshot stored in internal flash.

**Every SD-card configuration will be resolved against the defaults compiled into the currently running firmware image.** Previously stored flash values will not be used to fill omitted properties.

The SD card will take precedence when a valid configuration file is present. If no valid SD-card configuration is available, the device will restore the last successfully committed configuration from flash, falling back to firmware defaults when necessary.

Declarative JSON properties and optional explicit RPC expressions will be resolved into a common command plan, validated and applied transactionally.

Successfully applied configuration will be persisted as a complete snapshot in internal flash so the device can restore its operating state on subsequent boots.

The Configuration Manager will remain independent of the RPC Service's implementation and will provide the foundation for future runtime and remote configuration capabilities.

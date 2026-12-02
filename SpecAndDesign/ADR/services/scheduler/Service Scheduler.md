# ADR: RPC-Based Scheduler Service for Caracal Raylar

**Status:** Proposed  
**Date:** 2026-12-02  
**System:** Caracal Raylar Firmware  
**Depends on:**
- ADR — Static RPC Service for Caracal Raylar
- ADR — Dynamic Configuration Manager for Caracal Raylar

## 1. Context

Caracal Raylar requires the ability to change device behaviour automatically according to a predefined, repeating schedule.

For example, a device may need to record audio at particular times, disable recording during other periods, or change its sampling parameters according to a repeating pattern.

Rather than implementing dedicated firmware behaviour for each scheduling requirement, we want to build on the existing RPC Service.

The RPC Service provides a common interface for invoking operations exposed by firmware services such as Audio and Recording.

The Configuration Manager provides a mechanism for loading user configuration from an SD card and persisting it in internal flash memory.

We now want to introduce a **Scheduler Service** that combines these capabilities, enabling users to define repeating sequences of device states, where each state consists of one or more RPC commands.

The schedule must operate autonomously after configuration, including across device resets and when the original SD card is no longer available.

## 2. Decision

We will introduce an independent **Scheduler Service** alongside the existing RPC, Configuration Manager, Audio, Recording and other firmware services.

The Scheduler Service will execute repeating schedules defined by:

1. A repetition period: hourly, daily, weekly, monthly or yearly.
2. A configurable number of time slots within that period.
3. A set of up to 16 named-by-index states.
4. A mapping of each time slot to one of those states.
5. A sequence of RPC entry commands and optional RPC exit commands for each state.

All scheduling will be based on **UTC time acquired from GPS**.

The schedule must not begin execution until valid GPS-derived UTC time has been acquired.

The Scheduler Service will not perform timezone conversions or daylight-saving-time adjustments. These are the responsibility of the schedule creator.

Schedules will be loaded through the Configuration Manager, initially from `config.caracal` on the SD card, and persisted in internal flash.

A persisted schedule will continue operating across reboots without requiring the original configuration file.

Schedules will remain active until replaced or disabled by a newly committed configuration.

State transitions will be logged to syslog.

RPC execution errors will be classified by the RPC Service as hard or soft faults, with the Scheduler Service responding accordingly.

## 3. Service Architecture

### 3.1 Scheduler as an independent service

The Scheduler Service will be a first-class firmware service, operating alongside the other device services.

Conceptually:

```text
              Caracal Raylar Firmware
+--------------------------------------------+
|                                            |
|            Configuration Manager           |
|             (SD Card / Flash)              |
|                       |                    |
|                       v                    |
|                Scheduler Service           |
|                       |                    |
|                UTC Time / GPS              |
|                       |                    |
|                       v                    |
|                   RPC Service              |
|                       |                    |
|          +------------+------------+       |
|          |            |            |       |
|          v            v            v       |
|        Audio      Recording      Other     |
|        Service     Service      Services   |
|                                            |
|                   Syslog                   |
+--------------------------------------------+
```

The Configuration Manager is responsible for loading and persisting the schedule.

The Scheduler Service is responsible for determining when state transitions should occur.

The RPC Service is responsible for dispatching the associated commands.

The Scheduler Service will not directly manipulate Audio, Recording or other firmware services.

It will invoke their operations through the RPC Service.

### 3.2 Responsibilities

| Service | Responsibility |
|---|---|
| Scheduler | Time-slot calculation, state tracking, transitions and execution of scheduled RPC chains |
| Configuration Manager | Schedule loading, validation, versioning and flash persistence |
| RPC Service | Command resolution, argument validation, invocation and fault classification |
| GPS / Time Service | Providing valid UTC time |
| Syslog | Recording schedule activation, transitions and errors |

The Scheduler Service will remain independent of the configuration source and of the internal implementation of the commands it invokes.

## 4. Schedule Model

### 4.1 Repetition periods

The Scheduler Service will support five repeating periods.

| Period | UTC alignment |
|---|---|
| Hourly | Beginning of each hour, `HH:00:00` |
| Daily | `00:00:00` each day |
| Weekly | Monday at `00:00:00` |
| Monthly | First day of each month at `00:00:00` |
| Yearly | January 1 at `00:00:00` |

All periods are interpreted using the UTC calendar.

For example, a daily schedule starts a new cycle at 00:00 UTC, regardless of the device's geographic location.

The same schedule repeats indefinitely until replaced or disabled.

### 4.2 UTC-only operation

The Scheduler Service will not support local timezones.

Any conversion from local time to UTC must be performed when the schedule is created.

This keeps the firmware implementation deterministic and avoids requiring timezone databases or daylight-saving-time rules on the device.

A schedule that needs to follow local daylight-saving-time changes must be generated or updated accordingly by the schedule creator.

### 4.3 GPS time requirement

The Scheduler Service must not execute scheduled RPC commands until valid GPS-derived UTC time has been acquired.

On startup:

1. The persisted or newly configured schedule is loaded.
2. The Scheduler Service waits for valid GPS UTC time.
3. Once valid UTC time is available, the current schedule period and slot are calculated.
4. The corresponding state is entered by executing its entry RPC commands.
5. Normal schedule execution begins.

The device does not need to start at the beginning of a schedule period.

For example, if an hourly schedule contains four 15-minute slots and GPS UTC time is first acquired at 10:37 UTC, the scheduler immediately selects slot 2.

Any earlier slots are skipped rather than executed retrospectively.

Loss of reliable UTC time after initial synchronisation must not cause the scheduler to execute commands against an unknown time. The scheduler will suspend time-dependent transitions if the system clock is no longer considered valid.

Whether GPS-disciplined clock holdover remains valid after loss of GPS reception is a Time Service policy, not a scheduling decision.

## 5. Time-Slot Granularity

### 5.1 Configurable granularity

Each repeating schedule will be divided into a configurable number of slots.

The number of slots determines the schedule's time granularity.

For example, an hourly schedule may contain four slots:

| Slot | UTC minute range |
|---|---|
| 0 | 00–14 |
| 1 | 15–29 |
| 2 | 30–44 |
| 3 | 45–59 |

Alternatively, the same hourly period may contain 30 slots, each lasting two minutes.

The schedule representation will use a `slots_per_period` parameter.

Examples:

| Period | Slots per period | Nominal slot duration |
|---|---:|---|
| Hourly | 4 | 15 minutes |
| Hourly | 30 | 2 minutes |
| Daily | 24 | 1 hour |
| Weekly | 7 | 1 day |
| Monthly | 4 | One quarter of the UTC month |
| Yearly | 12 | One twelfth of the UTC year |

### 5.2 Calendar-dependent periods

Hourly, daily and weekly periods have fixed elapsed durations under the scheduler's UTC time representation.

However, calendar months and years have variable durations.

For consistency, `slots_per_period` will define an equal subdivision of the actual UTC period between its calendar start and end boundaries.

For example, a monthly schedule with four slots divides each month into four approximately equal elapsed-time intervals.

The exact slot boundaries may therefore differ between months.

Likewise, a yearly schedule with 12 slots is not necessarily aligned to calendar months.

The Scheduler Service will calculate slot boundaries using integer time arithmetic, avoiding cumulative rounding or drift.

Calendar-specific scheduling, such as assigning a state to every calendar month or every Monday, is outside the initial scope.

### 5.3 Slot indexing

Slots will be indexed sequentially from zero:

`slot[0] ... slot[slots_per_period - 1]`

The active slot is calculated from the current UTC time and the beginning and end of the current repetition period.

Conceptually:

```text
elapsed = utc_now - period_start
duration = period_end - period_start

slot_index = floor(
    elapsed * slots_per_period / duration
)
```

Boundary calculations must be deterministic and use the currently active UTC calendar period.

Slots are half-open intervals: a slot includes its starting instant and excludes its ending instant.

At the exact boundary between two slots, the new slot becomes active.

The maximum supported number of slots will be bounded by available device memory and defined as a firmware implementation limit.

## 6. Schedule States

### 6.1 State-based scheduling

Each slot will refer to a predefined schedule state.

A state is a named-by-index collection of RPC commands describing the behaviour to apply when that state becomes active.

Rather than storing a separate list of RPC commands for every slot, slots reference reusable states.

For example:

```text
States:

  State 0:
    audio.set_enabled(false)

  State 1:
    audio.set_sampling_rate(16000)
    audio.set_channel_count(6)
    audio.set_enabled(true)

  State 2:
    audio.set_sampling_rate(48000)
    audio.set_channel_count(1)
    audio.set_enabled(true)

Schedule:

  Slot 0 -> State 0
  Slot 1 -> State 1
  Slot 2 -> State 1
  Slot 3 -> State 2
```

This model allows many slots to share the same behaviour without duplicating RPC commands.

### 6.2 Maximum number of states

The initial implementation will support a maximum of:

**N = 16 states**

States are assigned identifiers from `0x0` through `0xF`.

Each slot therefore requires only four bits to identify its state.

This permits two slot assignments to be stored in a single byte.

For example:

```text
Slot states:

  [0x0, 0x1, 0x1, 0x2, 0x0, 0xF]

Packed storage:

  [0x01, 0x12, 0x0F]
```

The precise nibble ordering must be defined consistently by the storage format; the example uses the first slot in the high nibble.

A schedule containing S slots requires:

`ceil(S / 2)` bytes

for its slot-to-state mapping, excluding metadata and RPC command definitions.

This provides a compact representation even for schedules containing many slots.

Unused state identifiers need not have definitions, but every state referenced by a slot must be defined.

A state may have an empty entry sequence, allowing a deliberate no-op state.

### 6.3 State entry and exit commands

Each state will support:

- **Entry RPC commands:** Executed when the scheduler enters the state.
- **Exit RPC commands:** Optionally executed when the scheduler leaves the state.

Both entry and exit commands may consist of chains of multiple RPC calls.

For example:

```text
State 1:

  Entry:
    audio.set_sampling_rate(16000)
    audio.set_channel_count(6)
    audio.set_enabled(true)

  Exit:
    audio.set_enabled(false)
```

Entry and exit RPC chains will execute in their defined order.

Exit commands are optional.

If no exit commands are defined, leaving a state will simply proceed to the entry commands of the next state.

### 6.4 State transition semantics

When the scheduler detects a transition from state A to state B, it will:

1. Execute the exit RPC chain for state A, if defined.
2. Execute the entry RPC chain for state B.
3. Record the transition in syslog.

For example:

```text
Current State: 0x1
Next State:    0x2

Execute:
  State 0x1 exit commands
  State 0x2 entry commands
```

The state is entered once when it becomes active.

If consecutive slots reference the same state, no state transition occurs and the entry commands are not repeated.

For example:

```text
Slot 0 -> State 0
Slot 1 -> State 1   [transition]
Slot 2 -> State 1   [no transition]
Slot 3 -> State 2   [transition]
```

This also applies when a period repeats. If the final slot and first slot reference the same state, the state remains active across the repetition boundary.

This distinction prevents unnecessary repetition of RPC commands when a state spans multiple slots.

### 6.5 Initial state entry

When a schedule first becomes active after startup or GPS synchronisation, there is no previous scheduled state.

The scheduler will execute only the entry commands of the currently active state.

No exit commands will be executed during initial activation.

The initial state activation will be logged.

### 6.6 Time corrections and missed slots

If UTC time is corrected such that the active slot changes, the scheduler will calculate the new active state directly.

It will not replay all intermediate slots that may have been skipped.

If the newly selected state differs from the current state, the normal exit/entry transition will occur.

If it is the same state, no commands need to be executed.

This prevents a large sequence of outdated commands from being executed following GPS synchronisation or a significant time correction.

## 7. Schedule Configuration

### 7.1 Loading through the Configuration Manager

Schedules will be supplied using the existing `config.caracal` mechanism.

The Configuration Manager will parse, validate and persist the schedule as part of the device's overall configuration.

The Scheduler Service will not implement its own SD-card parser or flash storage mechanism.

The Configuration Manager will provide the Scheduler Service with a validated schedule representation.

Importantly, loading a schedule must not immediately execute its state RPC commands.

The Scheduler Service is responsible for determining when those commands should execute, once valid GPS UTC time is available.

### 7.2 Example schedule

The following example defines an hourly schedule containing four 15-minute slots and three states.

```json
{
  "schema_version": 1,
  "schedule": {
    "version": 1,
    "enabled": true,
    "repeat": "hourly",
    "slots_per_period": 4,

    "states": {
      "0": {
        "entry_rpc": [
          "audio.set_enabled(false)"
        ]
      },

      "1": {
        "entry_rpc": [
          "audio.set_sampling_rate(16000)",
          "audio.set_channel_count(6)",
          "audio.set_enabled(true)"
        ],
        "exit_rpc": [
          "audio.set_enabled(false)"
        ]
      },

      "2": {
        "entry_rpc": [
          "audio.set_sampling_rate(48000)",
          "audio.set_channel_count(1)",
          "audio.set_enabled(true)"
        ],
        "exit_rpc": [
          "audio.set_enabled(false)"
        ]
      }
    },

    "slots": [0, 1, 1, 2]
  }
}
```

This produces the following repeating behaviour:

| UTC minutes | Slot | State |
|---|---:|---:|
| 00–14 | 0 | 0 |
| 15–29 | 1 | 1 |
| 30–44 | 2 | 1 |
| 45–59 | 3 | 2 |

The transition between slots 1 and 2 does not re-execute the entry commands of state 1.

At the end of the hour, state 2 exits and state 0 becomes active.

### 7.3 RPC command representation

For simplicity, entry and exit commands will initially be represented as quoted RPC expressions.

These expressions will use the restricted syntax supported by the RPC Service.

For example:

`"audio.set_sampling_rate(16000)"`

Commands are resolved against the static RPC registry.

The Scheduler Service will not evaluate arbitrary code or perform dynamic function discovery.

The Configuration Manager should validate command existence, signatures and parameters when loading a new schedule, where this can be determined statically.

Execution failures that occur at runtime will be handled according to the RPC fault policy.

### 7.4 Schedule validation

Before committing a schedule, the Configuration Manager must validate:

- Supported schedule schema/version.
- Supported repetition period.
- Valid and supported slot count.
- Exactly one state assignment per slot.
- State identifiers within `0x0`–`0xF`.
- Definitions for every referenced state.
- Valid RPC command expressions and argument types.
- Entry and exit chains within firmware storage limits.
- Schedule size within available flash and RAM limits.

An invalid schedule must not replace a previously committed, valid schedule.

## 8. Persistence and Configuration Updates

### 8.1 Flash persistence

The schedule will be persisted in internal flash through the Configuration Manager.

The persistent representation should include:

- Schedule format version.
- Schedule version/revision.
- Repetition period.
- Number of slots.
- Packed slot-to-state mapping.
- State definitions, including entry and exit RPC chains.
- Schedule checksum.

The implementation may use a compact binary format rather than storing JSON verbatim.

The stored schedule must be self-contained and must not depend on the original SD-card file.

### 8.2 Reboot behaviour

Once a schedule has been committed to flash, it will be restored on subsequent device startups.

For example:

1. A user places `config.caracal` containing a schedule on an SD card.
2. The device loads and validates the schedule.
3. The Configuration Manager commits the schedule to flash.
4. The device begins running the schedule once GPS UTC time is acquired.
5. The device is restarted with a blank SD card.
6. The Configuration Manager restores the stored schedule from flash.
7. The Scheduler Service resumes operation once valid GPS UTC time is available.

No further SD-card intervention is required.

The schedule can therefore repeat indefinitely across power cycles.

### 8.3 Replacing a schedule

When a new valid `config.caracal` file is loaded, its schedule definition will replace the previously persisted schedule.

Consistent with the Configuration Manager ADR, a new SD-card configuration is resolved against the original firmware defaults, not the previous flash configuration.

Therefore:

- If the new configuration contains a schedule, that schedule replaces the previous schedule.
- If the new configuration omits the schedule, the firmware default schedule setting applies, which for the initial implementation will be **disabled**.
- If the new configuration is invalid, the previous valid flash configuration, including its schedule, is retained.

This ensures schedules do not unintentionally survive a configuration replacement.

Simply restarting the device without a new configuration file does not remove the existing schedule.

### 8.4 Transactional persistence

Schedule persistence must use the existing Configuration Manager transaction mechanism.

A partially written, corrupted or invalid schedule must never supersede the previous committed schedule.

Power interruption during a schedule update must leave the device able to recover its last valid configuration.

## 9. Schedule Versions and Checksums

### 9.1 Versioning

Each schedule will contain version information.

Two concepts should be distinguished:

**Schedule format version**

Identifies the layout and interpretation of the schedule representation.

**Schedule revision**

Identifies the particular schedule definition supplied by the user or configuration-generation tooling.

The initial format version will be 1.

A schedule revision may be represented as an integer and incremented whenever a schedule definition is changed.

The schedule revision is not used to determine whether a schedule is valid.

### 9.2 Checksum

Each persisted schedule will have a checksum, initially CRC32.

The checksum will be calculated over a canonical serialised representation of the schedule, excluding the checksum field itself.

This ensures that equivalent schedule definitions have the same checksum regardless of JSON whitespace or property ordering.

The Configuration Manager will calculate the checksum when a schedule is compiled into its persistent representation.

An optional checksum supplied in `config.caracal` may also be verified against the canonical representation.

The checksum serves two purposes:

1. Detecting corruption in stored schedules.
2. Identifying which exact schedule definition is loaded on a device.

A checksum is an integrity and identification mechanism, not an authentication mechanism.

### 9.3 Validation on startup

On startup, the Configuration Manager will verify the integrity and compatibility of the persisted schedule before passing it to the Scheduler Service.

A schedule with an invalid checksum or unsupported format will not be executed.

The Configuration Manager will apply its normal recovery policy, using a valid alternative configuration or firmware defaults.

### 9.4 Startup logging

On every startup, the schedule version and checksum will be logged to syslog.

This logging must occur independently of GPS synchronisation.

For example:

```text
SCHEDULER: schedule loaded from flash
SCHEDULER: format_version=1 revision=12
SCHEDULER: checksum_crc32=0xA1B2C3D4
SCHEDULER: repeat=hourly slots=4 states=3
SCHEDULER: waiting for GPS UTC
```

The checksum value above is illustrative.

If no schedule is configured, syslog should indicate that scheduling is disabled.

If a schedule fails validation, the failure and any fallback schedule selected should be logged.

This provides traceability when investigating device behaviour in the field.

## 10. Scheduler Execution

### 10.1 Scheduler lifecycle

The Scheduler Service will have the following conceptual lifecycle:

```text
             Device Startup
                   |
                   v
          Load Schedule from
          Configuration Manager
                   |
                   v
          Validate Schedule
                   |
                   v
          Log Version / Checksum
                   |
                   v
           Wait for GPS UTC
                   |
                   v
        Determine Current Slot
                   |
                   v
        Enter Current State
                   |
                   v
            Scheduler Running
                   |
                   v
          Next Slot Boundary
                   |
                   v
          Determine Next State
                   |
             +-----+-----+
             |           |
          Same State   New State
             |           |
             |           v
             |      Execute Exit RPCs
             |           |
             |           v
             |      Execute Entry RPCs
             |           |
             |           v
             |       Log Transition
             |           |
             +-----+-----+
                   |
                   v
          Next Slot Boundary
```

The scheduler should calculate upcoming boundaries from absolute UTC time rather than incrementing a relative timer indefinitely.

This prevents accumulated timing drift and allows recovery from clock corrections.

### 10.2 Slot transitions

At each slot boundary, the Scheduler Service determines the state assigned to the new slot.

If the state differs from the currently active state, the corresponding transition is executed.

If the state is unchanged, the scheduler performs no RPC operations.

The scheduler should track at least:

- Whether scheduling is enabled.
- Whether valid UTC time is available.
- The active schedule period.
- The current slot index.
- The current state identifier.
- The next slot boundary.
- Whether the scheduler is running, suspended or faulted.

### 10.3 Syslog transitions

Every state transition will be logged to syslog.

A typical log entry might include:

```text
SCHEDULER: 2026-12-02T10:15:00Z
SCHEDULER: slot=1 state=0x0 -> 0x1
SCHEDULER: transition complete
```

At a minimum, transition logging should include:

- UTC timestamp.
- Previous state.
- New state.
- Slot index.
- Transition result.

Initial state activation, schedule replacement, suspension and fault-related stopping should also be logged.

Ordinary slot boundaries that do not change state do not require transition log entries.

## 11. RPC Errors and Fault Handling

### 11.1 Fault classification

The Scheduler Service will not define its own independent RPC error-severity policy.

RPC command failures will be classified by the RPC Service as either:

**Soft fault**

An error that should be logged but does not require schedule execution to stop.

**Hard fault**

An error that requires scheduled command execution to stop.

The RPC Service will provide the classification as part of its invocation result.

This may require extending the common RPC result type defined in the RPC Service ADR.

Individual services may supply service-specific error information, but the RPC Service will expose the standardised fault classification to callers.

### 11.2 Soft faults

When an RPC command returns a soft fault:

1. The error will be logged through syslog.
2. The scheduler will continue executing subsequent commands in the chain.
3. Normal scheduling will continue.

The fault log should identify the command, active state, transition and error.

### 11.3 Hard faults

When an RPC command returns a hard fault:

1. The error will be logged through syslog.
2. The current RPC command chain will stop.
3. The Scheduler Service will enter a faulted state.
4. No further scheduled RPC transitions will execute until the fault is cleared or the scheduler is reinitialised.

The RPC Service determines the severity; the Scheduler Service enforces the resulting stop/continue behaviour.

No automatic rollback of previously executed commands is implied by a schedule transition.

Recovery from a partially completed transition will depend on the relevant services and the fault-handling policy.

### 11.4 Invalid commands

Invalid command names or argument types should normally be detected while the schedule is loaded and validated.

A schedule containing commands that cannot be resolved should not be committed.

Runtime failures, including commands that become unavailable because of service state, will follow the RPC fault classification mechanism.

## 12. Consequences

### Benefits

**Flexible device programming.** Complex operating behaviour can be composed from reusable RPC commands.

**Compact schedule storage.** A maximum of 16 states allows slot assignments to be encoded using four bits each.

**Reduced duplication.** Multiple slots can reference the same state definition.

**Predictable time alignment.** UTC-based schedules avoid local timezone and daylight-saving-time complexity in firmware.

**Persistent autonomous operation.** Schedules can continue across power cycles without requiring the original SD card.

**Reusable infrastructure.** The Scheduler Service builds on the existing RPC and Configuration Manager services.

**Explicit transition behaviour.** Entry and exit RPC chains allow states to initialise and clean up their operating behaviour.

**Traceability.** Versioning, checksums and syslog transition records allow deployed schedules to be identified and diagnosed.

**Fault isolation.** RPC execution errors use the standardised fault handling provided by the RPC Service.

### Costs and trade-offs

**GPS dependency.** Scheduled execution cannot begin until valid GPS UTC time is acquired.

**UTC-only schedules.** Local timezone behaviour must be calculated externally.

**Fixed state count.** The initial implementation supports a maximum of 16 distinct states per schedule.

**Calendar complexity.** Monthly and yearly schedules require correct handling of variable-length calendar periods.

**RPC execution latency.** State transitions may not complete instantaneously, particularly when commands involve hardware operations.

**Transition failure handling.** Hard RPC faults may leave a device in a partially transitioned operating state.

**Configuration compatibility.** Persisted schedules must remain compatible with firmware RPC interfaces or be rejected safely.

## 13. Alternatives Considered

### Dedicated scheduling logic for each subsystem

Each firmware service could implement its own scheduling mechanism.

Rejected because it would duplicate timing logic and make coordinated multi-service behaviour more difficult.

### Store complete RPC chains in every slot

Every slot could directly contain its own RPC commands.

Rejected because it unnecessarily duplicates common behaviours and increases storage requirements.

A state table with compact slot indices is preferred.

### Allow unlimited states

The scheduler could allocate state identifiers dynamically.

Rejected for the initial implementation because a fixed 16-state limit permits simple four-bit encoding and predictable resource usage.

### Local-time scheduling

Schedules could be specified in local time, with timezone and daylight-saving-time rules interpreted by the firmware.

Rejected because it introduces substantial complexity and requires maintaining timezone information.

UTC-only scheduling is simpler and deterministic.

### Use relative timers

The scheduler could advance slots using timers based on elapsed time since startup.

Rejected because schedules must align with absolute UTC boundaries and remain consistent across restarts.

### Store schedules only on the SD card

Rejected because schedules must continue running when the original SD card is unavailable.

## 14. Initial Implementation Scope

The first implementation will include:

1. An independent Scheduler Service integrated into the existing firmware service architecture.
2. Hourly, daily, weekly, monthly and yearly repeating periods.
3. Strict UTC calendar alignment.
4. Startup execution gated on acquisition of GPS UTC time.
5. Configurable slot granularity using `slots_per_period`.
6. A maximum of 16 state definitions.
7. Four-bit slot-to-state indexing.
8. Ordered RPC entry chains and optional exit chains.
9. State transition execution through the RPC Service.
10. Schedule loading and persistence through the Configuration Manager.
11. Schedule format versioning, revision identifiers and checksums.
12. Startup logging of schedule version and checksum.
13. Syslog logging of state transitions and faults.
14. Hard and soft RPC fault handling.
15. Tests covering calendar boundaries, time acquisition, state transitions, persistence and recovery.

The following are outside the initial scope:

- Multiple simultaneously active schedules.
- Local timezone and daylight-saving-time handling.
- Arbitrary cron-style scheduling expressions.
- Calendar-specific exceptions or holiday schedules.
- Conditional scheduling based on sensors or other events.
- Remote live schedule modification.
- Schedule editing directly on the device.
- More than 16 states per schedule.

## 15. Outstanding Implementation Decisions

### 15.1 Clock holdover

How long should the scheduler continue running after loss of GPS reception if the system clock can maintain a reasonably accurate UTC estimate?

The initial requirement is that GPS UTC must have been acquired before any scheduled execution begins.

The Time Service should define when the UTC estimate is no longer considered valid.

### 15.2 Maximum number of slots

The firmware must define a maximum supported slot count based on available memory and acceptable processing overhead.

The 16-state limit is independent of the number of slots.

### 15.3 RPC execution timing

What should happen if an RPC chain takes longer to execute than the available time before the next slot boundary?

The initial implementation should execute commands sequentially and log overruns. A bounded execution-time policy may be required.

### 15.4 Fault recovery

Should a scheduler stopped by a hard RPC fault require a reboot, explicit reset, or another recovery action?

The initial implementation will stop scheduled execution on a hard fault.

### 15.5 Schedule replacement during runtime

The initial implementation loads schedules during startup.

If runtime configuration updates are introduced, the interaction between the current state, the replacement schedule and any required exit commands must be defined.

### 15.6 Canonical schedule format

The exact binary representation of RPC commands, the checksum algorithm parameters, and schedule format migration rules must be specified during implementation.

## 16. Decision Summary

Caracal Raylar will implement a **Scheduler Service** that executes repeating, UTC-aligned schedules using RPC commands.

Schedules will support hourly, daily, weekly, monthly and yearly repetition, with configurable numbers of slots per period.

Each slot will reference one of up to 16 states, encoded using a four-bit state identifier.

Each state will define an RPC entry command chain and an optional RPC exit command chain.

The scheduler will only begin operating once valid GPS UTC time has been acquired. Local timezone conversion will be the responsibility of the schedule creator.

Schedules will be loaded and persisted through the Configuration Manager, allowing them to continue operating indefinitely across device reboots without requiring the original SD card.

Newly committed configuration will replace or disable the previous schedule according to the Configuration Manager's firmware-default merge rules.

Schedules will include version and checksum information, which will be reported to syslog on startup.

State transitions and execution errors will also be logged to syslog.

RPC execution error severity will be determined by the RPC Service, with soft faults logged and execution continuing, and hard faults stopping scheduled execution.

This architecture provides a compact, persistent and flexible mechanism for programming device behaviour while preserving the modular separation between scheduling, configuration, RPC dispatch and individual firmware services.
# ADR: Static RPC Service for Caracal Raylar

**Status:** Proposed  
**Date:** 2026-11-30  
**System:** Caracal Raylar Firmware

## 1. Context

Caracal Raylar firmware is organised into modular services, each responsible for a particular aspect of device behaviour, such as audio acquisition, recording, and radio communication.

We want to provide a common mechanism for invoking operations exposed by these services.

Initially, this is motivated by the need to support dynamic device configuration without maintaining multiple firmware variants.

For example, users should eventually be able to configure properties such as:

- Audio sampling rate (2, 4, 8, 16, 32, 48 kHz).
- Audio channel count (1, 4 or 6, depending on hardware).
- Recording format (WAV or FLAC).
- Other service-specific properties.

However, the invocation mechanism should not be specific to configuration.

### Motivation for a general RPC interface

A common command interface also provides the foundation for more sophisticated device programming.

In particular, we anticipate supporting scheduled behaviour, where operations are composed into sequences associated with specific time slots.

A previous implementation represented scheduled behaviour using compositions of RPC (Remote Procedure Call) commands, conceptually:

```text
set_audio(on);
set_sampling_freq(16k);
set_channel(6);
set_radio(off);
```

This allows flexible behaviour to be constructed from simple, reusable operations rather than creating dedicated firmware implementations for every operating mode.

The same mechanism could eventually support remote device programming and state inspection.

We therefore want RPC to be a **general-purpose firmware service**, rather than an implementation detail of any particular feature.

## 2. Decision

We will introduce an independent **RPC Service** as a first-class firmware service, alongside existing services such as Audio, Recording and Radio.

The RPC Service will provide a common interface for invoking named operations exposed by other firmware services.

Each service will declare the RPC commands it exposes. These declarations will be collected into a global, statically defined RPC registry.

The initial implementation will use compile-time registration, with no requirement for runtime function discovery or dynamic linking.

The RPC Service will be responsible for:

1. Maintaining a global registry of available RPC commands.
2. Resolving command names to their corresponding handlers.
3. Validating command arguments.
4. Dispatching commands to the owning service.
5. Returning standardised results and errors.

Initially, RPC commands will primarily be simple setters.

The interface will also be designed to accommodate getter commands and typed return values in the future.

The RPC Service will remain independent of configuration management, persistence, scheduling and network transport.

## 3. Architecture

### 3.1 RPC as a firmware service

The RPC Service will sit alongside other firmware services and provide a shared invocation mechanism.

```text
        Caracal Raylar Firmware
+---------------------------------------+
|                                       |
|             Services                  |
|                                       |
|  +------------+    +---------------+  |
|  | Audio      |    | Recording     |  |
|  | Service    |    | Service       |  |
|  +------------+    +---------------+  |
|                                       |
|  +------------+    +---------------+  |
|  | Radio      |    | RPC           |  |
|  | Service    |    | Service       |  |
|  +------------+    +---------------+  |
|                          |            |
|                          | Dispatch   |
|                          v            |
|                Registered handlers    |
|                in other services      |
|                                       |
+---------------------------------------+
```

The RPC Service does not own the underlying operations.

For example, the Audio Service remains responsible for implementing changes to sampling rate and channel count.

The RPC Service simply provides a consistent way for other parts of the firmware to invoke those operations.

Services should not need to know which subsystem is invoking their registered commands.

### 3.2 Declaring RPC commands

Each service will define its own RPC commands alongside its existing implementation.

We propose using a lightweight `#rpc` macro or equivalent annotation to associate a command name with a function at compile time.

For example, the Audio Service might declare:

```text
#rpc("audio.set_enabled")
set_enabled(bool enabled)

#rpc("audio.set_sampling_rate")
set_sampling_rate(uint32_t frequency_hz)

#rpc("audio.set_channel_count")
set_channel_count(uint8_t channels)
```

The Recording Service might expose:

```text
#rpc("recording.set_format")
set_format(RecordingFormat format)
```

The syntax is illustrative; the exact macro implementation will depend on the firmware language and build system.

The important properties are:

- RPC declarations are local to their owning service.
- Each command has a unique, stable name.
- Commands are bound to their handlers at compile time.
- Argument types are known to the RPC infrastructure.
- New commands can be introduced without manually modifying a central dispatcher.

Namespacing commands by service, such as `audio.set_sampling_rate`, avoids collisions and makes interfaces easier to understand.

### 3.3 Static RPC registry

RPC declarations from individual services will be aggregated into a single global registry.

Conceptually, the registry might contain:

| RPC name | Owning service | Handler |
|---|---|---|
| `audio.set_enabled` | Audio | `set_enabled` |
| `audio.set_sampling_rate` | Audio | `set_sampling_rate` |
| `audio.set_channel_count` | Audio | `set_channel_count` |
| `recording.set_format` | Recording | `set_format` |

Each entry should also contain the metadata required for argument validation and invocation.

The registry will be generated or assembled at build time.

Possible approaches include:

- Compile-time macros.
- Linker-section-based collection.
- Build-time code generation.

The specific mechanism is left as an implementation decision.

**No dynamic function discovery or runtime registration is required.**

The complete set of available RPC commands is known when the firmware is built.

### 3.4 RPC invocation

The RPC Service will expose a common invocation interface, conceptually:

```text
rpc_invoke(name, arguments, context)
```

Invocation will follow these steps:

1. Look up the command name in the static registry.
2. Verify that the command exists.
3. Validate the number and types of arguments.
4. Invoke the registered handler.
5. Return the result or an appropriate error.

The invocation mechanism should support typed arguments rather than assuming every command accepts strings.

Any future textual or network representation of RPC calls can be translated into this common internal interface.

The dispatcher should not require knowledge of the calling subsystem.

### 3.5 Return values and error handling

RPC invocation should produce a standardised result.

The initial implementation should distinguish at least:

- Successful execution.
- Unknown RPC command.
- Invalid argument count or type.
- Invalid or unsupported argument value.
- Service unavailable or not ready.
- Handler execution failure.

Although the first commands will primarily be setters, the RPC interface should not assume that every operation returns `void`.

It should support typed return values so that getter commands can be introduced later without redesigning the dispatcher.

### 3.6 Execution semantics

For the initial implementation, RPC invocation will be synchronous.

A command will be dispatched to its handler, and the caller will receive a result once execution completes.

Commands should therefore be suitable for direct invocation and should not block indefinitely.

Operations requiring substantial asynchronous processing may be introduced later, with separate execution semantics.

RPC handlers remain responsible for their own service-specific behaviour and validation.

The RPC Service handles generic invocation concerns but does not manage the internal state of other services.

## 4. Separation of Responsibilities

The RPC Service must remain independent of the systems that consume it.

In particular, the RPC Service will not be responsible for:

- Reading or parsing configuration files.
- Managing device configuration or transactions.
- Persisting device state to flash.
- Scheduling commands for future execution.
- Implementing network communication.
- Implementing the underlying operations exposed by other services.

These concerns belong to their respective services.

For example, invoking `audio.set_sampling_rate(16000)` should request the corresponding operation from the Audio Service.

The RPC Service should not decide whether this change is temporary, persistent or part of a larger configuration transaction.

Those decisions belong to the caller or another coordinating service.

This separation is essential to ensure that the RPC infrastructure can be reused across different features.

## 5. Future Uses

### 5.1 Configuration Manager

A future Configuration Manager Service will support dynamic configuration of the device.

It will use the RPC Service to apply configuration changes to the appropriate firmware components.

The configuration manager may provide a declarative JSON interface, transactional updates, and persistent configuration storage.

Those behaviours will be defined in a separate ADR.

No configuration-specific behaviour is required within the RPC Service itself.

### 5.2 Scheduling

A future Scheduler Service will allow groups of RPC commands to be associated with time slots.

For example:

```text
Slot A:
  audio.set_enabled(true)
  audio.set_sampling_rate(16000)
  audio.set_channel_count(6)

Slot B:
  audio.set_enabled(false)
```

The Scheduler Service will invoke commands through the same RPC interface.

The RPC Service will not need to understand scheduling, time slots or persistence.

It will simply execute commands requested by the scheduler.

### 5.3 Getter commands

We anticipate extending service RPC interfaces to include getters such as:

```text
audio.get_sampling_rate()
audio.get_channel_count()
recording.get_format()
system.get_capabilities()
```

These will allow other services and remote clients to interrogate device state.

The initial RPC interface should therefore support return values and not be limited to setter-style operations.

### 5.4 Remote invocation

A future Network Service may expose selected RPC commands over radio or another communications interface.

This would allow external systems to configure and interrogate devices remotely.

The transport layer will be responsible for message serialisation, delivery, authentication and authorisation.

The RPC Service will remain transport-independent.

Not every registered command must necessarily be exposed to remote callers.

Remote access policies and protocols will be defined separately.

## 6. Consequences

### Benefits

**Modularity.** Each service declares and owns its RPC interface without requiring knowledge of its callers.

**Reusable invocation mechanism.** Configuration, scheduling, networking and internal firmware logic can all use the same command interface.

**Compile-time determinism.** RPC handlers are known at build time, avoiding runtime discovery and dynamic linking.

**Extensibility.** New RPC commands can be introduced by individual services without modifying a central command dispatcher.

**Consistent interfaces.** Common command naming, argument validation and error handling improve interoperability between services.

**Foundation for device programming.** RPC commands provide reusable building blocks for constructing more complex behaviours.

### Costs and trade-offs

**Additional infrastructure.** The firmware must maintain a registry, dispatcher and argument-handling mechanism.

**Resource overhead.** Command names and metadata consume some flash memory, while invocation may require temporary argument storage.

**Interface stability.** RPC names and argument signatures become shared interfaces and should not be changed casually.

**Service lifecycle considerations.** Commands must handle cases where their owning services are unavailable or not yet initialised.

**Execution constraints.** Synchronous dispatch requires care when exposing long-running or potentially blocking operations.

## 7. Alternatives Considered

### Direct service-to-service calls only

Firmware services could continue to invoke each other directly using their existing interfaces.

While appropriate for tightly coupled internal interactions, this does not provide a common command interface suitable for dynamic configuration, scheduling or remote invocation.

The RPC Service complements rather than replaces normal internal function calls.

### RPC embedded within the Configuration Manager

The Configuration Manager could maintain its own command registry and dispatcher.

Rejected because RPC is intended to support multiple independent features and should not be owned by a particular consumer.

### Dynamic runtime registration

Services could dynamically register commands during startup.

Rejected because the firmware is statically linked and the set of available commands is known at build time.

Compile-time registration provides sufficient flexibility with fewer runtime dependencies.

### Separate command interfaces for each feature

Configuration, scheduling and network control could each implement their own mechanisms for invoking service operations.

Rejected because this would duplicate dispatch logic and create unnecessary coupling between features and device services.

## 8. Initial Implementation Scope

The first implementation will include:

1. An independent RPC Service integrated into the existing firmware service architecture.
2. A compile-time mechanism for declaring RPC commands within individual services.
3. Aggregation of RPC declarations into a global static registry.
4. A common command invocation API.
5. Argument count and type validation.
6. Standardised invocation results and errors.
7. Initial setter RPC commands exposed by the Audio and Recording services.
8. Unit tests for registration, command resolution, argument validation and dispatch.

The following are explicitly outside the scope of this ADR:

- Configuration file formats and parsing.
- Configuration management and transactions.
- SD-card loading and flash persistence.
- Scheduling and time-slot management.
- Remote transport protocols.
- Authentication and authorisation.
- Implementation of getter commands.
- Detailed radio configuration semantics.

## 9. Outstanding Implementation Decisions

The following details will be resolved during implementation:

1. The concrete `#rpc` macro or annotation syntax.
2. The mechanism for aggregating RPC declarations at compile time.
3. The internal representation of RPC arguments and return values.
4. Whether command names are stored as strings or mapped to compact identifiers.
5. The lifecycle and initialisation requirements of the RPC Service.
6. How service-specific errors are represented in the common RPC result type.
7. Whether additional RPC metadata is needed to support future consumers.

These choices should preserve the core decision that RPC is an independent service with a statically defined command registry.

## 10. Decision Summary

Caracal Raylar will introduce **RPC as a first-class firmware service**, operating alongside Audio, Recording, Radio and other services.

Each service will declare its own RPC commands using a lightweight compile-time registration mechanism.

These commands will be aggregated into a global static registry and exposed through a common invocation interface.

The initial implementation will focus on simple setter commands, with support for typed return values designed into the interface to enable future getters.

The RPC Service will remain independent of configuration management, persistence, scheduling and network transport.

This establishes a reusable command infrastructure upon which future device configuration and programming capabilities can be built.
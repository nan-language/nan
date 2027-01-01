# 0264. Calling loaded functions where nothing may trap

Status: accepted

## Context

[0109](0109-loading-bundles-into-a-running-kernel.md) lets a kernel replace its policies as bundles, but a call through a loaded entry could trap once its bundle was unloaded, and reading a table and calling a gate each drew a holding. The hooks of `hw::Policy`, which choose where tasks run, run with interrupts disabled and may neither trap nor allocate, so no loaded function could take part in scheduling.

## Decision

- **A stale gate of a `notrap` field calls a fallback**, the same field of the first entry of the kernel image's own table, so that the call has a function to run whatever happened to the bundle. The kernel's own default is that function already, and needs no new declaration; a kernel without one is refused (`registry.loaded-empty`). Function values stay Copy and may be kept as before.
- **Such a field also states `terminates` and `noalloc`**, and its gate runs the call with maskable interrupts disabled. The call then always returns on its CPU, no domain can be abandoned within it, and a count on the target replaces the holding that settlement would release.
- **`Table.look` reads a table with interrupts disabled**, its body bound by the same three limits, counting on the version for the same reason.
- **A nanos bundle's `notrap` field is entered without extended state of its own**, whose save would cost each scheduling decision 4,160 bytes of a stack a hook does not have. The bundle build refuses a function that reaches floats or lanes, reading the code it lowered, as no type tells.

Alternatives rejected:

- **Calls confined to `look`, unloading waiting for its end:** a function value is Copy, so its body could return or store one; refusing that needs a type rule for these values alone.
- **Gates that never go stale:** the placement of an unloaded bundle would stay as long as the kernel runs.
- **A result of the gate's own for a stale call:** the field's type would carry a failure every caller handles, and a hook would still need a default.

## Consequences

- A caller cannot tell a fallback's result from the bundle's.
- A `notrap` function extends the time interrupts stay disabled by its own duration.
- The gate of such a field uses 256 bytes of the `stack N` of its type, rather than 1 KiB.

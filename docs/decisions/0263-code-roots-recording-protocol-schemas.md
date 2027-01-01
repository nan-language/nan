# 0263. Code roots recording protocol schemas

Status: accepted

## Context

`sys::ProtocolSchema.serves` decides which calls two releases of a protocol still exchange ([0127](0127-protocol-peers-served-by-schema.md)), but only code of a closure declaring a protocol could draw its schema, and an image gives those its components serve alone. A machine wiring components built apart judges each wire before it loads either end, from their artefacts. Code roots recorded only the hashes of protocols, equal or not: a client was refused the next release of its server once an open type of an operation it calls had grown.

A recorded protocol hash could also be stale. It depends on the types of other packages that operations exchange, which no requires-set entry and no release check covered, unlike the schema trees of exported types ([0088](0088-schema-reflection-and-erased-decoders.md)).

## Decision

- **Code roots record each `pub` protocol's schema,** as the `mem::wire` encoding of its `sys::ProtocolSchema`, so the code roots of both ends decide a wire through `serves`.
- **The schemas are a part of their own,** in the form of the schema trees, so a reader of the hashes reads them as before.
- **A release check compares them as it does schema trees,** and the requires-set records the schema hashes of the foreign types protocols exchange.

Alternative rejected:

- **Listing in an image the schema of each port of a component's Env:** the wire would be judged only once the bundle is loaded.

## Consequences

- A release of a dependency that changes a type a protocol exchanges breaks the reuse of the releases declaring that protocol, which are published again.
- The code root of every package declaring a `pub` protocol changes with this release of the toolchain.
- A release check compares no protocol of a release whose code root lacks the part, as earlier toolchains wrote it.

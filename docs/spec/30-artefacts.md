# Artefacts

This chapter defines artefacts with their attestation files, code roots, the sections signing them, the host sections, releases with their release checks, lowering with type layout, niche packing and the ABI, the interface files of kernels and the bundles built against them, and host symbol names.

## Artefacts

An **artefact** is the `.nart` file of a state of a package: its code root followed by its **attestation file**, built from the package's source files and machine files as they stand. [Publishing](29-identity-versioning.md#publishing) builds the artefact of a named release once it has moved the tombstones, `nan dep sync` that of a [path release](29-identity-versioning.md#local-store), and a package checked from source contributes that of its current state.

An artefact is written in the forms of the [canonical NIR encoding](19-nir.md#encoding). Its bytes are, in order:

```text
4E 41 52 54          magic
uvar                 format version, 1 in language 1
bytes                code root
bytes                attestation file
record               sections
```

- A hash is bytes holding its 33 bytes ([hash values](29-identity-versioning.md#hash-values)), and a path or name is a text; the other forms are the NIR encoding's.
- A list whose order this chapter does not state is sorted by the bytes of its elements' encodings.
- An implementation must write exactly this encoding. An artefact that does not decode, does not start with the magic, holds a record key this chapter does not define, or is not the canonical encoding of what it decodes to is an error (`artefact.malformed`). A defect of the NIR stream of part 4 is reported only as [Encoding](19-nir.md#encoding) states (`nir.malformed`, `nir.version-unsupported`). An artefact of a format version the toolchain does not implement is an error (`artefact.version-unsupported`).
- An artefact whose code root hash differs from the code root that its package's lock line names is an error (`artefact.root-mismatch`).
- The errors of this section and of [Releases](#releases) are reported on the `dep` [directive](03-packages-modules.md#manifest) through which the checked package reaches the artefact's package, and for a std package without a source line, naming the package.

The attestation file is a record with these keys:

| Key | Part | Content |
| --- | --- | --- |
| 1 | toolchain hash | the [toolchain hash](36-builds.md#toolchain-hash), for the package's language version, of the toolchain that wrote the artefact |
| 2 | source tree hash | the hash of the encoding of a list of pairs, one per [source file](01-lexical.md#source-files) and [machine file](35-format.md#machine-files) of the package: its path relative to the package directory, with `/` separators, and its content as bytes |
| 3 | seals | a list of records, one per [seal](31-trust.md#seals) that the package's API snapshots record, keyed as the next table states |

| Seal key | Content |
| --- | --- |
| 1 | the principal |
| 2 | the canonical path of the sealed item |
| 3 | its [sealed item hash](31-trust.md#seals) |
| 4 | its closure hash |
| 5 | its closure entries, each a record of 1 a uvar, 0 for an entry with an interface hash and 1 for one with an item hash, 2 the canonical path and 3 the hash |
| 6 | its [signature](31-trust.md#signatures), as bytes, and 7 the public key the package's [principals file](31-trust.md#principals) gives its principal, as bytes; both present exactly when the seal holds a signature and the principals file gives its principal a key |

The attestation file is not part of release identity: artefacts with equal code roots are artefacts of one release.

## Code roots

A **code root** is the reproducible part of an artefact ([reproducibility](36-builds.md#reproducibility)). The hash of its bytes is the **code root hash**, which identifies its release. A code root is a record with exactly these keys:

| Key | Part | Content |
| --- | --- | --- |
| 1 | language version | the package's [language version](37-evolution.md#language-versions), a uvar |
| 2 | manifest | the text of `package.nan` in [canonical format](35-format.md#canonical-format) |
| 3 | interface | a list of pairs, one per module: the module's name and the text of its [API snapshot](31-trust.md#api-snapshots) as `nan api update` writes it for the package's sources, without its `seal`, `closure`, `signature` and `check` records and without the `item` record of an entry left with no other record, or the empty text when `nan api update` writes no snapshot for the module |
| 4 | NIR | a [NIR stream](19-nir.md#encoding), as bytes, of every [unit](19-nir.md#units) of the package except the units of tests whose [test target](22-testing.md#test-items) is an item of the package |
| 5 | requires-set | the package's [requires-set](29-identity-versioning.md#requires-sets), a list of records keyed as the entry table states |
| 6 | source tombstones | a list of the [normalised forms](29-identity-versioning.md#normalised-form) of the `retired` items in the package's source |
| 7 | history tombstones | a list of the normalised forms of the tombstones its [history](29-identity-versioning.md#history) holds |
| 8 | ledger | the package's [ledger](31-trust.md#ledger), a list of records keyed as the ledger table states |
| 9 | line tables | a list of pairs, one per source file of the package holding the first line of a [span](19-nir.md#spans) in part 4: the file's path as spans write it, and a list of pairs, in line order, of each such line's number and its text without its line end |
| 10 | schema trees | a list of pairs, one per exported type implementing `Encode` ([encode class](29-identity-versioning.md#encode-class)) and per [component state](26-components.md#component-state) the package declares: its canonical path and the `mem::wire` encoding, as bytes, of its [schema tree](13-text-encode.md#schema-hashes) |
| 11 | protocols | a list, absent when empty, of one element per `pub` [protocol](26-components.md#protocol-hashes) the package declares: its canonical path, its protocol hash as bytes, and a list of pairs of the name and the operation hash, as bytes, of each of its `pub` operations, in byte order of name |
| 12 | earlier schemas | a list, absent when empty, of one element per type the package declares for which `decode_from` reads a schema hash other than its own ([migrations](13-text-encode.md#migrations)): its canonical path and a list of pairs, one per such schema hash, in byte order: the schema hash, as bytes, and a uvar, 0 when `decode_from` reads it as the type's tree accepts it, 1 when a forward migration converts from it and 2 when an inverse also converts to it |
| 13 | protocol schemas | a list, absent when empty, of pairs, one per protocol of part 11: its canonical path and the `mem::wire` encoding, as bytes, of its [`sys::ProtocolSchema`](26-components.md#protocol-schemas) |

| Entry key | Content |
| --- | --- |
| 1 | the canonical path of the item, or, for a forwarding use, of its replacement |
| 2 | for a forwarding use, the matched old form as its tombstone's normalised form writes it; absent otherwise |
| 3 | the roles, each a uvar, its row's position from 0 in the [role table](29-identity-versioning.md#roles) |
| 4 | the interface hash |
| 5 | the behaviour epoch, a uvar |
| 6 | the relied facts, each a pair of the field's key in the encoding of [digests](19-nir.md#encoding) and the canonical path of the capability or validator, the bound as a digest line writes it for the class, or the empty text for another field; a pair naming the terminates field records reliance on its presence, one naming the class reliance on the class being at most its bound, any other pair reliance on an absence |
| 7 | the method resolutions, each a pair of the method name and the function reference found, as the NIR encoding writes one |
| 8 | the item hash, when the entry records one; absent otherwise |
| 9 | the implementer names, each a text, in byte order |
| 10 | the schema hashes, each as bytes, in byte order |

| Ledger key | Content |
| --- | --- |
| 1 | the canonical path of the item holding the entry |
| 2 | its kind, a uvar, its row's position from 0 in the ledger table |
| 3 | the path, as spans write it, of the file holding its line |
| 4 | its line number |
| 5 | the texts its row says it holds, in the row's order: each premise, reason and `todo` text as its literal's content; each condition in normalised form; a validator's class as `parsing` or `declassifying`; a waiver's threshold as written and its reason as its literal's content; a grant as `device` or `priv` followed by its modules and aliases; a device premise's class as a digest line writes it; an undoer as its canonical path |

- A unit holds its digests and its `example` functions, and the units of [reliance tests](22-testing.md#reliance-tests) are in part 4.

## Sections

The sections record of an artefact holds none of its fields, or exactly fields 1, 4 and 5, which `nan publish --as` writes ([publishing](29-identity-versioning.md#publishing)); keys 2, native cache, and 3, availability, are reserved. A sections record holding key 2 or 3 is an error (`artefact.reserved-section`), and one holding another set of keys is `artefact.malformed`.

| Key | Section | Content |
| --- | --- | --- |
| 1 | signature | the publisher's signature: a record of 1 the principal, 2 its public key, as bytes, and 3 the [signature](31-trust.md#signatures), as bytes, of `nan artefact 1`, the principal, the [key form](31-trust.md#principals) of the public key, and the full forms of the hashes of the code root, of the attestation file and of the provenance section, each followed by LF |
| 4 | certificate | the builder's attestation that the package's dependency closure passed the [release gate](31-trust.md#release-gate) under a toolchain: a record of 1 the principal, 2 its public key, as bytes, 3 the toolchain hash, 4 a list of pairs, one per package of the closure, the package itself included and std excluded, of its package name and code root hash, and 5 the signature, as bytes, of `nan certificate 1` and LF followed by the encoding of the record of fields 1 to 4 |
| 5 | provenance | a record of 1 the author principals, a list of texts, and 2 the package's [lock](29-identity-versioning.md#lock) as bytes, empty when it has none |

An artefact **verifies** when every signature it holds [verifies](31-trust.md#signatures) by the public key beside it: each signed seal's of its seal message, the publisher's, and the builder's, whose certificate names the publisher's principal and key and lists the artefact's code root hash. Its bytes alone decide it, so a device verifies an artefact without the toolchain. A key binds a signature to a principal only for a verifier that gives that principal that key: a package **accepts** the artefact of a release that its lock locks when the artefact verifies, its publisher key is the one its lock line records, none when it records none, its [principals file](31-trust.md#principals) gives its publisher exactly the key the artefact holds, and it gives the principal of each signed seal that key or none, such a seal then counting for nothing more than an unsigned one.

- An artefact of a locked release that the locking package does not accept is an error (`artefact.bad-signature`), and its release is not read: a signature by a principal the package does not trust, by another key under a trusted principal's name, or sections stripped from or added to the release its lock records.

## Host sections

Every image of a host target's [final build](27-program-model.md#final-builds) holds exactly one **host section** named `.nan`: on a Linux target an ELF section of type `SHT_PROGBITS`, with no flags and alignment 1, on a Windows target a PE section of initialised, discardable, readable data, after the sections of its segments and its base relocations, and on a macOS target the section `__nan` of a read-only segment `__NAN` after the segments of its code and data. Its content is a list of bytes, one per package of the final closure, std included, in byte order of package name, each holding that package's artefact. A package checked from source contributes the artefact of its current state, and a release the artefact its local store entry holds, whose attestation file hashes the source tree it was checked from. It also holds exactly one host section holding its **tree hash**, the hash of the encoding of the list of the source tree hashes, as bytes, of the packages of its `.nan` section, in that section's order, each hashed as an [attestation file](#artefacts) hashes a package's files but with the `targets` directive left out of its `package.nan`, so that the final builds of one source tree for each of its targets share it, named `.nan.tree` on a Linux target, `.nantree` on a Windows target, whose section names hold at most 8 bytes, and `__nantree`, after `__nan` in its segment, on a macOS target.

The runtime never reads these sections; a toolchain written in NaN reads its own image's for its [toolchain hash](36-builds.md#toolchain-hash). Images of the machine targets hold no artefact.

## Releases

In a dependency closure, the checked package and each package reached through a path source whose directory holds it ([lock](29-identity-versioning.md#lock)) are checked from source, and std as the toolchain carries it. Every other package is checked from the [source tree](29-identity-versioning.md#local-store) its local store entry holds, by the rules of a package checked from source, none of its diagnostics reported but as this section states. No status, digest, unit or example outcome is read from an artefact: the toolchain's prover decides every obligation site of a release under the release's language version, and every digest is derived across the closure. An artefact only identifies its release, by its code root, and attests it, by its attestation file and sections.

- A store entry whose source tree does not have the source tree hash that its artefact's attestation file records is an error (`artefact.source-mismatch`), and its release is not read. A release whose artefact holds [sections](#sections) is thus checked only from the source tree its publisher signed.

A **release check** checks a locked release whole: each of its items, every obligation site and every [example](21-interpreter.md#example-runs), not only those the checked package reads. A [final build](27-program-model.md#final-builds) release-checks each release of its final closure as it checks that closure, a [test run](22-testing.md#test-runs) each release of the final closure of its test image, and the [release gate](31-trust.md#release-gate) each release of the dependency closure of each package it judges, under each target that package is checked for.

- An error a release check finds is an error (`artefact.recheck-failed`), whose because-chain holds a `diagnostic` reason for each such error, quoting the release's source tree.
- A release check also compares each schema tree that the code root of the release's artefact records with the tree its type has in the closure, and each protocol schema it records with the one its protocol has there, since images carry that artefact. A type or protocol whose two differ is an error (`artefact.recheck-failed`), whose because-chain holds a `note` reason naming it, after the `diagnostic` reasons. The schema hashes that the release's [requires-set](29-identity-versioning.md#requires-sets) records let a reader of code roots alone make the same judgement.

## Lowering

**Lowering** is the translation of NIR to machine code for one target. It runs for each image of a final build and for each process or test image of a [test run](22-testing.md#test-runs); the final closure of a test run is the dependency closure of the tested package together with that of the [platform package](28-stdlib.md#platform-packages) of the run target's descriptor. Lowering reads the units of the final closure, never source, taking for each item the unit of the [target variant](03-packages-modules.md#target-variants) its target matches, and:

1. computes the type layout of every type the image's code uses;
2. resolves every [symbolic field](19-nir.md#symbolic-fields) to its offset in that layout;
3. instantiates each generic item once per [instantiation key](29-identity-versioning.md#instantiation-keys) the image reaches;
4. emits the `body`, `entry`, `closure` and `default` functions of the units in the image's reach ([final builds](27-program-model.md#final-builds), [test items](22-testing.md#test-items)) and every function their kept checks call, with a run-time check for each [obligation site](19-nir.md#obligations) whose status is checked, and never emits a call of an `assume` function; a call of a `requires`, `ensures`, `old`, `decreases`, `predicate`, `invariant` or `where` function whose result feeds only checks that are not kept, or only `assume` instructions, is not emitted, and each such function that a kept check reads, directly or through an `old` value, is emitted;
5. emits the [registry tables](25-registries.md#tables), [compiler stubs](23-low-level.md#compiler-stubs) and [support routines](27-program-model.md#runtime-support) the image needs.

- Lowered code behaves exactly as its NIR does, with the same results, failures, traps, trap reports and bit patterns.
- Lowered code computes on Secret values as [constant-time lowering](15-untrusted.md#constant-time-lowering) states.
- Machine code lowered for one final closure is part of no image of another, except that a [bundle](#bundles) calls the support routines of the kernel it is built against.
- The [stack limits](10-effects-digests.md#stack-limits) check reads the frame sizes lowering reports.

### Type layout

The **type layout** of a final closure gives every type a size and an alignment in bytes. Every alignment is a power of 2 and every size a multiple of its type's alignment. Within one final closure every type has exactly one layout.

The types with a [fixed layout](21-interpreter.md#interpreter-memory) have these layouts on every target, and `Array[T, N]` has its row's layout for every T:

| Type | Size | Alignment | Bytes |
| --- | --- | --- | --- |
| `u8`, `i8`, `bool` | 1 | 1 | the value; `bool` as 0 or 1 |
| `u16`, `i16` | 2 | 2 | the value, least significant byte first |
| `u32`, `i32`, `f32`, `char` | 4 | 4 | the value, least significant byte first; a float as its IEEE bits; a `char` as its scalar value |
| `u64`, `i64`, `usize`, `isize`, `f64` | 8 | 8 | as for 4-byte types |
| `hw::Ptr[T]` | 8 | 8 | the address, as a `u64` |
| integer layout | that of its representation | that of its representation | as [layout values](23-low-level.md#layout-values) state |
| bytes layout `bytes N` | N | 1 | as layout values state |
| `Array[T, N]` | N × the size of T | that of T | element i at byte i × the size of T |

Signed integers are in two's complement. The layout of every other type is part of the [ABI](#abi).

```nan
pub layout Header: bytes 8 le {
    magic: u16 at 0
    lanes: Array[u16, 3] at 2
} Header
```

```nan
pub layout Header: bytes 10 le { // error: layout.uncovered
    magic: u16 at 0
    lanes: Array[u16, 3] at 2
} Header
```

### Niche packing

Lowering represents the values of some enums inside the [niches](04-types.md#niches) of a payload. The **niche count** of a type is the number of its niches that packing uses:

- 254 for `bool`, and 4_293_855_232 for `char`;
- 1 for `Slice[T]`, `SliceMut[T]`, `Str`, `Dyn[I]` and `mem::Box[T]`: the zero address;
- 2^w minus the number of tags for a tags layout whose representation has w bits;
- for any other layout, the largest niche count among its fields of a layout or `Array` type, 0 when it has none;
- for a struct, an array or a payload, the largest niche count among its fields, elements or payload fields, 0 when it has none;
- for a packed enum, the niche count of its payload minus the number of its unit variants;
- 0 for every other type.

An **empty type** is `Unit`, a struct without fields, or a struct or array whose fields or elements all have empty types. A variant whose payload types are all empty counts as a unit variant in this section.

An enum is **packed** when exactly one of its variants has a payload that is not empty, every other variant counts as a unit variant, and that payload's niche count is at least the number of those variants. A packed enum has the size and alignment of its payload, a payload of several fields being a struct of them: the variant with the payload is represented as its payload, and each unit variant as a distinct niche of the payload.

| Type | Size |
| --- | --- |
| `Option[bool]` | 1 |
| `Option[Option[bool]]` | 1 |
| `Option[char]` | 4 |
| `Option[mem::Box[T]]` | the size of `mem::Box[T]` |
| `Result[mem::Box[T], Unit]` | the size of `mem::Box[T]` |
| `Result[Unit, bool]` | 1 |

### ABI

The **ABI** of a final closure is every choice of representation and calling that this chapter leaves open: the layouts of structs, enums that are not packed, views, boxes, function values, closures, `Dyn` values and task frames; field order, padding and tag values; the niche representing each unit variant of a packed enum; how NaN functions pass arguments, results and failures; the encoding of an image's line tables and frame records; the binding of symbols, every symbol name the specification does not fix, and the objects lowering produces. The ABI is unspecified.

Between code of different final closures, the only defined representations are the fixed layouts and the conventions of [foreign fns](23-low-level.md#foreign-functions) and function types with a [convention clause](23-low-level.md#calling-conventions), except that a kernel and the bundles built against its interface share the kernel's ABI, which its toolchain and the code roots of their common packages fix.

## Interface files

A kernel that exports its load ABI ([loading](24-kernel.md#loading)) has an **interface file**, `<package>.nlif`, which its final build writes beside its image. Its bytes, in the forms of the canonical NIR encoding, are the magic `4E 4C 49 46`, the format version 1 as a uvar, then a record with exactly these keys:

| Key | Content |
| --- | --- |
| 1 | the toolchain hash for language 1 of the toolchain that built the kernel, as its 33 bytes |
| 2 | the kernel's target, as a text |
| 3 | a list of pairs, one per package of its final closure, std included, in byte order of name: the name and the code root hash |
| 4 | its **exports**, a list of texts: the names of the runtime state, the line tables, the support routines lowered code calls, the runtime data lowered code reaches, and the table record of each loaded registry of its final closure, in byte order of canonical path, which the kernel's image lays out in this order |
| 5 | the `stack N` its interrupt stacks hold for an interrupt fn: the largest among the interrupt fns of its final closure, a uvar |
| 6 | the name of the [codegen level](27-program-model.md#codegen-levels) its final build used, as a text, empty for the base instruction set |

The **interface hash** of a kernel is the hash of its interface file's bytes, which its image holds.

## Bundles

A **bundle** is the `.nbun` file that `nan build <package> --against <interface file>`, or the [final build](27-program-model.md#final-builds) of a nanos program, writes into `.nan/images/<target>/`, for the target the interface file names, or for a nanos program for the nanos target of that target's architecture. Its **bundle build** lowers the contributions to loaded registries that the package admits as the judging root and that packages outside the kernel's final closure make, with every function their values reach, at the codegen level of the interface file's part 6. Registries that are not loaded have the tables of the package's own dependency closure.

- The bundle build of a nanos program lowers its **job entry**, which [`nanos::run`](14-authority.md#jobs) calls: it decodes the job's input, runs the entry function, and encodes its result, renders its failure or reports its cancellation, through the job adapters of `nanos`. The entry function's `limits stack N`, when it states one, bounds the job entry's stack use, the adapter's and the extended state's included ([floating point](24-kernel.md#floating-point)), reported on the entry function's head; otherwise the job's stack [grows](17-suspension-io.md#grown-stacks).
- The bundle build of a nanos program listing component entries lowers, for each, its **component entry**, which [`nanos::hold`](14-authority.md#component-instances) and `nanos::hold_isolated` call: it runs the instance task through the component adapter of `nanos`, on a stack that grows.

- A bundle build checks the package's dependency closure and release-checks its releases as a final build does. It is an error (`target.bundle-interface`), reported on the package's `package` line with a `note` reason, when the interface file cannot be read or does not decode, when it records another toolchain hash or a target the package does not declare, when a package of the closure has another code root than the interface file records under its name, when an interrupt fn of a package outside the kernel's final closure states a larger `stack N` than the file's part 5, when the bundle's code reaches a support routine or runtime data the kernel does not export, and when a nanos program's closure contributes to a loaded registry an entry with a function field whose parameter, result or failure type holds a float, which kernel code passes otherwise than nanos code does, or with one whose type states `notrap` and whose function holds a float or lanes, in its code or in what it calls, since a [policy hook](24-kernel.md#scheduling) calling it owns no extended state.
- A `stack N` of the type of a loaded registry's function field demands `N` less 1 KiB, or less 256 bytes where the type states `notrap`, of each function a contribution names for it, and in the kernel's final build of the field's [fallback](25-registries.md#loaded-registries), the rest left to its gate, reported at the contribution, and demands `N` of the gate in the kernel's final build, reported at the registry.
- The [user-mode runtime](24-kernel.md#isolated-spaces) a kernel's final build holds is an unsigned bundle built against the kernel's own interface file, imports none, and whose job entry is the runtime's start, with the stack that start runs on.
- A [test image](22-testing.md#emulator-runs) of a nanos target is an unsigned bundle of the same form against no interface file, which imports and exports nothing and holds the support routines its runs need, lowered for user mode; its runtime's start takes the address of the start record of a [test run](14-authority.md#jobs) in place of a job's.
- A bundle build also writes `<package>.narts` beside the bundle: the artefacts of the bundle's final closure, std included, as the content of a [host section](#host-sections) `.nan` holds them; and `<package>.ntree`, their tree hash, as the host section `.nan.tree` holds it.
- `nan build --as <principal>` signs the bundle with the principal's secret key, as [publishing](29-identity-versioning.md#publishing) signs an artefact, failing as publishing does when the user directory lacks it.

Its bytes, in the forms of the canonical NIR encoding, are the magic `4E 42 55 4E`, the format version 1 as a uvar, its **body** as bytes, then its **sections**: a record holding no field, or exactly field 1, the signature, a record of 1 the public key and 2 the [signature](31-trust.md#signatures), as bytes, of every byte of the bundle before its sections. The body is a record with these keys:

| Key | Content |
| --- | --- |
| 1 | the interface hash of the kernel, as its 33 bytes, or no byte for a test image |
| 2 | the bytes of the image, laid out from offset 0: its code, then its read-only data, then its writable data, each part from a 4 KiB boundary |
| 3 | the bytes the image occupies in memory, those past part 2 being zeros, a uvar |
| 4 | the base relocations, absent when there are none: the offset of each word to which loading adds the image's address, a list of uvars |
| 5 | the imports, absent when there are none: pairs of the offset of a word and the index of the export whose address loading writes into it |
| 6 | the offset of the image's line tables, a uvar |
| 7 | the contributions, absent when there are none, in byte order of canonical path: each a record of 1 the export index of its registry's table record, 2 the offset and 3 the size of its entry, 4 its key field and 5 its unique fields, absent when there are none, as pairs of an offset in the entry and a form, and 6 the offsets in the entry of its function fields, absent when there are none; a form is 0 for `Str`, 256 plus `N` for `text::Fixed[N]` and otherwise the integer's width in bytes, plus 128 when it is signed |
| 8 | the offsets in the image of its read-only data and of its writable data, a pair of uvars |
| 9 | for a nanos program whose entry is `main`, the offset of its job entry and the bytes of stack its task needs, a pair of uvars |
| 10 | for a nanos program listing component entries, a list of them in byte order of name: each its name as a text, then the offset of its entry and the bytes of stack its task needs as uvars, then the `mem::wire` encoding of the `sys::ProtocolSchema` of the protocol its component serves, as bytes |
| 11 | for a user-mode runtime, for each export of the interface, the offset of its definition plus one, or 0 where it defines none, a list of uvars, empty for a test image |
| 12 | for a user-mode runtime or a test image, the bytes of the boot area it runs over, a uvar |

- Words are 8 bytes, least significant byte first. The encoding of the image's code and line tables belongs to the kernel's ABI.

```nan
// file: kernel/package.nan
//! A kernel exporting its load ABI.

package kernel {
    language 1
    targets x86_64-bare
    entry main
} kernel

// file: kernel/kernel.nan
//! Entry of the kernel.

fn main(take k: boot::Kernel) -> Never limits stack 16_384 {
    discard k.loader()
    loop {
    }
} main

// file: hello/package.nan
//! A job.

package hello {
    language 1
    targets x86_64-nanos
    entry main
} hello

// file: hello/hello.nan
//! Entry of the job.

fn main(take world: nanos::World, take input: u32) -> u64 fails task::Cancelled uses wait {
    world.log.info("hello", value: input)
    return u64.widen(input) * 2
} main
```

```text
$ nan build kernel
ok build kernel: files 3, errors 0, incomplete 0
wrote .nan/images/x86_64-bare/kernel.elf
wrote .nan/images/x86_64-bare/kernel.narts
wrote .nan/images/x86_64-bare/kernel.nlif
ok build kernel: files 3, errors 0, incomplete 0
$ nan build hello --against .nan/images/x86_64-bare/kernel.nlif
ok build hello --against .nan/images/x86_64-bare/kernel.nlif: files 3, errors 0, incomplete 0
wrote .nan/images/x86_64-nanos/hello.narts
wrote .nan/images/x86_64-nanos/hello.nbun
wrote .nan/images/x86_64-nanos/hello.ntree
ok build hello --against .nan/images/x86_64-bare/kernel.nlif: files 3, errors 0, incomplete 0
$ nan build
ok build .: files 6, errors 0, incomplete 0
wrote .nan/images/x86_64-bare/kernel.elf
wrote .nan/images/x86_64-bare/kernel.narts
wrote .nan/images/x86_64-bare/kernel.nlif
wrote .nan/images/x86_64-nanos/hello.narts
wrote .nan/images/x86_64-nanos/hello.nbun
wrote .nan/images/x86_64-nanos/hello.ntree
ok build .: files 6, errors 0, incomplete 0
```

A nanos program adds entries to the loaded registries of the kernel it is built against, its function fields entered as the [floating point](24-kernel.md#floating-point) rules state, unless one of them would pass a float, or compute in floats where its type states `notrap`:

```nan
// file: meters/package.nan
//! The scalers, gauges and ceilings a kernel holds and its bundles add.

package meters {
    language 1
    targets x86_64-bare, x86_64-nanos
} meters

// file: meters/meters.nan
//! The tables of scalers, gauges and ceilings, keyed by id.

/// A scaler: its id and the value it scales a value to.
pub closed struct Scaler {
    pub id: u32
    pub scale: fn(value: u32) -> u32 limits stack 16_384
} Scaler

pub loaded registry scalers: Scaler keyed by id

/// A gauge: its id and the reading it gives a level.
pub closed struct Gauge {
    pub id: u32
    pub read: fn(level: f64) -> u32 limits stack 16_384
} Gauge

pub loaded registry gauges: Gauge keyed by id

/// A ceiling: its id and whether it allows a value.
pub closed struct Ceiling {
    pub id: u32
    pub allows: fn(value: u32) -> bool limits notrap, terminates, noalloc, stack 1_024
} Ceiling

pub loaded registry ceilings: Ceiling keyed by id

// file: kernel/package.nan
//! A kernel exporting its load ABI.

package kernel {
    language 1
    targets x86_64-bare
    entry main
    dep meters "../meters"
} kernel

// file: kernel/kernel.nan
//! Entry of the kernel.

fn main(take k: boot::Kernel) -> Never limits stack 16_384 {
    discard k.loader()
    discard meters::scalers
    discard meters::gauges
    discard meters::ceilings
    loop {
    }
} main

contribute meters::ceilings unlimited = meters::Ceiling(id: 0, allows: any)

fn any(value: u32) -> bool {
    return true
} any

// file: scaled/package.nan
//! A job adding a meter.

package scaled {
    language 1
    targets x86_64-nanos
    entry main
    dep meters "../meters"
} scaled

// file: scaled/scaled.nan
//! Scaler 1, halving through floats, and a job.

contribute meters::scalers halving = meters::Scaler(id: 1, scale: halve)

fn halve(value: u32) -> u32 {
    return u32.fit(f64.widen(value) * 0.5)
} halve

fn main(take world: nanos::World, take input: u32) -> u32 fails task::Cancelled uses wait {
    world.log.info("scaled", value: input)
    return input
} main

// file: gauged/package.nan
//! A job adding a meter.

package gauged {
    language 1
    targets x86_64-nanos
    entry main
    dep meters "../meters"
} gauged

// file: gauged/gauged.nan
//! Gauge 1, doubling a level, and a job.

contribute meters::gauges doubling = meters::Gauge(id: 1, read: double)

fn double(level: f64) -> u32 {
    return u32.fit(level * 2.0)
} double

fn main(take world: nanos::World, take input: u32) -> u32 fails task::Cancelled uses wait {
    world.log.info("gauged", value: input)
    return input
} main

// file: limited/package.nan
//! A job adding a meter.

package limited {
    language 1
    targets x86_64-nanos
    entry main
    dep meters "../meters"
} limited

// file: limited/limited.nan
//! Ceiling 1, comparing floats, and a job.

contribute meters::ceilings halving = meters::Ceiling(id: 1, allows: below)

fn below(value: u32) -> bool {
    return f64.widen(value) < 0.5
} below

fn main(take world: nanos::World, take input: u32) -> u32 fails task::Cancelled uses wait {
    world.log.info("limited", value: input)
    return input
} main
```

```text
$ nan build kernel
ok build kernel: files 3, errors 0, incomplete 0
wrote .nan/images/x86_64-bare/kernel.elf
wrote .nan/images/x86_64-bare/kernel.narts
wrote .nan/images/x86_64-bare/kernel.nlif
ok build kernel: files 3, errors 0, incomplete 0
$ nan build scaled --against .nan/images/x86_64-bare/kernel.nlif
ok build scaled --against .nan/images/x86_64-bare/kernel.nlif: files 3, errors 0, incomplete 0
wrote .nan/images/x86_64-nanos/scaled.narts
wrote .nan/images/x86_64-nanos/scaled.nbun
wrote .nan/images/x86_64-nanos/scaled.ntree
ok build scaled --against .nan/images/x86_64-bare/kernel.nlif: files 3, errors 0, incomplete 0
$ nan build gauged --against .nan/images/x86_64-bare/kernel.nlif
failed build gauged --against .nan/images/x86_64-bare/kernel.nlif: files 0, errors 1, incomplete 0
error target.bundle-interface gauged/package.nan:3 gauged
    package gauged {
    because note - - the entries it adds to meters::gauges pass a float through read
failed build gauged --against .nan/images/x86_64-bare/kernel.nlif: files 0, errors 1, incomplete 0
$ nan build limited --against .nan/images/x86_64-bare/kernel.nlif
failed build limited --against .nan/images/x86_64-bare/kernel.nlif: files 0, errors 1, incomplete 0
error target.bundle-interface limited/package.nan:3 limited
    package limited {
    because note - - limited::halving uses floats or lanes through allows
failed build limited --against .nan/images/x86_64-bare/kernel.nlif: files 0, errors 1, incomplete 0
```

## Host symbol names

In machine code lowered for a host target, each lowered function, each const item placed in memory and each registry table has a **host symbol name** in the symbol table of the object holding it. The name is the concatenation of:

1. `_N`;
2. the package name, preceded by its length in decimal;
3. `_` and the **code root prefix**: the first 12 characters of the [checksummed base32](29-identity-versioning.md#hash-values) of the 32 digest bytes of the package's code root hash;
4. `_`, each segment of the item's [canonical path](29-identity-versioning.md#canonical-paths) after the package name preceded by its length in decimal, a segment that follows `.` also preceded by `D` before its length, then `E`; a segment `impl[T: I]` is written `I` followed by the nested forms of the canonical paths of T and I, a **nested form** being `N`, the package name preceded by its length, each later segment as this step writes it, and `E`;
5. for a NIR function of a role other than `body`, `F`, the role's word preceded by its length, and the function's index in decimal, 0 for a role without an index;
6. for code of an instantiation, `_` and the first 16 characters of the checksummed base32 of the 32 digest bytes of its instantiation key.

| Lowered entity | Host symbol name |
| --- | --- |
| `ring::Ring.pop` instantiated with `u8` and `256` | `_N4ring_<C>_4RingD3popE_<I>` |
| the closure of index 0 in `linkmon::main` | `_N7linkmon_<C>_4mainEF7closure0` |
| the checking entry of `stats::percent_of` | `_N5stats_<C>_10percent_ofEF5entry0` |
| `meter::impl[core::u64: meter::Weighted].weight` | `_N5meter_<C>_IN4core3u64EN5meter8WeightedED6weightE` |

In the table, `<C>` stands for the package's code root prefix and `<I>` for the 16 characters of the instantiation.

- The program entry seam has the symbol `main`, which the C library's start-up code calls. The symbols of the other compiler stubs and of support routines start with `_NS`.
- Two distinct entities lowered for one image or process with the same host symbol name are an error (`artefact.symbol-collision`), reported on the `package` line of the final-link root or tested package, quoting both entities.

## Diagnostics

| Code | Class | Rule |
| --- | --- | --- |
| `artefact.bad-signature` | error | [Sections](#sections) |
| `artefact.malformed` | error | [Artefacts](#artefacts), [Sections](#sections) |
| `artefact.recheck-failed` | error | [Releases](#releases) |
| `artefact.reserved-section` | error | [Sections](#sections) |
| `artefact.root-mismatch` | error | [Artefacts](#artefacts) |
| `artefact.source-mismatch` | error | [Releases](#releases) |
| `artefact.symbol-collision` | error | [Host symbol names](#host-symbol-names) |
| `artefact.version-unsupported` | error | [Artefacts](#artefacts) |
| `target.bundle-interface` | error | [Bundles](#bundles) |

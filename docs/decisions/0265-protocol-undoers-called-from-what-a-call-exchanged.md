# 0265. Protocol undoers called from what a call exchanged

Status: accepted

## Context

An `undo` clause on a protocol's operation claims that another operation puts back what it changes ([0083](0083-reversibility-classes.md)). A kernel carrying out calls to components it loaded knows their protocols by their schemas alone and keeps the bytes of each call and reply. The schema told nothing of the claim, and the claim did not say from which values the undoer is called, so a kernel could not undo what it delivered.

## Decision

- **An operation's schema names its undoer.** It is no part of the operation hash: a claim changes nothing of what an operation exchanges, so a release adding or dropping one still serves its peers.
- **The undoer's parameters are the undone operation's, by name and type, or `result`,** the value it returned. The checker refuses any other, so a holder of a call's encodings builds the undoer's call from the schema and the names alone, without running code of the component.

Alternative rejected:

- **Naming the source of each argument in the clause,** as in `undo close(ticket: result)`: it adds a grammar and a part of the schema for what a parameter's name already says.

## Consequences

- An undoer that needs a value the undone operation neither takes nor returns has that operation return it.
- The code root of every package declaring a `pub` protocol changes with this release of the toolchain, so that such releases are published again.

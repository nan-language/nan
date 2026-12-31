# 0259. Locks know the domain that reaches them

Status: accepted

## Context

Storage that tasks of several domains reach passes what a nested domain's task leaves in it to the innermost domain reaching it, which a channel, a cown and a shared value find in the reach their record holds ([0023](0023-host-runtime-and-domain-ownership.md)). A spin lock, an interrupt-shared device, a per-CPU value and a signal had no reach: a value left in one was freed with the domain whose task left it. Their operations cannot trap, allocate or suspend, run with maskable interrupts disabled, and interrupt fns take the same locks.

## Decision

- **Such storage holds its reach beside its lock word, and the domain its value is within.** Only a value that may move between domains pays for the two words.
- **A holder passes the value to the reach before it lets the lock go**, when it runs in another domain or serves an interrupt. A task of the reach's own domain, the common case, compares two words.
- **Widening the reach never waits for the lock**, whose holder may be the running CPU. When the lock is free the widening moves the value; otherwise its holder sees the wider reach as it lets go, and moves it.
- **A group of handles whose holding cannot be drawn goes without one.** A trap would leave the lock held; without a holding the handles only outlive the domain that owned them.

Alternatives rejected:

- **Refusing in the checker a value that occupies memory:** locks could keep neither lists nor senders, even in a program without nested domains.
- **Finding the reach from the chunk the storage lies in:** a lock may lie on a stack, in the anchor or in a chunk shared by several domains.

## Consequences

- A `with` run by a nested domain walks the whole value at its end, with maskable interrupts disabled, whatever its body changed.
- A stack limit on a function that takes such a lock counts the move of the value's type.

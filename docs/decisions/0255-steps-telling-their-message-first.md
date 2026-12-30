# 0255. Steps telling their message first

Status: accepted

## Context

A trap in a handler abandons the domain of the task that stepped its component, and with it what the step would have given. A holder that keeps dead letters or a recording needs the message whose handler trapped, which it knows only when it posted that message itself. A message waiting in the intake leaves it when its poster is cancelled, on another task or CPU than the holder's.

## Decision

- **A step tells what it took before it runs the handler.** `Stepper.step_told` calls a function of its holder with what the step handles and the message.
- **That function may wait,** so that the holder sends the message out of the domain before the handler runs.
- **It gives the message itself, not its encoding:** one operation serves every message type, and a protocol's holder encodes the message with `Wire.encode_any` when it needs to.
- **Its failure does not hold the handler back.** The message has left the intake and its post has returned, so that nothing could take it back.
- **`Instance.step_encoded` writes the message for its holder and runs the handler once the holder has it,** in the kernel's space as in an isolated one, whose channel would otherwise end with the instance before the kernel reads it.

Alternatives rejected:

- **An operation telling the message the next step handles:** a post withdrawn between the two makes the step handle another.
- **A second operation of `Instance` beside `step_encoded`:** both would give the same message, one of them too late when the handler traps.

## Consequences

- An encoded step of an instance costs a second exchange between its holder and its task.

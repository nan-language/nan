# 0248. Networks of jobs in isolated spaces

Status: accepted

## Context

NaN OS gives every job a network, its egress gate, which a kernel serves through `Net.served` ([0126](0126-kernel-served-files-and-networks.md)). The world of a job or instance in an isolated space held a denied one: a space reaches its kernel through system calls, during which its thread runs nothing else, while an `accept` or a `read` may wait for as long as a peer likes, with other tasks of the job, and other jobs of the space, to run meanwhile. A file system has no such operation and is served by system calls that hold the thread. A waiting `call` of a crossing kind already left the thread free, by a system call and an order for a job ([0227](0227-services-of-each-job-and-instance-of-a-space.md)) and by the first channel of its link for an instance, but a task of the space cancelled during one left the kernel's operation running unheard. An unheard `read` or `accept` loses the bytes or the connection it ends with. `sys::net::Conn` is linear, so no shared storage holds one.

## Decision

- **`Services` holds a `sys::Net`,** one more entry of the table for each job and instance. The world holds a stale network when the kernel's is stale as the job starts.
- **An operation of the network goes to the kernel as a job's waiting `call` does,** by a system call that returns at once and an order bringing its result, for jobs and instances alike. An instance's waiting `call` takes that path too instead of its link's first channel, so that one path serves every operation a space waits for but the calls through ports.
- **A cancelled task has the kernel cancel its operation, and goes on once the operation has ended,** with its result when it has one. Nothing that a peer sent or connected is lost, and no operation outlives the call that made it.
- **The kernel holds the listeners and connections, by number.** A listener rests in a map of the job's domain of kernel work; a connection belongs to a task of that domain, which serves the operations the space asks of it one after another. Both go back to the kernel's network when that domain ends, whatever the space did.
- **A read or write moves at most 64 KiB,** as an order carries its bytes.

Alternatives rejected:

- **System calls that hold the thread, as for files:** a job accepting would stop the space, itself included, and a job connecting to its own listener would never end.
- **Dropping the wait of a cancelled task and discarding the kernel's late result:** a `read` given up after a deadline would lose the bytes that came with it, which a connection of the shared space or of a host does not.
- **Connections in rings the kernel maps into the space:** no copy through an order, but two frames per connection and a protocol of their own, for throughput no program has asked for.

## Consequences

- An open connection costs the kernel a task, and its operation under way another, charged to the job's executor.
- A task of a space cancelled during a waiting `call` or network operation waits for the kernel's service to end it, so a service that ignores cancellation holds up the job's end.
- Each job or instance takes seven entries of its isolation's table besides its link's channels.

# ADR 0049: Deliver a command's output as the guest produces it

## Status

Proposed.

## Context

The guest agent has always sent a command's output as authenticated chunks while the command runs.
Every layer above it collected those chunks and returned them when the command ended.
The runner's `exec/stream` route therefore sent its `stdout` and `stderr` events at the end, with comments in between, and said so: "when the facade gains incremental output, the same events arrive as the guest produces them".
A caller watching a long build or an interactive tool saw nothing until it finished.

## Decision

1. The guest-control host owner gains `execute_streaming`, which hands each authenticated chunk, already checked against the output allowance, to a callback.
   `execute` is the same loop with a callback that does nothing, so a streaming caller and a buffering caller observe one command and one set of accounting checks.
2. The vmm session and worker report each chunk as a response on the channel the final response uses, so a reply can never be attributed to the wrong command.
3. A jailed worker gets a request word of its own, `execute_stream`.
   It answers with any number of `chunk <stream> <hex>` packets and then the one final `executed` or `failure` reply, which is the only request with more than one reply.
   A worker that predates it refuses the word with one `rejected` packet before any chunk, which the supervisor reads as the command having been turned down.
4. A resident machine host gets a `ExecuteStreaming` call of its own, answered with `Chunk` lines and then one `StreamEnded` line that names the byte counts instead of repeating the bytes.
5. Every receiving side checks the chunks against the command's output allowance as they arrive and against the final byte counts, and treats a disagreement as an uncertain exchange: the handle is poisoned exactly as an uncertain buffered command poisons it.
6. `Backend::execute_streaming` has a default that runs the command to its end and replays the retained output in bounded chunks, so every backend answers a streaming request and only the KVM backend streams.
   `Engine::execute_machine_streaming` is `execute_machine` with the sink passed through, so admission, the receipt and the durable record are unchanged and a streamed command has the same idempotency.
   A replayed operation runs nothing and delivers no chunks.
7. The runner's `exec/stream` route forwards each chunk as an SSE event.
   Text events never cut a character in half: an incomplete trailing sequence is held until the next chunk completes it.
   A command with no output on a stream sends no event for that stream, where it used to send one empty event.
   A reader that leaves does not stop the command or its paperwork.

## Consequences

- Chunks reach the caller before the command has been validated and receipted, so a caller that must not act on unverified output waits for the final event.
- A slow reader does not hold up the guest exchange, which has a deadline of its own.
  The process that owns the machine reads the guest on and holds what the reader has not taken yet, at most the command's output allowance and a few bytes for each change between the two streams.
  As first built it held every chunk as a message of its own, about 72 bytes for a chunk of one byte, and this record said that a slow reader applied backpressure to the guest; a review found both by reading.
  A reader that falls behind therefore gets several chunks of one stream as one piece, never longer than a chunk may be, and still in the order the guest sent them.
- The time a slow reader is waited for is bounded over the whole stream and not by the command's own deadline.
  A machine host gives up a caller that has kept it waiting for two and a half minutes over all the lines of one stream's output together: it closes the connection without a `StreamEnded` line, and the command runs on to its own end.
  The runner stops waiting for its own reader after two minutes, counted over the stream in the same way ([ADR 0112](0112-runner-streams-journal-feed-and-intake-bounds.md)), so the runner is not given up for a slow reader: it reads the command's result, the machine is kept, and the stream ends as that record says.
  A runner built before that limit waits for its reader without one, so after a rollback of the runner beside machine hosts of this build, a reader that holds one stream for more than two and a half minutes in total has the runner given up: the command counts as unobserved and the sandbox is ended.
  This was read from the code and not run with two builds.
  As first built, both limits started again with every event or line, so a reader that took each one just in time held a finished command, and every destroy of its sandbox, for hours.
  The time a reader takes is not counted against the command: a host that waited for one past the command's own end still reads the answer its worker had ready, and keeps the machine.
- The loopback `commands` route and the buffered runner `exec` route are unchanged.
- The control protocols grow by one request word and one call variant each, with older peers refusing them.

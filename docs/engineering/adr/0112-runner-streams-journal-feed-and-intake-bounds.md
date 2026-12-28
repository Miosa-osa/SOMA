# 0112 - How a runner stream ends, what its journal drops, when its feed refuses creates, and what its intake holds

Status: Proposed

## Context

The public runner changed several things a client or the control plane can observe, in the same rounds as [ADR 0116](0116-runner-project-scope-and-lifetime-ledger.md), and none had a record.
ADR 0116 keeps the project scope, the lifetime ledger and the hard deadline.
This record keeps the rest.

## Decision

### How a command stream ends

`crates/soma-api/src/runner/service/stream.rs` holds the rule for `POST /api/v1/sandboxes/{id}/exec/stream`.

- A reader that keeps the stream waiting for the stall limit of 120 seconds, counted over all of its events together, loses the output produced from then on.
  Only time in which the stream's buffer is full counts, so a command that is silent for long costs its reader nothing.
  What the reader has taken gives none of that time back, unlike a download's below, because a machine's host gives a caller up that has kept it waiting for 150 seconds over one stream, and the sandbox is then lost ([ADR 0049](0049-incremental-command-output.md)).
  A command writes at most 1 MiB of output on the runner, so a client must take about 9 KiB/s of a command that writes all of it at once.
  As first built, every event had that limit for itself, and a reader that took each one just in time held a finished command for hours.
- Such a stream no longer ends with `exit`.
  It ends with `event: error` carrying `408 STREAM_OUTPUT_DROPPED`, not retryable, with the command's exit code in `details.exit_code`, or with no closing event when the reader is still not reading.
- The journal entry of such a stream has status 408 and still records the exit code.
  Before, it had status 200.
- A client that closes the stream before the command ends is not a stalled reader.
  The command runs on, and its journal entry has status 200 with the command's exit code.

### What the journal drops

`crates/soma-api/src/runner/journal.rs` holds the rule.
At most 262,144 entries wait for the journal's writer.
An entry beyond that is dropped and counted, and the writer reports the count.
The queue grows only while the disk refuses writes, so this bounds what a full disk costs the runner in memory, and it loses lines of usage for as long as the disk stays full.

### What the journal says of a create nobody waited for

A create whose client goes away before the answer writes its `create` line all the same, when the work it was waiting for ends.
The code is in `crates/soma-api/src/runner/service/create/`, and the line has the status the answer would have had.

- A client that goes away once the machine is up, for example while the command of a create with `run` is running, leaves a sandbox that lives its normal lifetime, and the line has status 201 with the sandbox's id.
- A client that goes away while the launch of such a create is under way leaves no sandbox: the machine is taken down when it comes up, and the line has status 503.
  Its place under its tenant's concurrent share is given back when the launch has ended and the machine has been asked to end.
  As this was first written, the place came back as the client left while the launch went on, so a tenant that reset its creates had more machines building at once than its share.
  When that destroy fails, the runner writes it to its log and every later sweep asks again: until one succeeds the machine is in no listing and counted against no tenant, and a restarted runner recovers it under its tenant.
  As first built it was asked to end once and left for its host to end after 30 idle minutes, which a machine of the runner no longer is ([ADR 0102](0102-required-preparation-refusals-and-keep-alive-on-relaunch.md)).
- A create sent with `wait_ready` false waits only for its launch to begin, and a client that goes away in that wait leaves a sandbox, so the line has status 201 unless the launch could not begin.

Before, none of these wrote a line, so a sandbox could be used and ended with no `create` in the journal.

A fork that makes a sandbox writes a `create` line for it with status 201, whether or not it is answered.
As this was first written a fork wrote none, so a forked sandbox ran uncounted.
The same fork sent again while the runner holds that sandbox writes no second line, and a restore writes none.

### What a create line says of the size

A `create` line that got as far as a launch carries `cpu_count`, `memory_mb` and `disk_mb`, the size the launch asked for.
A line without them is from an earlier build or a create refused before that, and a reader charges it as it did before.
A later resize, pause or resume is on no line: a new `kind` can only be written once the control plane is known to accept it, because a line it cannot store stops the lines behind it.

### Which journal the shipper sends first

The journals of earlier runs ship before the one being written, whatever their names say.
A journal is named by the clock, so one opened after the clock was set back is named before the ones that came first.
As first built the first name was sent first, and since the journal being written is never finished, the earlier lines then waited for the next restart.

### What the shipper does past a gap

A journal line that carried an offset and was skipped as unreadable leaves a gap the ingest protocol cannot declare.
Every batch after it is acknowledged below its first offset, the shipper treats that as a failed delivery and backs off, and its log line names a skipped line as a possible cause.
The lines after the gap do not ship until someone deals with it by hand.
This is a known limit, stated on `shipper::stalled`.

### When the feed refuses creates

`crates/soma-api/src/runner/key_follow.rs` holds the rule, which is one invariant.
The live key table is current up to the last moment every line since a completed snapshot was known to have been understood in order.

- A heartbeat moves that moment forward, and the end of a snapshot moves it to where the snapshot began.
  No other line does, because a change read from a backlog, or into a snapshot that is still open, says nothing of the changes behind it.
  As first built every line did, so a connection that kept dropping inside a snapshot made the table look fresh for good, with a revoked key still in it.
  This relies on the control plane sending its heartbeat every 5 seconds whether or not it has other lines to send.
- A line that cannot be used, because it cannot be read, is refused or has a `seq` that is not above the last one, puts the table in doubt.
  The moment then stands still until a full snapshot has ended, and the runner asks for one with `after=0`.
  A heartbeat that cannot be read, and an event of a kind the runner does not know, change nothing: they neither make the table current nor put it in doubt.
  So a control plane whose heartbeats all lack a usable `seq` has its creates refused once `feed_stale_after_seconds` is over.
- Every create, restore and fork on the runner is answered `503 feed_stale`, for every tenant, before a first snapshot has ended, once the table has not been current for `feed_stale_after_seconds` (15 minutes by default), and from the moment a snapshot is asked for over a lost line until it has ended.
- A `key_revoke` whose `key_hash` can be read is applied at once to the live table and to a snapshot being read, whatever else is wrong with its line, its `seq` included.
  As first built one whose `seq` was not above the last was dropped and never asked for again.
- A `key_revoke` whose key cannot be read, and outside a snapshot a `tenant_policy` or `key_upsert` that cannot be used, a `seq` that is not above the last one included, may leave withdrawn access in force, so they make the runner ask at once.
  Any other lost line makes it ask at most once a minute, because a control plane that keeps sending one would otherwise cost a snapshot, and refused creates, each time.
  The first line after the minute, a heartbeat included, brings about one that had to wait, so a revoke lost in a line that names nothing can go unnoticed for about a minute.
  Startup counts as asking, because the first connection asks for everything.
- A line whose `seq` goes backwards, or that runs past 64 KiB without an end, also ends the connection.
- A snapshot replaces the live table whole, or is given up and changes nothing.
  It is given up when its connection ends, when a line that names itself the beginning or the end of a snapshot cannot be used, and when it has lost a line that names nothing and is still open five minutes after it began.
  Every connection after that asks for everything until a snapshot has ended, because what the snapshot held has reached no table; the runner waits up to 5 seconds before each such connection.
- Inside a snapshot a `tenant_policy` or `key_upsert` that cannot be used takes the tenant or key it names out of the table being built, also when the snapshot listed it before, and so refuses it.
  As first built the earlier record stayed, and it could be the wider one.
- A key the table does not hold is answered `401` only once a snapshot has ended, and `503 feed_stale` before that.
  As first built a change that landed on the table first was enough, so after a lost `snapshot_begin` at startup valid keys were answered `401`.

Known limits, each following from a line that names nothing, or from a stream that hides a fault:

- The end of a snapshot settles a line inside it that names nothing, or names a `key_upsert` or `tenant_policy` but no key or tenant, because a line that is part of every snapshot would otherwise cost one each minute.
  A revoke or a narrower record lost that way stays lost until the next snapshot, if the snapshot listed the key.
  So does a `snapshot_begin` lost that way while an earlier snapshot was still open, and the two are then read as one.
- After an end lost that way, a suspension or a new limit takes up to five minutes and one more snapshot to come into force.
- A control plane that needs more than five minutes for a snapshot, and has a line that names nothing in each, never completes one, and creates stay refused.
  So does one with a line past 64 KiB in each.
- A control plane that starts its numbering again without a snapshot, and passes the runner's last `seq` before the runner reads a line of the new numbering, skips the lines between, and nothing in the stream shows it.

One bad line for one tenant therefore stops creates for all tenants until the control plane has sent a whole snapshot again.

### What one connection, one key and one tenant make the runner hold

What a client makes this process hold is bounded from its first byte until the last byte of its answer has been acknowledged, written to its connection or dropped, whatever the HTTP version, and whether the body or the answer is whole or streamed; and an answer whose client keeps the pace given below arrives whole.
Everything a connection can hold before a key is known is bounded for that connection, and everything held for a key is bounded for its tenant or for its connection.
These are the places that hold bytes whose number a client chooses, and what bounds each.

| What is held | Bound |
| --- | --- |
| A header block | 16 KiB decoded for HTTP/2 and HTTP/3; the 64 KiB read buffer for HTTP/1.1 |
| Received HTTP/2 data that nothing has read | 4 MiB for a stream and 8 MiB for a connection, its flow control windows |
| Received QUIC stream data that nothing has read, on any stream | 256 KiB for a connection until a request on it has shown an admitted key, and 8 MiB from then on |
| An HTTP/3 frame other than DATA | 16 KiB, one for each stream, within the stream limits |
| A body read whole | 256 MiB for all tenants and 64 MiB for one, charged as it arrives |
| That body as a JSON document | 16,384 values and the length of its text, for as long as it is being read |
| A streamed upload | 256 MiB for all tenants and 64 MiB for one, in a budget of its own, charged as it arrives; beyond that four pieces, and less than one delimiter or one header block of 16 KiB in the multipart reader, for each call that holds a place |
| An answer that is ready, until the transport has let it go | its tenant's two shares of 128 MiB of unread answers, below |
| The pieces of a download and the frames of a forwarded answer | the share its answer counts in, half of which they may read ahead into, and 256 KiB for each stream beyond that |
| The events of a command stream | the same, with 4 MiB for each stream beyond that |
| Every allocation of the three rows above, beside its bytes | 1 KiB, counted in the same share |
| An answer's headers | about 1 KiB for a stream, within the stream limits; over HTTP/3 they wait no longer than a piece of the answer does |
| Bytes `hyper` has copied to write them | about 64 KiB and one piece of 64 KiB for an HTTP/1.1 connection |
| Unread bytes of a forwarded answer on the link to its owner | the window of that link, below |
| A tunnel | one buffer of a fixed size for each direction, on the connection it took over, within the tunnels its sandbox may have |

An upload that finds no room in that budget is not refused.
The runner reads no further into it until the piece before has reached the guest, and writes what it has instead of gathering 4 MiB, so it goes on more slowly whatever the tenant's other uploads hold.
A piece is one frame of the transport, up to 256 KiB over HTTP/2.
As first built an upload was bounded only for itself, by 64 pieces and two transfers, so one tenant with 384 of them could have made the runner hold about 9 GiB; that figure is calculated and was not measured.

The connections themselves are bounded for the process and for one address, and the streams for one connection.
The windows are therefore a bound for each connection and not for a tenant: 256 connections from one address with an admitted key may have 8 MiB each on the way, and 256 without a key 256 KiB each over HTTP/3 and 8 MiB each over HTTP/2.

- An answer is counted by its allocation, in `crates/soma-api/src/runner/unread.rs`.
  Each allocation counts 1 KiB beside its length, for its own bookkeeping and a transport's entry for it.
  Without that an event of a command that writes one byte at a time counted 36 bytes and took several hundred.
  The 1 KiB is an estimate from the types that are kept, and not a measurement.
  The room it takes travels with the bytes and is given back when the last holder of them drops them, be that this code, `hyper`, `h2` or `quinn`.
  As first built an answer was counted by nothing: the place of its call was given back when the call ended, so a client that asked for 32 MiB files again and again on one connection and read nothing had each answer kept, and a download kept up to five transfers of 4 MiB for each stream.
- A tenant has two shares of 128 MiB: one for what a sandbox produced, and one for every other answer.
  `Route::length` in `crates/soma-api/src/runner/service/length.rs` says for each route what decides how long its answer is, and so which share it counts in.
  It has no arm for the rest, so a route added later does not compile until it says so.

  | What decides the length | Routes | Longest answer | Refused while |
  | --- | --- | --- | --- |
  | Nothing the caller or a guest says | a create for its own fields, a read of one sandbox, a pause, a resume, a checkpoint and its removal, a destroy, an extension, an egress open and close, a read of the network, the dial of a tunnel | 4 KiB | never |
  | What the caller sent | a fork, a restore, the forwarded stop and resources calls, and a write, an upload, a raw upload, a stat, a directory made, a rename, a mode change and a removal of a file | 128 KiB | the second share is full |
  | What a guest wrote or holds, or how many sandboxes there are | a command and its stream, a create's `run`, a listing of sandboxes, a listing, a read and a download of files, the other forwarded calls, and a file route the runner does not serve | that much | the first share is full |

- A call so refused is answered `429 TENANT_BUSY`, before anything is done for it.
  A command, a file call and a forwarded call are looked at again when they take their place, because they may have waited since.
  A listing of sandboxes takes no place, and is looked at again on its facade, just before it runs.
  As first built it was looked at only when it was let in, so any number that waited for a facade together were all answered.
  Files left unread therefore do not cost a tenant its writes, uploads and deletes, and its short answers cost it no reads.
  As this change was first written every file call was refused with the reads, so one slow reader could keep its tenant's other clients from saving anything for hours.
- A fork and a restore repeat the shape the caller stated, in a receipt that names up to 32 published ports twice, 8 resolvers twice and 16 addresses.
  The longest one a test could make is 15.6 KiB.
  As this change was first written they were taken for a few fields, and only a build with debug assertions noticed, by losing the answer of a machine that had been launched.
- The longest answer that repeats a request is an upload's: a path of 4,096 bytes and a file name of up to 16 KiB, which is what a multipart header may have, each six times as long as JSON when it is control characters, so about 120 KiB.
- A create with a `run` block answers with up to 1 MiB of its command's output, which is 6,291,820 bytes as JSON when all of it is control characters.
  It is refused once its body is read, before it takes a place among the creates or its tenant's sandboxes, and it is looked at again on the facade just before the launch, because it may have waited since.
  The second refusal journals the create with status 429 and gives its place back, and neither launches anything.
  After the launch it is never refused, so what can still come beyond the share is one such answer for each create of the tenant that is launching or running its command, whose number is bounded by the facades of the service (`--workers`, 512 by default) or by the runner's create limit (`admission`, 1,024 by default), whichever is smaller.
  At 512 that is about 3 GiB if all of them were one tenant's, which is a calculation and not a measurement.
  As first built such a create was not looked at at all, because its route is a create's, so a tenant could end each sandbox, make the next and leave any number of these answers unread.
- The calls of the first row are served whatever the tenant holds: among them are the ones that extend a sandbox, end it and shut its network, and a create without a `run` block.
  They count in the second share all the same, and what a client can leave unread of them is bounded by its connections and the streams of each, not for its tenant.
  At 5 KiB each, with what an allocation counts, 256 connections of 512 streams hold 640 MiB; that is a calculation.
  As this was first built only a destroy was served, and an egress close was let in and then refused, so one client that did not read cost its tenant's other clients the calls that keep their sandboxes alive.
  A refused call on a sandbox of the runner that refuses it still starts the sandbox's idle time again.
  One refused before it is forwarded does not reach the owner and does not; an extension is served there too.
- Every refusal is at most 4 KiB, whatever the route.
- Every answer to a request with an admitted key is counted and looked at in one place, `Runner::counted`: a refusal for the key's rate or scope, one for unread answers, one before a recovery and a forwarded answer too, whose pieces carry their own room.
  An answer that is longer than its route says is sent all the same, because the work it tells of is done; a unit test fails on it and a service logs it.
- A refusal in the platform's error envelope carries at most 512 bytes of its message and 128 of each text in its details, cut where the envelope is written, and leaves its details out when it would come to more than 4 KiB with them.
  Several name a field the caller chose.
  As first built they repeated a name of any length twice, so a refused create answered up to 11.3 MB and a refused egress open up to 5.7 MB, both on calls that are served whatever the tenant leaves unread.
  The refusals of a file call and those in the host API's envelope are fixed texts.
  A path is refused when it is longer as sent than the 4,096 bytes the guest protocol carries, and a mode of `chmod` when it is longer than 256 bytes, because the answers of file calls repeat both ([ADR 0056](0056-runner-serves-the-platform-file-contract.md)).
- An answer given before a request has a key, or by the intake, is a fixed short text and is not counted for a tenant.
- An answer that is already made is counted whatever the tenant holds, and never dropped for want of room, because its command has run.
  So each share can come to 128 MiB, one answer more, and the answers of the calls the tenant then had running, whose number is bounded by its places.
  Listings of sandboxes come beside those: each that found room on its facade is answered, so at most about one for each facade of the service comes at once.
  A JSON read of a whole file does stop when there is no room for the next of its transfers, because nothing is lost by it.
  While it is answered it also holds the file beside its JSON text, which is up to six times as long for a file of control characters.
- A stream without room to read ahead goes on in pieces of at most 256 KiB, each read once the one before has been let go.
  A command stream goes on in as many as fit 4 MiB, because its output has one time limit in all and must not spend it on what the tenant's other clients leave unread.
  So the tenant's other streams make a download slower and never end it.
- The producer of a download or of a forwarded answer waits for its client for 120 seconds, and each byte the client takes gives back its part of that at 4 MiB for the whole.
  A client must therefore take about 35 KiB/s, whatever the length of the pieces and however many were on their way before the one that is waited for.
  As first built each wait had 120 seconds for itself, so a stream that went on in small pieces had to have up to 16 MiB before them taken in one wait, and a client at 100 KiB/s lost its download.
- There is no bound on the unread answers of all tenants together, because one that one tenant could fill would be a way to stop the others.
  The number of tenants with a key on a runner times the two shares is what a host must be sized for.
- An answer waits 240 seconds for its client to take the next 64 KiB of it, or its headers, on every transport, and what is left of it is then dropped and its stream reset, or its connection closed on HTTP/1.1.
  A client that takes 64 KiB in that time gets the whole of an answer that was ready when it was sent, which is every answer but a download, a command stream and a forwarded one; those have the limits of their producers as well.
  `hyper` holds one piece of an answer while it waits for room and asks for nothing more, so the clock is not in the body but beside what sends it (`crates/soma-api/src/runner/transport/stall.rs`): the future of an HTTP/2 stream, or an HTTP/1.1 connection, is dropped when it runs out.
  As first built the clock emptied the body, which `hyper` did not look at again, so the stream and up to 64 KiB of the answer stayed for as long as the connection.
  The last byte of an answer longer than 1 KiB is always a piece of its own, so the clock still runs while the rest of the last piece waits.
  As first built a last piece of at most 1 KiB was handed over whole, and because a piece is a slice of the answer it kept all of the answer, with no clock running.
  What such a client can still keep over HTTP/2 is an answer that `h2` was given and the client's window has no room for: 1 KiB of an answer or of an event of a stream that is no longer than that, or up to 4 MiB, and the answer whose last byte is among it, if the client takes back room it had given.
  Over HTTP/3 it is up to 8 MiB for a connection that it has room for and does not acknowledge.
  Both are counted for its tenant and end with the connection.
  The limit is twice the one a producer waits, so that a producer that is still there ends its own stream first and says why.
  Time in which the answer waits for its producer does not count, so a silent command costs its client nothing.
- A connection over TCP whose socket has taken no byte of what is being written to it for 300 seconds is closed, also when requests on it are not finished and whatever its client sends meanwhile.
  The socket is watched below TLS, because TLS takes up to 64 KiB into a buffer of its own as if it had been sent.
  As first built such a connection was only asked to end, and waited for the client that did not read; then it was closed unless its client sent a frame now and then, or the rest of the answer fitted that buffer.
- `h3` 0.0.8 stores the two QPACK streams a client opens and never reads them, and bytes sent behind a gap on any stream stay with `quinn`.
  With the connection window at 8 MiB from the start, a client without a key could therefore make the runner hold about 9 MB for each connection.
  The window is now 256 KiB until a request with an admitted key arrives, and is raised then.

The parsed form of a JSON body is bounded by counting its values before it is parsed.
A list of empty objects took about 95 times its own length as a document, on the worker that serves other requests.
A body of more than 16,384 values is refused as one that is not JSON is, with the code each route already has for that, and the arguments of a file call with a body over 64 KiB are read and decoded on a thread of their own.

These figures are bounds by design and by a reading of the source of the libraries, and not measurements.

### What the intake holds

- Request bodies that the runner reads whole are charged to a budget of 256 MiB, of which one tenant may hold 64 MiB.
  A body is charged as its bytes arrive, and a request that finds no room is answered `429 runtime_busy` with `Retry-After: 0` at once.
- The QUIC listener answers a first packet from an address it has not validated with a retry, and counts a connection against the connection limits only when the client comes back from that address.

- An HTTP/3 frame other than DATA may have 16 KiB of payload, on a request stream and on the control stream alike.
  A longer one is refused at its header, before its payload is kept: a request stream is reset with `H3_EXCESSIVE_LOAD`, and a connection whose control stream carries one is closed.
  That is so before the headers, for the header block and inside a body that is read whole; inside a streamed upload the refusal ends the body, which is answered as an interrupted one, and in a request that is answered from its headers alone the frame is not read.
  `h3` 0.0.8 keeps such a frame until all of it has arrived, whatever length it declares and before any key is looked at, so as first built a client with no key could make the runner hold as much as it cared to send.
  The runner now gathers these frames itself and hands `h3` only whole ones, and DATA in pieces of at most 64 KiB.
- An HTTP/3 frame of a type `h3` does not know is taken out as an empty DATA frame is, because `h3` follows such frames one after the other without ever yielding, before any key is looked at.
  A request stream with more than 64 of the two in a row is reset with `H3_EXCESSIVE_LOAD`; a DATA frame with content starts the count again.
  A control stream may carry any number of unknown frames, because some clients send a priority there for each request, and gives way to other work every 64 of them.
- An encoded header block over 16 KiB is therefore reset, where it was answered `431`; one that is within the limit and decodes to more is still answered `431`.
- A frame that `h3` reads by its content and whose length does not match that content is refused with `H3_FRAME_ERROR`, because `h3` would wait past its end.
- The headers of an HTTP/3 request must arrive within 30 seconds, as those of an HTTP/1.1 request must, or its stream is reset with `H3_REQUEST_INCOMPLETE`.
- A client may have 16 streams open that only it sends on, and no QUIC datagrams are accepted, because nothing reads them.
- A connection on which 1,024 streams ended without a request takes no more requests, because `h3` remembers each of them for as long as the connection lasts.
  The client is sent a GOAWAY that names the first stream that is not served, that stream and later ones are reset with `H3_REQUEST_REJECTED`, which `h3` does without remembering them, and requests already being served are answered.
  The runner leaves it to the client to close the connection, as RFC 9114 section 5.2 has it do, and the idle limit ends one that carries nothing: closing it would discard answers that have not reached the client.
  A client that disregards the GOAWAY keeps its one place under the connection limits, as any open connection does, and is served nothing on it.
  A request whose headers arrived whole and are malformed or too large does not count, because `h3` forgets its stream.
- An HTTP/3 connection that is silent for 5 seconds gets a packet from the runner, and one that served no request for 300 seconds is closed.
  QUIC's own idle timer does not know of requests, and the shorter of both ends' limits applies, so it ended a connection under a silent command that ran for longer: its client never had the answer, and the command ran on.
  A client that keeps an unused connection alive itself is therefore closed after 300 seconds too.
- A client that sends a GOAWAY keeps its connection, and its place under the connection limits, until it closes the connection, and for at most the 240 seconds an answer may stall.
  `h3` reports the end of such a connection once the last answer is written, when up to 8 MiB of it may not have reached the client, and the runner used to close it then.
  The bound is shorter than the 300 seconds an idle connection may stay open.
- HTTP/1.1 and HTTP/2 needed no such change.
  By a reading of the source of `hyper` 1.11.1 and `h2` 0.4.19, header blocks, continuation frames, chunk framing and trailers are bounded there, and no test here covers that.
- The bounds on a multipart body, which every transport shares, are in [ADR 0056](0056-runner-serves-the-platform-file-contract.md).

### What a forwarded call that was never answered is told

A runner asked about another runner's sandbox passes the call to its owner over a peer link.
As built before, every failure of that forward was answered `421 misdirected` with the owner's address, which tells the caller to send the same request to the owner.
A command names no operation of its own on the runner, so a caller that followed a `421` for a command the owner had already started ran it twice.
`Peers::forward` in `crates/soma-api/src/runner/peers.rs` now says which of three things happened.

- The request was not sent, because no peer is configured, the link could not be opened or the request could not be built: `421` as before.
- The request was handed to a live link and never answered, and its method is one that may be sent again (`GET`, `HEAD`, `PUT`, `DELETE`, `OPTIONS`, `TRACE`): `421` as before.
- The request was handed to a live link and never answered, and its method is any other, which is every `POST` and `PATCH`: `502` with the platform error code `FORWARD_OUTCOME_UNKNOWN`, `retryable` false, and the owner's address in `details.runner_url` and in the `soma-runner-url` header.

`FORWARD_OUTCOME_UNKNOWN` is a new runner error code.
The runner cannot tell a request the owner received from one that never left: a link that died while idle is found dead only when the next request is written to it, so a `POST` that never reached the owner is answered `502` too.
`docs/product/reference/api-surface.md` states the rule for callers.

### What a forwarded answer nobody reads costs the others

As first built, all calls forwarded to one owner shared one HTTP/2 connection, and with it everything that could stop or end that connection.
Clients of one tenant could do either to every other tenant's forwarded answers from that owner, in three ways.

- The connection had room for 5 MiB in flight against 2 MiB for each answer, so three clients that stopped reading used it up, and every other caller got a status line with no body until they left.
- `h2` 0.4.19 charges every unread DATA frame that is not a stream's last and is shorter than 256 bytes the difference to 256, against a budget of half the connection window, and closes the connection when it runs out.
  An event of a command's stream with one byte of output is a frame of 34 bytes, so widening the connection window to 256 MiB, which this record first decided, still let about 40 unread streams of such events close it.
- `h2` remembers 50 streams it reset, for a second each, and closes the connection once 1024 frames have arrived for streams it has forgotten.
  Every client that leaves a forwarded download resets a stream, so a few hundred of them did.

No setting makes one connection hold for 512 calls, by a reading of the source of that version.
Each time a slow reader takes a frame, the owner is granted that many bytes and cuts its next event to fit, so small events can end up as frames of one byte, which cost 255 times their length.
512 calls would then have to share the largest budget `h2` can be given, half of 2^31 - 1, at no more than 8 KiB in flight each, and frames that arrive for a stream just reset are charged and never credited back.

- Each forwarded call therefore has a connection to the owner of its own while it lasts.
  A connection is used again only after an answer that was passed on whole, which leaves nothing unread and nothing in flight on it; one whose answer was given up is closed.
  Whatever a call does to its connection, no other call is on it.
- At most 512 calls are sent to one owner at once, as before, and a further one waits.
- An answer may have 64 KiB in flight, where it had 512 KiB, which bounds one forwarded download to 64 KiB for each round trip between the two runners.
  The connection window is 32 MiB, only for the budget `h2` derives from it: 65,536 frames of one byte cost 65,536 * 255 = 16,711,680, which is within 16,777,216, so an unread answer never closes its own connection either.
- At most 32 MiB of unread bytes are therefore in flight from one owner.
  What `h2` keeps for each frame comes on top, and is what its budget stands for: up to 16 MiB for a call whose output arrives in frames of one byte, and about 0.4 MiB for one with unread events of 34 bytes.
  Each answer also keeps up to 17 frames of at most 16 KiB in the relay, and what the public listener has buffered for it, which is up to 4 MiB on HTTP/2.
  Those are counted among the unread answers of the caller's tenant until they have been let go, also after the stall limit below has freed the call's place.
- The price is a TCP and mutual TLS handshake for a call that finds no idle connection: the first ones, those of a burst, and one after each answer that was given up.
  An owner closes a connection that was idle for 300 seconds, as before.
- It is also paid in descriptors: up to 512 for each owner on the runner that forwards, and up to 512 for each forwarding runner on the owner, where one connection had carried them all.
  They count under neither of the public listener's connection limits, one client's connection can ask for all of them, and the connections of a burst stay open until they were idle for 300 seconds.
  A process under the usual soft limit of 1024 could therefore be made to run out, and it then fails accepts, file opens and new links for every tenant.
- A starting runner on Linux therefore raises its soft `RLIMIT_NOFILE` to the hard limit, as the network broker does.
  Its connections may need `max_connections` and 1024 for each configured peer, which is 17,408 with the default of 16,384 and one peer, and its machines, tunnels and files need more on top.
  When the limit stays below what the connections may need, the runner writes a warning and starts: the hard limit is the operator's to raise.
- An answer may wait for its client for 120 seconds, added up over all of its frames, and each byte the client takes gives back its part of that, the whole of it for 4 MiB.
  This is the pace the owner holds a download to, so a large file may take as long as it needs and a client that takes a little now and then may not.
- Past the limit the stream to the owner is reset and the client's answer is cut short.
  The owner takes that as a client that left: a download ends, and a command runs to its end and is journaled with status 200, where one stalled at the owner itself is journaled with 408.

The code is in `crates/soma-api/src/runner/peers.rs`, `crates/soma-api/src/runner/peers/relay.rs`, `crates/soma-api/src/runner/limits.rs` and `crates/soma-api/src/runner/descriptors.rs`.
Two limits remain.
A caller past the 512 calls one owner is sent at once waits until one of them ends, whichever tenants they belong to.
A client connection with nothing left to write to its client keeps its own place under the listener's connection limits while a request on it is not finished, because a connection that is shut down for being idle still waits for its requests, and a silent command may run for 24 hours.

An owner's answer whose HTTP/2 stream was reset with `NO_ERROR` is passed on as cut short; before, it reached the client as a complete body.
The same rule holds for a request body the public listener reads whole, which is then refused before its route runs.
Neither has a test of its own.

A request that falls back to this runner in the first two cases is answered by its own route, and every route that names a sandbox in its path checks the id's tag before anything else, which is what answers `421`.
`DELETE /api/v1/sandboxes/{id}/checkpoints/{checkpoint}` did not: it looked the checkpoint up in this runner's own index first, found nothing, and answered `404 CHECKPOINT_NOT_FOUND` for a checkpoint the owning runner still held.
It now checks the tag first.
A sandbox id in that path that does not parse is answered `400 INVALID_ID`, where it was `404 CHECKPOINT_NOT_FOUND`.

### When a renewed private certificate is used

The certificate of the links between peers, in both directions, and the one the runner shows the control plane are looked at every five seconds, by the same `CertificateStore` as the public one.
A connection made after a renewal uses the new certificate, and one that is open keeps the old one until it ends.
A pair that cannot be loaded leaves the old one in service and is tried again at every look.
Before, both were read once at the start, so a renewal was used only after a restart, and a runner nobody restarted lost its peers and its key feed when the old certificate ran out.
The CA files are still read once.
`Client::new`, `Client::with_alpn`, `Peers::new` and `bind_private` in the `runner` module of `soma-api` take the store beside their configuration.

### What a call is told before a restarted runner has recovered its sandboxes

A runner that cannot list its state store in ten attempts serves without the sandboxes of its previous run and keeps trying.
As built before, only a restore and a fork were refused then ([ADR 0116](0116-runner-project-scope-and-lifetime-ledger.md)), and every other call on such a sandbox was answered `404`.
A caller that read a destroy's `404` as "gone" left the machine running until its lifetime ended.

- Until the recovery has succeeded, every call that names in its path a sandbox of this runner that it holds no record of is answered `429 runtime_busy` with `Retry-After: 0`, before its body is looked at.
  A sandbox that never existed is answered the same, because the runner cannot tell the two apart yet.
  One created since the restart is on record and is served.
- The removal of a checkpoint that states its sandbox and its state digest is still served to a key that is not limited to projects, because the store alone decides it.
  Any other removal that would be answered `404 CHECKPOINT_NOT_FOUND` because the index or the sandbox's project is still to be read back is answered `429 runtime_busy` instead.
  So is one that names its sandbox and leaves out the state digest, which the index supplies once it is read back; it was answered `400 INVALID_PARAM`, not retryable.
- The list of sandboxes is not refused: it names only those the runner has on record, so until the recovery it leaves the others out.
- A call refused this way writes no journal entry.

The rule is `Runner::awaits_recovery` in `crates/soma-api/src/runner/service/recovery.rs`.

### What the checkpoint index is

The runner keeps an index of the checkpoints its tenants captured through it, in memory, so a delete or a fork can name a checkpoint by its id alone and so a checkpoint keeps its sandbox's project after the sandbox's record is gone.
As built before, nothing but a capture added to it and nothing but a delete through the runner took away from it.
A restart emptied it, so a delete by id alone answered `404` for a checkpoint the host held; an entry whose checkpoint had left the host by another road, such as the loopback listener's discard, stayed for the life of the process.

- A recovery reads back what each sandbox it adopts has published, through `SandboxFacade::checkpoints`, and records each under the tenant label and the ledger's project of that sandbox.
  An entry a capture recorded is never replaced by one read back.
- A capture and a discard change the index when the host has answered them, also when the client went away first.
  Before, a checkpoint whose client had gone was published and could not be deleted by its id alone.
- Every five minutes the runner lists what the host holds for each sandbox in the index and drops the entries whose checkpoint is not there.
  The entries are read before the host is, an entry is dropped only if it is still the one that was read, and a sandbox whose list could not be read keeps its entries.
- An empty list from `SandboxFacade::checkpoints` is therefore a statement that the host holds none of that sandbox's checkpoints, and a facade that captures checkpoints must list them.
  The method is declared on `SandboxStorage`, the public trait every `SandboxFacade` implements.
  Its default cannot list, and now answers `Err(CheckpointFailure::Unsupported)` where it answered `Ok` with an empty list, which the runner treats as a list that could not be read: it reads nothing back through such a facade, without logging, and drops nothing indexed through it.
  That is a change of a public trait's default: an implementation outside this repository that captures checkpoints must override the listing.
  `Runner::prune_checkpoints` is the new public method the five-minute pass calls.
  That default was first written to answer an empty list, which emptied the index of a facade outside this repository that captures and discards and does not override the listing, so a delete by id answered `404 CHECKPOINT_NOT_FOUND` for checkpoints the host still held.
  The loopback listener answers `409 checkpoint_unsupported` to the list route and to a destroy with `discard_checkpoints` when the listing is `Unsupported`, and leaves `retained_checkpoints` out of any other destroy ([ADR 0093](0093-recorded-launch-shape-and-honest-checkpoint-lifecycle.md)).
  The local facade answers an empty list on a host with no checkpoint store, where it also refuses every capture, so its index has nothing to drop.

Both read the files a capture published and ask no machine's host.
A checkpoint whose sandbox was destroyed before the restart is not read back, because the host lists sandboxes and not checkpoints: it is reached, as before, by a delete or a fork that names its sandbox and state digest.
A sandbox the ledger does not know is recovered with no project, so its checkpoints are read back with none and answer only to an unscoped key, which is what its sandbox does.

## Consequences

- A client of `exec/stream` must treat `STREAM_OUTPUT_DROPPED` as a command that ran, with the exit code given, and whose output is incomplete.
  A client that waited only for `exit` must also end on `error`.
- A caller that receives `502 FORWARD_OUTCOME_UNKNOWN` reads the sandbox's state at the owner before it sends the request again; a caller that treated every forward failure as `421` must add that case.
- Usage read from the journal is short by the dropped entries after a full disk, and the only trace is the writer's count on standard error.
- A reader of the journal sees `create` lines with status 503 for creates whose client went away during the launch, where it saw none.
- A control plane that sends a revoke the runner cannot read, or a line that is not JSON, stops creates on that runner until a full snapshot has ended; it does not stop commands on sandboxes that already run.
- `feed_age_ms` in `/healthz` is now the time since the key table was last current, so it grows during a long snapshot and after a lost line, where any line used to reset it.
- A control plane that sends no heartbeat, or no snapshot, has its creates refused, where a stream of changes used to be enough.
- A tenant that sends many large bodies at once receives `429 runtime_busy` while other tenants are served.
- A tenant that leaves 128 MiB of answers unread receives `429 TENANT_BUSY` on its calls that may be answered at length until it reads or closes some.
  From this change on that includes a create with a `run` block, and a fork, a restore, a stop, a resources call or a change or stat of a file for the second share.
  File calls, stops and resources calls already sent the code, for a tenant past its calls in flight.
  It is new on `POST /api/v1/sandboxes`, where only a body with `run` receives it, and on `POST .../fork` and `POST .../restore`.
  A client must handle it there: it is the platform envelope with `retryable` true and `retry_after_ms` 1000, it has no `Retry-After` header, and nothing was started.
  The other `429`s of these routes are the short `{"error":"runtime_busy"}` with `Retry-After: 0`, which sends the caller to the next runner at once, and `{"error":"rate_limited"}`.
  It is not gated by API version because a request to the public runner states none, so there is nothing to tell an older client by; a client that acts on the status alone waits and sends again, which is right.
- A client that sends a field name, a path or a mode of great length is told of it by its beginning, or refused, where all of it was repeated.
- A client that takes less than 64 KiB of an answer in 240 seconds has the answer cut short, where it was kept for as long as the connection lasted.
  A download or a forwarded answer is cut short sooner, at less than about 35 KiB/s.
- A JSON body of more than 16,384 values is refused, where it was served.
- A QUIC client pays one more round trip on its first connection.
- A caller that read `404 CHECKPOINT_NOT_FOUND` from a sandbox-scoped checkpoint delete as "gone" was wrong whenever the forward had failed; it now receives `421` and sends the delete to the owner.
- Up to five minutes after a checkpoint leaves the host by another road, the runner's index still names it; a delete or a fork of it in that time is answered by the host, which says it is not there.

## Upgrade and rollback

The journal's line format and the feed protocol are unchanged, so a runner of either build reads what the other wrote.
A runner built before this change journals a stalled stream with status 200, so a reader of the journal cannot tell from an older line whether output was dropped.
The lifetime ledger's rule is in ADR 0116.

## Evidence

The authors of the changes reported these tests as passing against a fake facade.

- `a_stream_that_dropped_output_for_a_stalled_reader_does_not_end_as_a_whole_one`, `a_reader_that_takes_every_event_just_in_time_does_not_hold_a_finished_command` and `a_reader_that_leaves_does_not_stop_the_command_or_its_paperwork` cover the stream; the stall limit is 200 milliseconds in tests only.
- `an_entry_past_the_queue_bound_is_dropped_and_the_queue_recovers` covers the journal.
- `a_create_dropped_while_its_command_runs_keeps_the_sandbox_on_record`, `an_abandoned_create_takes_down_the_machine_it_was_building` and `an_early_create_dropped_before_its_answer_is_journaled` cover the line of a create nobody waited for.
- `an_abandoned_create_keeps_its_tenant_slot_until_its_machine_is_gone` and `an_abandoned_create_whose_launch_fails_gives_its_tenant_slot_back` cover the tenant's place of one.
- `batches_past_a_gap_in_the_offsets_are_stalled_ones` covers the shipper past a gap, and `an_unshipped_epoch_ships_before_the_current_one_whatever_its_name` the order of the journals.
- `no_stream_makes_the_runner_keep_what_a_frame_declares` in `crates/soma-api/tests/runner/h3_bounds.rs` covers the HTTP/3 bounds with raw frames over QUIC on loopback, on request streams and the control stream, and the streams that end without a request.
  It also checks that a create begun before the limit on such streams is reached is answered after it, and that a later request is rejected.
- `the_private_listener_presents_a_renewed_certificate` renews the files under a running runner, and `a_new_link_is_made_with_the_renewed_certificate` covers both ends of a link without the five seconds.
- `a_request_whose_headers_do_not_arrive_in_time_is_reset` covers the 30 seconds for headers with a clock moved forward; the number of client streams and the refusal of datagrams have no test, and nothing here was run on KVM.
- `what_the_table_serves_was_true_when_it_was_last_current_and_it_always_recovers` in `crates/soma-api/src/runner/key_follow_model_tests.rs` covers the feed's invariant.
  It plays random orders of good, unreadable and regressed lines, dropped connections, restarted numbering and unfinished snapshots, and checks after each line that every key served was valid when the table was last current, and at the end that the table recovers.
  It leaves out the known limits above, tenant policies and lines that never end.
  `key_follow_tests.rs` and `feed_tests.rs` beside it cover the cases one at a time, tenant policies and endless lines included.
  All of these run against the key table and with no control plane, and the wait between connections has no test.
- `one_tenant_cannot_take_the_budget_from_the_others` and `the_whole_budget_binds_whatever_the_shares_say` cover the body budget.
- `many_waiting_uploads_of_one_tenant_are_read_no_further_than_its_share` in `crates/soma-api/tests/runner/upload_behind_command.rs` counts what twelve clients hand over while the sandbox is busy, over TLS and HTTP/2 against a fake guest, and then checks every file; it failed with 292 MiB read before uploads had a budget.
  The memory of the process was not measured, and the budget over HTTP/3 and for a multipart upload has no test of its own.
- `a_command_the_owner_took_and_never_answered_is_not_sent_to_the_owner_again` in `crates/soma-api/tests/runner/forward_unanswered.rs` covers the forward, against an owner on mTLS and HTTP/2 that counts the request and resets its stream.

- `answers_nobody_reads_neither_starve_nor_cut_the_others`, `answers_given_up_do_not_cut_the_others` and `an_answer_nobody_reads_is_given_up_at_the_owner_and_cut_short_here` in `crates/soma-api/src/runner/peers/relay_tests.rs` cover the unread and the cancelled answers over mTLS and HTTP/2 on loopback, against an owner that never stops producing.
  The first holds 64 unread streams of large frames, 64 of 34-byte events and one of 1-byte frames, and the second gives up 300 downloads while the owner is sending; both failed on the shared connection.
  `a_reader_is_held_to_a_pace_and_not_to_each_frame_or_to_the_whole_answer` covers the pace on a paused clock.
  Neither ran between two real runners.
- `a_tenant_is_refused_new_calls_while_it_leaves_its_answers_unread` and `downloads_nobody_reads_stop_reading_ahead_and_are_whole_when_they_are_read` in `crates/soma-api/src/runner/service/unread_tests.rs` cover the unread answers of a tenant against a fake guest.
  `a_create_with_a_command_waits_for_its_tenant_to_read_and_costs_nothing` beside them covers both looks at a create with a command, the first by that no facade was opened for it, and that plain creates are served.
  `what_a_create_with_a_command_answers_counts_as_the_output_it_is` covers the share it counts in.
  `a_tenant_saves_its_files_whatever_it_leaves_unread_of_them` and `a_refusal_is_counted_wherever_it_is_given` in `crates/soma-api/src/runner/service/length_tests.rs` cover the two shares and the refusals given before a route is asked.
  `a_listing_that_waited_for_its_facade_is_looked_at_again` beside them covers the second look at a listing of sandboxes.
  `a_fork_and_a_restore_that_name_every_port_are_answered_whole_or_refused_unlaunched` in `crates/soma-api/src/runner/service/fork_tests.rs` covers the longest receipt and that the refusal comes before the launch.
  The forwarded stop and resources calls have no test of their share.
  `an_answer_repeats_no_more_of_a_request_than_says_which_part_is_meant` covers names, a path and a mode of about 5 MB.
  `a_tenant_with_its_answers_unread_keeps_its_sandboxes_and_may_end_them` beside them covers the calls such a tenant is still served, and `a_slow_reader_gets_all_of_its_download_whatever_its_tenant_leaves_unread` the pace of a download on a paused clock.
- `an_answer_nobody_takes_is_reset_and_its_connection_serves_on`, `a_connection_that_takes_nothing_is_closed_whatever_its_client_sends` and `an_answer_whose_headers_nobody_takes_is_given_up_over_http3` in `crates/soma-api/src/runner/service/taken_tests.rs` cover the 240 and the 300 seconds.
  `the_end_of_an_answer_nobody_takes_does_not_keep_the_rest` beside them covers a last piece of at most 1 KiB, over the same HTTP/2 and TLS.
  The first two run real HTTP/2 and TLS between two tasks on a paused clock, and the third runs QUIC on loopback with a clock moved forward.
  The 240 seconds over HTTP/1.1 have no test.
  `no_stream_makes_the_runner_keep_what_a_frame_declares` also covers the QUIC window before and after a key, and the frames that mean nothing.
  `a_body_of_more_values_than_any_route_reads_is_refused_unparsed` covers the values of a JSON body.
  How long `h2` and `quinn` keep an answer's bytes after its last piece was given to them was read in their source and has no test.
- `a_started_runner_may_use_every_descriptor_its_host_allows` in `crates/soma-api/tests/runner/descriptors.rs` covers the descriptor limit.
  Running a runner out of descriptors was not tried, and neither was the warning.
- `a_command_the_owner_took_and_never_answered_is_not_sent_to_the_owner_again` also covers the checkpoint delete under another runner's sandbox for a forward the owner never answered, and `a_delete_under_another_runners_sandbox_is_misdirected_not_missing` covers it for a forward that was not sent.
- `no_call_is_told_a_sandbox_or_checkpoint_is_gone_before_the_recovery` covers the calls before a recovery, against a fake store that cannot be listed.
  A recovery that ends while a removal is being looked up has no test: the removal reads whether one is pending before it reads the index.
- `a_restarted_runner_still_deletes_a_checkpoint_by_its_id_alone` and `an_indexed_checkpoint_the_host_no_longer_holds_is_dropped_and_the_rest_are_kept` cover the index against a fake store.
  The real store's listing was not run.
- `a_facade_that_cannot_list_checkpoints_keeps_the_ones_indexed_through_it` covers a facade that captures and inherits the trait's listing: it failed while the default answered an empty list.

The `error` event reaching a reader that starts reading again within the stall limit is not covered, and no test was found for the QUIC retry.
The author of this record did not rerun the tests above the two checkpoint entries, except the three on creates nobody waited for, those on unread and cancelled answers, the one on the descriptor limit and the one on calls before a recovery.
Those and the checkpoint tests were run when they were written, on a host without `/dev/kvm`.
Nothing was run on KVM, and no control plane was run against this build.

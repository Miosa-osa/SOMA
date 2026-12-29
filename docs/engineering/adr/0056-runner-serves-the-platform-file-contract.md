# ADR 0056: The public runner serves the platform's file contract

## Status

Proposed.

## Context

A sandbox created on a public runner answered no file call.
The runner forwarded only soma-api's own loopback routes (`POST /api/v1/sandboxes/:id/filesystem/<op>`, JSON with base64 contents, 4 MiB a call), while every client of the platform calls the platform's routes: `GET /fs?path=`, `GET /fs/read`, `POST /fs/write`, `POST /fs/mkdir`, `POST /fs/stat`, `POST /fs/rename`, `POST /fs/chmod`, `DELETE /fs?path=`, `POST /fs/upload` (multipart), `GET /fs/download`, and the same actions under `files/`.
Each such call on a runner sandbox was `404 not_found` at the runner, and `404 NOT_FOUND` at the control plane, which holds no record of a sandbox the runner minted.
ComputeSDK's file group failed on every SOMA sandbox for that reason.
The guest already performs every operation those routes need (ADR 0051): ranged reads and writes, a detailed listing, make directory, stat, rename, recursive removal, and set mode.
What was missing was the platform's contract on the runner, and a way to move a file larger than one call carries.

## Decision

1. The runner resolves `fs/...` and `files/...` under `/api/v1/sandboxes/:id/` and answers them as the platform's `SandboxFilesController` does: the same parameters (query string and JSON body merged, the body winning), the same path policy, the same success bodies with their keys in Jason's sorted order, and the platform's refusal codes in the platform's `{"code", "error"}` body.
   Routes of that contract it does not serve (`copy`, `write-many`, `tree`, `watch`, `transfer-url`, the legacy `files` upload and download) are answered `501 FILE_ROUTE_UNSUPPORTED` by name, never `404`.
2. The path policy is the platform's: a relative path starts at `/home/user`; a `..` segment, a nul byte, and `~` are refused; what remains must lie under `/home`, `/workspace`, `/tmp`, `/var/log`, `/var/lib`, `/opt`, or `/usr/local` and outside `/etc`, `/proc`, `/sys`, and `/dev`.
   The guest is sent the normalized absolute path, so the bytes it acts on name the path the policy approved.
   A path longer than 4,096 bytes, as sent or as normalized, is refused `400 INVALID_PATH`, because an answer repeats the path as it was sent.
   A mode of `chmod` longer than 256 bytes is refused `400 INVALID_MODE` for the same reason; `write` answers a mode that is not three or four octal digits `400 INVALID_BODY`.
   The check is on the text, as on the platform; the sandbox boundary remains the machine, and a symbolic link inside it reaches nothing a command in it could not.
3. Every write but an append to an existing file, a write to a symbolic link and one to a file that is not for every user to read is published atomically, as the platform's guest daemon publishes one: the bytes fill a temporary sibling (`.soma-write-<random>`), the sibling is made with its mode, and one rename puts it over the target.
   The mode is the one the write asks for, or else the one of the file it replaces, or else `0644`.
   It is set while the sibling is empty, so a private file is never readable half way.
   A service that is killed while it fills a sibling leaves it, so a write also removes the siblings in its directory that nothing has written to for an hour by the guest's clock.
   A directory that sweeps clean is remembered per sandbox for an hour so repeated writes stay on the fast path without re-listing it, and a refused initial fast-path write (such as on a full disk) bypasses that cooldown to reclaim space and retry once.
   It looks at the first page of the directory's listing, which is 1024 entries at most, and a guest refusal on listing or removal changes nothing about the write.
   The guest creates the sibling at its default mode and is asked for the final one in a second request, so a process that opens the sibling between the two keeps a file it can read; closing that needs a create with a mode in the facade, which is not built.
   As first built, a file that was replaced ended at `0644` whatever mode it had and whatever mode was asked for, so a script lost its execute bit and a secret became readable.
   This record gave as the reason that the platform's daemon does the same, which is wrong: the daemon applies a requested mode to an existing file too.
   A file that exists and that will not have the read bit for others is written in place, as the file behind a link is.
   The sibling belongs to the guest agent's user, so the rename would leave such a file to a user its owner is not, who could then not read it; the guest reports no owner and sets none.
   A write to a symbolic link changes the file the link names, and the link stays, as every program in the sandbox would have it.
   The whole content still arrives in a sibling first, so an upload that breaks off changes nothing, and is then copied through the link, which is not atomic: a reader can see part of it, and a sandbox that is lost or out of space during the copy leaves the file part old and part new.
   Such a write can be sent again, because it writes the file from its start.
   The file keeps its mode and its owner unless the write asks for a mode.
   A link to a missing path is refused `404 NOT_FOUND`, and one that names a directory or leads back to itself `422 FS_OPERATION_FAILED`, before any content is taken.
   The missing file is not created: made before the content arrives it would be left empty by an upload that breaks off, and a link that leads nowhere is more often a mistake.
   As first built, the rename put a regular file in the place of the link and left the file it named as it was.
   A write that stops part way removes its sibling and leaves the target as it was, also an upload whose client went away.
   Once the request is gone no further transfer is sent and nothing is published, also when the whole body had arrived, and the upload's task goes on only to remove the sibling.
   A rename that was already on its way to the guest when the client left still publishes the file.
   As first built the upload ran to its end without the request, so one whose whole body had arrived was published.
   It asks for that removal whatever part of the write failed, also when no byte is known to have reached the sibling.
   As first built, a write whose first transfer failed after the guest had created the sibling, and an empty upload that could not be published, left the sibling behind.
   The removal is one request to the guest, and a guest that does not answer it, or a runner with no worker free to send it, keeps the sibling.
   A write with `append` to an existing file adds to the file in place, one transfer of at most 4 MiB at a time, and is not atomic.
   Its other writers hold the same file, so a copy renamed over it, or cutting it back after a failure, would take the file from under them.
   The appends the runner makes to the files of one sandbox take turns, the ones that find the file missing included, so two sent at once both land.
   As first built they did not: of two at once to one file, the later could overwrite the earlier, or replace the file it had just created.
   An append is not safe beside any other writer: a process in the sandbox, a plain write or an upload through the runner, or a call through the loopback listener.
   The guest's write names an offset, so the append writes from the size the file had when it began, and overwrites what another process adds after that, for as far as the append reaches.
   The guest reports the size of a symbolic link as 0, so an append, a read of a part and a download find the end of the file it names with reads of one byte, at most about 130 of them.
   As first built they took the 0, so an append to a link wrote over the start of the file, a read of a part returned nothing, and a download was refused.
   Adding at the end whatever the end then is needs an append mode in the guest's write request, which is not built.
   An append that stops where part of its content may be in the file is answered `422 FS_OPERATION_FAILED`, which is not a refusal to retry, with a message that says to read the file first.
   That covers every failure after the first transfer, and every failure of the first one but a call that was never sent to the guest.
   A refusal by the guest is covered whatever its cause: one transfer is many records, the guest opens the path for each, and a file renamed away between two of them is refused as not found after the first was written.
   So that a path that cannot be written to still keeps its own answer, the append first writes no bytes to it, which opens the file and changes nothing.
   An append that is known to have added nothing keeps the answer of its cause, so `429 SANDBOX_BUSY` still means that nothing was done.
   An append to a missing file creates it as any other write does, and has the same `422` only when the outcome of the rename that publishes the file is unknown.
   One that stopped before the rename, or whose rename the guest refused, left the target as it was and keeps its own answer.
   As first built, a later transfer's failure was answered as that failure, `429 SANDBOX_BUSY` or `502 AGENT_UNAVAILABLE` among them, both retryable, and a retry added the first part twice.
   The code is one this route already sent, and the runner's public routes carry no API version, so it is not gated.
4. A JSON read or write moves at most 32 MiB, as several 4 MiB transfers; a larger file is refused `413 FILE_TOO_LARGE` with the route that moves it.
   Only an admitted key may send a JSON write body that large, because the transport reads a body before the request is authenticated.
   A read opens the path once for each record of the guest protocol, about 60 KB, because the protocol has no open file to hold.
   So a file replaced while it is read could be returned as its old beginning and the new file's rest, as first built without a word.
   After the last byte, a read or download of more than one record therefore reads the first record it returned again, and so does a ranged read or one of `tail_bytes`.
   A guest below API level 2 has no ranged read, so a file of more than one record is read there twice in full, and only its beginning is compared.
   When that differs, a read is answered `422 FS_OPERATION_FAILED` with a message to read again, and a download is cut short before its last bytes are sent.
   A file that only grew is not refused: a download has the length it had, and a read may include what was added.
   The `size` a ranged or `tail_bytes` read states, and the place its tail begins, are those of the stat before it, which a replacement between the two makes out of date.
   This narrows the fault and does not remove it.
   A replacement with the same bytes in that record, a change in place behind it, and a replacement between a download's stat and its first byte by a file that is at least as long are not noticed.
   Closing it needs the guest to name the file it opened, or to keep it open, which is a change of the guest protocol that is not built.
5. An upload is streamed.
   For an admitted key the transport hands the body over a bounded channel as it arrives, and does not read it at all until the route takes it, so a refused upload is answered with its body unread and `Expect: 100-continue` holds.
   The transport looks at the key once to decide this, and answers a request it refuses there and then.
   As first built the key was looked at again after the body had been left unread, so a key that arrived between the two looks could have had its raw upload published as an empty file and answered `201`; this was found by reading and never seen.
   A streaming multipart reader turns the body into events, and what it holds and what it costs are bounded whatever the body says and however it is cut into pieces.
   Between two pieces it holds less than one delimiter, or the part of one header block that has arrived, which may be 16 KiB.
   Padding after a delimiter is let go as it arrives, no byte is searched twice but the few that could begin what is looked for, and a body of more than 128 parts is refused `400 INVALID_BODY`.
   As first built, padding was held for as long as it lasted and searched from its start with every piece, and so was a header block, so one key could take a worker and the memory of the shared runner with a single upload.
   The file part is written one 4 MiB transfer at a time, each on a facade lease of its own, and published once the closing delimiter has arrived.
   While the body is still arriving, an upload waits for its sandbox's turn for at most 15 seconds, half of what the body of any other request may take to arrive, and is then answered `429 SANDBOX_BUSY`, which is retryable.
   What a waiting upload does not read fills the flow-control window its connection has for all its bodies.
   As first built it waited without a bound, so two uploads behind a long command let every other body on that HTTP/2 connection time out with `408`.
   The answer does not wait for the removal of the sibling, which has to wait for the same turn and is done when it comes.
   An upload whose whole body has been read holds nothing of the connection and waits for the turn as long as any other file call.
   It reads up to one transfer while it waits to begin and up to one more behind a transfer that waits, so a body of up to 4 MiB gets that far while its tenant has room for uploads ([ADR 0112](0112-runner-streams-journal-feed-and-intake-bounds.md)).
   A destination is given one second to be refused before the body is read beyond what named it.
   `FileMachineRequest::caller` in the `soma` crate now says for whom an operation is given up, so that a facade other than the engine can do the same.
   A raw upload has no delimiter, so it is published only when its transport says the client ended the body: an HTTP/2 stream reset with `NO_ERROR` is not such an end, and neither is a body that ends short of its declared length.
   The destination must be known when the file part begins: a `path` field after the file part that names another destination is refused.
   An upload moves at most 500 MiB, the platform's bound.
   A file part that names its file only as `filename*=utf-8''<percent-encoded>` is stored under that name, as `Plug` reads it, and one in another charset or not decodable is refused `400 INVALID_BODY`.
   A part that also has a plain `filename` is stored under that one, and its `filename*` is not decoded, so it cannot be refused for it.
   As first built, `filename*` was ignored and the file was stored as `upload`, so two such uploads to one directory replaced each other.
6. A download is streamed.
   The file is stat'ed first, so a missing path or a directory is refused before a byte is sent and the answer carries `Content-Length`; the bytes then move one transfer at a time while the sandbox is held.
   A stream whose producer stops before its last byte is aborted by the transport (a reset on HTTP/2 and HTTP/3, a closed connection on HTTP/1.1), never ended, so a client never reads part of a file as the whole of it.
   The peer relay keeps that property across runners, and a streamed upload is never relayed: it is answered `421` with the owner's URL.

## Consequences

- A runner sandbox answers the platform's file calls on the runner's own host, with no control-plane hop.
  The control plane's routing (Caddy and the route shim) still has to send those calls to the runner; that work is outside this repository.
- Known differences from a Firecracker sandbox, each deliberate or forced by what the guest reports: a download is `application/octet-stream` rather than a type guessed from the name; a directory's size is reported as 0; `is_symlink` is always false, because the guest reports a link as neither file nor directory without naming it; a listing that the guest stopped early carries `"truncated": true`; a listing that leaves names out carries `omitted`; set-user, set-group, and sticky bits are refused rather than set; a replaced file belongs to the guest agent's user afterwards, and has lost those three bits, because the guest reports no owner and only the permission bits.
- `a_written_file_has_the_requested_mode_or_the_one_it_had` and `a_private_file_is_private_before_it_holds_a_byte` cover the mode of a written file against a fake guest.
- `a_write_to_a_link_changes_the_file_it_names_and_keeps_the_link`, `a_link_that_names_no_file_is_refused_and_nothing_is_changed` and `an_upload_to_a_link_changes_the_file_it_names_and_keeps_the_link` cover symbolic links against a fake guest that follows them as the guest agent does; nothing was run on KVM.
- `uploads_that_wait_to_begin_do_not_time_out_the_rest_of_their_connection` and `uploads_that_wait_half_way_do_not_time_out_the_rest_of_their_connection` send uploads to a busy sandbox and a command over one HTTP/2 connection, against a fake facade; the bound over HTTP/3 has no test.
- A listing leaves out an entry whose name is not UTF-8, because JSON cannot carry the name exactly and a changed one names a file that is not there.
  It says how many it left out in `omitted`, which is absent when there are none.
  As first built it left them out without a word, so a directory could be listed as empty and still not be removed as one.
  `a_listing_leaves_out_a_name_json_cannot_carry_exactly` covers it against a fake guest.
- An upload holds one 4 MiB transfer, up to one more that is gathered meanwhile, and the pieces that wait behind them, all within its tenant's share of what uploads may hold ([ADR 0112](0112-runner-streams-journal-feed-and-intake-bounds.md)).
  A download reads up to four transfers ahead of its client and has one more on its way, and a JSON read answers with up to 32 MiB of contents as JSON text; both are counted among the tenant's unread answers until they have left the process, and a download that finds no room there goes on in pieces of 256 KiB ([ADR 0112](0112-runner-streams-journal-feed-and-intake-bounds.md)).
  This record first said that the runner holds at most one transfer per moving file, which was never so for a download.
- A JSON read that finds no room for its answer is refused `429 TENANT_BUSY`.
  So is every file call whose answer would count in a full share of its tenant's unread answers, before anything is done for it: one share is for listings, reads and downloads, and another for the calls whose answers are short.
- A JSON body of more than 16,384 values is refused `400 INVALID_BODY` before it is parsed.
- An append waits while another append to a file of the same sandbox runs, and the one running keeps its turn until it has ended, also when its client goes away first.
- The journal records no file call, as it records no forwarded inspect or terminal call; the paperwork contract is unchanged.
- `an_upload_whose_request_is_dropped_leaves_no_sibling_in_the_guest` covers both upload routes against a fake guest, and `an_undeclared_upload_reset_without_an_error_does_not_replace_the_file` a raw upload over HTTP/2 and TLS.
  The check of a declared length has no test of its own.
- `a_write_whose_first_bytes_are_refused_leaves_no_sibling` and `an_empty_upload_that_cannot_be_published_leaves_no_sibling_in_the_guest` cover the two failures decision 3 names, against the same fake guest; nothing was run on KVM.
- A modification time is the guest's word.
  The guest protocol admits at most `i64::MAX` seconds, the most a kernel counts, and an outcome with a later one is refused as malformed; formatting it is defined for every `u64`.
  As first built, neither held, and a guest that stated a larger one aborted the runner, because release builds abort on a panic.
- `an_append_that_may_have_landed_in_part_is_not_answered_as_one_to_retry`, `an_append_refused_inside_a_transfer_is_not_answered_as_having_added_nothing`, `an_append_that_creates_its_file_is_unsafe_to_retry_only_from_the_rename_on`, `formats_whole_seconds_without_a_fraction` and `a_modification_time_no_kernel_reports_is_refused` cover these; nothing was run on KVM.
- `an_upload_costs_what_its_length_does_however_it_is_cut` sends 8 MiB of padding in pieces of 256 bytes through the upload route, and `a_body_of_endless_parts_or_padding_is_not_held` checks the bound on parts and that no padding is kept.
- `a_file_replaced_while_it_is_read_is_not_returned_as_a_whole_one` covers a whole, a ranged and a tail read, a download, and a read from a guest below API level 2, whose file is replaced or grows between two records, and `appends_sent_at_once_all_land` covers three appends to a missing file; both use the fake guest, and nothing was run on KVM.

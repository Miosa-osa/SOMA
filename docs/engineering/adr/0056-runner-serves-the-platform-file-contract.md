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
   The check is on the text, as on the platform; the sandbox boundary remains the machine, and a symbolic link inside it reaches nothing a command in it could not.
3. Every write but an append to an existing file is published atomically, as the platform's guest daemon publishes one: the bytes fill a temporary sibling (`.soma-write-<random>`), the sibling gets its mode (`0644`, or the requested mode for a file the write creates), and one rename puts it over the target.
   A write that stops part way removes its sibling and leaves the target as it was, also an upload whose client went away.
   The upload runs to its end without the request, so one whose whole body had arrived is published.
   It asks for that removal whatever part of the write failed, also when no byte is known to have reached the sibling.
   As first built, a write whose first transfer failed after the guest had created the sibling, and an empty upload that could not be published, left the sibling behind.
   The removal is one request to the guest, and a guest that does not answer it, or a runner with no worker free to send it, keeps the sibling.
   A write with `append` to an existing file adds to the file in place, one transfer of at most 4 MiB at a time, and is not atomic.
   Its other writers hold the same file, so a copy renamed over it, or cutting it back after a failure, would take the file from under them.
   It is not safe beside another writer either.
   The guest's write names an offset, so the append writes from the size the file had when it began, and overwrites what another process adds after that, for as far as the append reaches.
   The size is that of the path itself, which the guest reports as 0 for a symbolic link, so an append to a link writes over the start of the file it names.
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
5. An upload is streamed.
   For an admitted key the transport hands the body over a bounded channel as it arrives, and does not read it at all until the route takes it, so a refused upload is answered with its body unread and `Expect: 100-continue` holds.
   A streaming multipart reader turns the body into events while holding less than one delimiter of look-behind; the file part is written one 4 MiB transfer at a time, each on a facade lease of its own, and published once the closing delimiter has arrived.
   A raw upload has no delimiter, so it is published only when its transport says the client ended the body: an HTTP/2 stream reset with `NO_ERROR` is not such an end, and neither is a body that ends short of its declared length.
   The destination must be known when the file part begins: a `path` field after the file part that names another destination is refused.
   An upload moves at most 500 MiB, the platform's bound.
6. A download is streamed.
   The file is stat'ed first, so a missing path or a directory is refused before a byte is sent and the answer carries `Content-Length`; the bytes then move one transfer at a time while the sandbox is held.
   A stream whose producer stops before its last byte is aborted by the transport (a reset on HTTP/2 and HTTP/3, a closed connection on HTTP/1.1), never ended, so a client never reads part of a file as the whole of it.
   The peer relay keeps that property across runners, and a streamed upload is never relayed: it is answered `421` with the owner's URL.

## Consequences

- A runner sandbox answers the platform's file calls on the runner's own host, with no control-plane hop.
  The control plane's routing (Caddy and the route shim) still has to send those calls to the runner; that work is outside this repository.
- Known differences from a Firecracker sandbox, each deliberate or forced by what the guest reports: a download is `application/octet-stream` rather than a type guessed from the name; a directory's size is reported as 0; `is_symlink` is always false, because the guest reports a link as neither file nor directory without naming it; a listing that the guest stopped early carries `"truncated": true`; set-user, set-group, and sticky bits are refused rather than set.
- The runner holds at most one 4 MiB transfer per moving file, and a JSON call at most 32 MiB of contents.
- The journal records no file call, as it records no forwarded inspect or terminal call; the paperwork contract is unchanged.
- `an_upload_whose_request_is_dropped_leaves_no_sibling_in_the_guest` covers both upload routes against a fake guest, and `an_undeclared_upload_reset_without_an_error_does_not_replace_the_file` a raw upload over HTTP/2 and TLS.
  The check of a declared length has no test of its own.
- `a_write_whose_first_bytes_are_refused_leaves_no_sibling` and `an_empty_upload_that_cannot_be_published_leaves_no_sibling_in_the_guest` cover the two failures decision 3 names, against the same fake guest; nothing was run on KVM.
- A modification time is the guest's word.
  The guest protocol admits at most `i64::MAX` seconds, the most a kernel counts, and an outcome with a later one is refused as malformed; formatting it is defined for every `u64`.
  As first built, neither held, and a guest that stated a larger one aborted the runner, because release builds abort on a panic.
- `an_append_that_may_have_landed_in_part_is_not_answered_as_one_to_retry`, `an_append_refused_inside_a_transfer_is_not_answered_as_having_added_nothing`, `an_append_that_creates_its_file_is_unsafe_to_retry_only_from_the_rename_on`, `formats_whole_seconds_without_a_fraction` and `a_modification_time_no_kernel_reports_is_refused` cover these; nothing was run on KVM.

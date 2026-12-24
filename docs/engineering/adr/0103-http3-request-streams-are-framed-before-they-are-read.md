# 0103 - HTTP/3 request streams are framed before they are read

Status: Proposed

## Context

The public runner serves HTTP/3 with `h3` 0.0.8 over `h3-quinn`.
`h3`'s `recv_data` answers `None` for three different things: the end of the request stream, a DATA frame with no payload, and a stream the client finished part of the way through a DATA frame.
Nothing in its public interface tells them apart.

The first reading of that `None` ended a body at an empty DATA frame, so a request was answered from a body the client was still sending.
The fix for that read empty frames through and then asked `h3` for the trailers to prove the end.
In the third case `h3` still holds an unfinished frame, and asking it for the next frame trips an assertion in `FrameStream::poll_next`.
The release profile sets `panic = "abort"`, so one request from any admitted key, on any route that takes a body, would have ended the runner process and every tenant's connections with it.
This was found by reading the `h3` source and was not observed on a host.

A request stream is a client's bytes, and the project treats them as hostile input.

## Decision

The runner gives `h3` its own QUIC connection type, `runner::quic_connection::Connection`, in place of `h3_quinn::Connection`.
It differs in two places.
It accepts request streams on `quinn` itself, because `h3_quinn` does not tell that a client stopped the answer before the answer is written ([ADR 0115](0115-platform-only-host-routes-and-admission-refusals.md)).
And the receiving half of every request stream follows the stream's frames as the bytes arrive, before `h3` reads them.

- A DATA frame with no payload is taken out of the stream.
- A stream the client finishes inside a frame, header or payload, is reported to `h3` as a stream failure and never as an end.
- A frame type that carries no length, the WebTransport stream marker, is reported as a stream failure.
  The runner does not negotiate WebTransport.
- Every other byte is passed on unchanged and in order.

After this a `None` from `recv_data` means the body has ended, and the runner asks `h3` for nothing after it.
`recv_trailers` is no longer called, so the assertion cannot be reached from the body path.

The runner also holds an HTTP/3 body to the `Content-Length` its request declared.
HTTP/3 frames a body without that header, so `h3` does not compare them, and a body of another length is a malformed request under RFC 9114 section 4.1.2.

- On a route whose body is read whole, the request stream is reset with `H3_MESSAGE_ERROR` and the request is not served.
- On the streamed upload route, the body ends with the fault a broken connection gives, and the upload is refused as interrupted.
- A stream that fails or ends inside a frame while its body is read is reset with `H3_REQUEST_INCOMPLETE`, and one with a frame the runner refuses with the code of that refusal ([ADR 0112](0112-runner-streams-journal-feed-and-intake-bounds.md)).

## Consequences

- No route, field or error code changes, so the API version is unchanged.
  The change is in what the HTTP/3 transport accepts.
- An HTTP/3 client whose `Content-Length` disagrees with the body it sends was served before and is reset now.
  HTTP/1.1 and HTTP/2 already refuse such a request in `hyper`.
- A DATA frame with no payload is dropped wherever it stands, which includes before the request's HEADERS frame, where RFC 9114 calls for a connection error.
  The runner is more lenient than the RFC there, and nothing is served from such a frame.
- The count of empty frames read through in a row is gone, because none reaches `h3`.
  A client that sends only empty frames is ended by the time limits a body already has.
- The framing check reads a frame's type and length the way `h3` does, and `h3` still decodes every frame itself.
  A future `h3` that exposes the end of a stream would let the adapter be removed.
- The header of each frame is copied, at most sixteen bytes, and payload bytes are passed on without a copy.

## Evidence

`an_http3_body_cut_short_is_refused_and_the_runner_keeps_serving` in `crates/soma-api/tests/runner/h3_truncated.rs` writes raw frames on a QUIC stream to the public listener.
It sends a DATA frame that declares more bytes than the stream carries, and a whole frame shorter than the request's `Content-Length`, and checks that neither launches a sandbox and that the next HTTP/3 request is served.
The tests in `crates/soma-api/src/runner/quic_frames.rs` cover a frame header split across chunks and a stream that stops inside a header, a length and a payload.
`an_empty_http3_data_frame_does_not_end_the_body` in `crates/soma-api/tests/runner/contract.rs` still covers the empty frame.
The tests ran on a development host against a stand-in for the engine, and say nothing about KVM.

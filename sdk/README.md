# SOMA SDKs

SOMA has a Rust library, a command line and an MCP server. None of those is
what an application developer reaches for. Every other sandbox provider ships a
Python and a JavaScript SDK, and that is how anyone actually uses one.

This directory closes half of that gap.

```
sdk/
  python/   the Python SDK (this is real)
```

## What exists

`sdk/python` is a dependency-free Python package that drives the `soma` binary
through its stable `soma.cli.v1` JSON envelope. It follows the ComputeSDK
provider surface, because MIOSA is already a listed ComputeSDK provider and that
interface is the specification worth matching.

| Contract operation | Status | Backed by |
| --- | --- | --- |
| `sandbox.create` | supported | `soma machine launch` |
| `sandbox.getById` | supported | `soma machine inspect` |
| `sandbox.list` | supported | `soma machine list` |
| `sandbox.destroy` | supported | `soma machine destroy` |
| `runCommand` | supported | `soma machine exec`, or `soma run` one-shot |
| `filesystem.readFile` | supported | `soma machine file read` |
| `filesystem.writeFile` | supported | `soma machine file write` |
| `filesystem.mkdir` | supported | `soma machine file mkdir` |
| `filesystem.readdir` | supported | `soma machine file list` |
| `filesystem.exists` | supported | `soma machine file exists` |
| `filesystem.remove` | supported | `soma machine file remove` |

Beyond the contract, the SDK also exposes `stop()`, `inspect()`, `version()`
and `doctor()`, because the CLI has them and callers need them.

## What it refuses

An operation the command line cannot do raises `NotSupportedYet`, naming the capability.
It does not return an empty list, an empty string, or a `False`.
Today that is only `mkdir` without its parents, because `soma machine file mkdir` always creates them.

The file operations use the guest control protocol and never run `cat` or `base64` inside the guest.
That would only work on images that ship those tools, and it would have none of the protocol's bounds.

## The JavaScript SDK

Not written. One SDK done well beats two done badly, and the second one is
mostly translation once the first has settled the hard questions: which
operations are honest, how the envelope decodes, where the refusals sit.

When it is written, it mirrors this package one-to-one:

* Same provider surface, in JavaScript casing: `create`, `getById`, `list`,
  `destroy`, `runCommand`, `filesystem.readFile` and the rest.
* Same refusals, as a `NotSupportedYet` error carrying the same `capability`
  string, so the two SDKs disagree about nothing.
* Same envelope decoding: one `soma --format json` process per operation,
  base64 output fields decoded to `Buffer`, the declared `byte_length`
  verified, an unknown `schema` rejected.
* Same treatment of a nonzero guest exit: a result carrying `exitCode`, not a
  thrown error, even though the CLI labels it `guest_nonzero`.
* Same seam for tests: the child-process call injected, so the suite runs with
  no KVM.
* Same absence of dependencies. Node's `child_process` is enough.

The Python package is the reference. Anything the JavaScript SDK would have to
invent is a signal that the CLI, not the SDK, is the thing to change.

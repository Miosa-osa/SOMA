# ADR 0061 - Install certified Generations from private staging

## Status

Accepted for the host publication tool.

## Decision

The host publisher stages complete entries in a private `.incoming` directory inside the configured prepared root.
It supplies the approved digest-pinned OCI reference and Generation ID to `install_generation`.
The installer checks the staged entry's identity and fully verifies the manifest and referenced contents, including the OCI digest.
A same-filesystem move that refuses replacement publishes the entry under the reference hash.
Installers serialize changes to the root and refuse duplicate reference claims or substitution of an existing Generation.

The publisher owns the prepared root and its staging subtree, including the extraction and file permissions.
The runtime may read the published entry immediately, and a partially transferred entry remains outside its scan.
Runner admission also checks digest-pinned references against the certified OCI manifest during both local lookup and worker handoff.
Runtime discovery and pruning exclude the reserved staging directory.
Template version approval in MIOSA is a separate control-plane operation.

For a host which has the OCI layout locally, `scripts/publish-template-generation.sh` runs the release compiler, captures the boot snapshot, and invokes the atomic installer.
Each run holds a lock on its staging directory, and the next run removes the staging directories that no run holds, which a killed run leaves behind.
The caller supplies the approved OCI reference and memory size, as well as the verified release bundle, kernel, and filesystem tools.
The image is booted in the jail of the host's sandboxes, so the caller also exports the jail settings of `soma-api`, and is refused without them ([ADR 0120](0120-paused-sandboxes-outlive-a-reboot-and-capture-runs-in-the-jail.md)).
The command emits the installed Generation ID on standard output only after verification and publication succeed.
The MIOSA caller must record that ID against the exact build and obtain host launch evidence before advertising the template on SOMA.

The installer writes `publication.json` into the verified staged entry before the move.
It records the pinned OCI reference, Generation ID, and exact CPU, memory, and writable disk shape from the certified manifest.
A host inventory reader may report the receipt from the protected installed directory.
This is installation evidence only, and runner admission still verifies the Generation independently.
An identical retry may add the receipt to a previously installed entry after verifying its contents again.

When the prepared root has setgid and grants read and traverse permissions to its group, the installer grants that group traverse access to the published entry and read access to its three inventory files.
The installer leaves the snapshot and store permissions as supplied.
An operator can assign the prepared root to the observing service's group without granting that service write access or making the incoming directory readable.

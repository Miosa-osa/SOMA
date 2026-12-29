# 0106 - A command ends when its process group lets go of its output

Status: Proposed

## Context

The guest agent runs each command in a process group of its own and reads its output from two pipes.
It ended a command 100 milliseconds after the command's own process exited, and then killed the group.
`sh -c 'worker & echo started'` therefore returned status zero with the worker's output cut off and the worker killed.

Three other rules of the same executor changed in the same rounds and were written down nowhere.
A command whose own process was still running at its deadline was reported as killed by signal 9, which is what the agent did to it and not what happened to the command.
The sweep after a command that ran over killed every process in the guest, the caller's terminal and earlier daemons included.
A control session that reconnected left the terminal of the previous caller open, with jobs nobody could name any more.

## Decision

The rules are in `crates/soma-guest-agent/src/executor.rs`, its submodules `pipes`, `source`, `lapse`, `writers` and `wait`, and in `crates/soma-guest-agent/src/survivors.rs`.

### When a command is over

- A command is over when its own process has exited and no live member of its process group holds its standard output or standard error pipe.
- Output written by such a member after the command's own process exited is delivered.
  The command ends when the last holder closes the pipe or exits, and reports the status of its own process.
- Output a member left in a pipe before it let go is delivered too, however slowly the caller takes it.
  When the agent first finds that no member holds a pipe, it counts the bytes in each pipe once more and reads that many before the command ends.
  Bytes of that count still unread at the command's deadline make the command a timeout.
  Bytes of a count that are no longer in the pipe are not owed: before each read of owed bytes the agent lowers what it owes to what the pipe holds.
  Only the agent is meant to read these pipes, but a process running as root in the guest can open the agent's reading end and take bytes first.
  As first built the count was never lowered, so after such a read the agent polled the pipes without a timeout, at its realtime priority, until the command's deadline and then reported a timeout; a review found it by reading.
  As first built, the bytes owed were counted once, when the command's own process exited, and a wait that lapsed with no holder ended the command with no last read: what a member wrote after that count and left behind, up to a pipe-full for each stream, was dropped with the status of a clean exit.
- A member that still holds a pipe at the command's deadline makes the command a timeout.
  Before, the command reported its own process's status, the output was cut and the member was killed.
- A process outside the group that holds a pipe is waited for at most 100 milliseconds after the exit, as before.
  What it left in a pipe by the end of that wait is no longer dropped.
  The count taken when the group is found to hold no pipe is of the whole pipe, and a pipe does not say who wrote a byte.
  Up to one pipe capacity of such a process's output, 64 KiB by default and more if a holder enlarged the pipe, is therefore delivered after the wait, charged to the output allowance and bounded by the deadline.
  Limiting the count to commands that had another group member was rejected: a member that wrote and exited before the first reading leaves nothing to tell that it existed.
- A group member that holds neither pipe is not waited for.
- When a command exits cleanly (`Exited(0)`) with its group no longer holding either output pipe, remaining group members receive `SIGHUP` after the leave grace, so ordinary background jobs terminate while daemons detached with `setsid` or `nohup` survive. Non-zero exits, signal deaths, timeouts, output limits, and sink failures send `SIGKILL` to the group.

The agent finds a holder by reading the guest's process table, at most once in 100 milliseconds, and only after the command's own process has exited with a pipe still open.
It compares the link text of each descriptor under `/proc/<pid>/fd` with the name of its own pipes, and calls `stat` on nothing a guest process opened.
A process whose first thread has exited is judged by the descriptors of its other threads.
A reading during which a member disappeared is not believed: the table is read again, up to eight times, and a group that never settles counts as still holding.
A reading has the limit of every drain, 100 milliseconds past the command's deadline.
The limit is checked before every entry of the process table, of a member's thread list and of a descriptor list, including the second listing that confirms a pass.
A reading that reaches the limit starts no further read and counts as still holding, which ends the command as a timeout.
What can finish after the limit is the single read already under way and, for the entry it belongs to, the lookups in two sorted sets of process identifiers.
As first built, a pass sorted the whole listing and compared every member it found gone against an unsorted list of all it had seen gone, and neither step asked about the limit; a review found that by reading.
A pass now visits the members in the order `/proc` lists them and not by ascending process identifier, which changes no answer.

### What a timeout is, and what it kills

- A command whose own process was still running at the bound is killed and reported as `TimedOut`.
  `Signaled(9)` is now reported only for a command that something else killed with that signal.
- The end of a command that hit its deadline, overflowed its output or lost its sink no longer kills every process in the guest.
  It kills what the command itself started: processes born at or after the command began that no older parent, process group or session ties to earlier work.
  Start times are read in ticks of 10 ms, and a process born earlier in the tick the command began in counts as born with the command.
  A daemon an earlier command started in that same tick can therefore be killed by the timeout of the next one, unless the survivor list names it.
  The shell of the open terminal is exempt from that: the agent holds it and opens it only between commands, so the sweep takes it as older whatever its start time reads, and spares it, its session and what descends from it.
- A process named in `/run/soma/survivors`, by its id, its group or its session, or living in a cgroup named there, is spared.
  The list is believed only as a regular file of at most 1 MiB; anything else at that path spares nothing.
  A line that is not UTF-8 is ignored like any other line that names nothing; before, it voided the whole list.
- Process names, cgroup paths and mount points are read from `/proc` as bytes and need not be UTF-8.
  The kernel cuts a process name at 15 bytes, even inside a character, and before, a process with such a name was read as gone: the sweep left it, a terminal close missed it, its output was dropped, and the children of an older daemon named like that could be killed.
- A listed process that is gone when its row is read may have left a child the listing does not name, so the sweep, and the close of a terminal, read the table again the first time each such process is seen, within the same time limit.
  A kernel thread has no row either, so on a guest every sweep and every close costs at least one more reading of the table.
  A stray that forks and exits faster than the table is read can still be alive when the limit passes.
- The sweep has 150 ms, and it asks the clock before each process it reads and reads each once a pass.
  A guest with more processes than that time reads keeps the strays the sweep did not reach.
  Before, one pass always ran to its end, however long the guest had made it, and the report of the command came too late for its session.
  One reading of the process table is still outside that time: when the shell of an exited terminal is kept unreaped, collecting the other children reads the whole table once.
- A timeout caused by a group member that held a pipe is a timeout like any other, so it also ends what the command moved out of its group.
  `sh -c 'setsid server >/dev/null 2>&1 & tail -f log & echo up'` used to return zero with `server` alive, and now times out and loses `server`.

### What the agent reads from paths the workload controls

- The agent opens the survivor list, `/etc/passwd`, `/etc/hosts`, the warm list and each file it warms without waiting, and takes only a regular file (`crates/soma-guest-agent/src/contained_read.rs`).
  Before, a FIFO at one of those paths held the agent, which serves every request on one thread.
- A command that names a user is refused when `/etc/passwd` is not a regular file or is over 4 MiB, exactly as when the file has no such user.
  The agent decides that before it starts a process, reports it as agent failure 2 (`TerminalStatus::AGENT_REFUSED_INVOCATION`) and serves on, so the sandbox is kept and the caller reads a refusal that is not retryable: `400 workload_rejected`, or `400 WORKLOAD_REJECTED` with `sandbox_alive` from the public runner.
  The same holds for a program, argument, environment or working directory outside the agent's own bounds.
  Before, the host read that report as a broken agent and released the sandbox, so a misspelt user name cost the caller its machine; a review found that by reading.
  An agent failure for a process group the agent could not identify, or for an ending it could not name, still ends the sandbox, because something ran.
- An `/etc/hosts` that is not a regular file or is over 4 MiB is left as it is, and the boot tuning line reports it.
  One that is not UTF-8 keeps its content when the `localhost` line is added at boot; before, that line replaced it.
- A warm list that is not a regular file or is over 1 MiB is ignored, and the conventional paths are warmed.
- Repair writes `/etc/hostname`, `/etc/machine-id`, `/etc/resolv.conf` and `/etc/hosts` in place when a regular file is there, opened without waiting and without following a link, and otherwise as a new file that is renamed into place.
  Before, all but the machine identity were opened whatever they were, so a FIFO at one of them held the agent on a fork or a resume, and a link was followed.
  A link or a FIFO at one of these paths is now replaced by the file.
  Every resume of a parked sandbox with a network writes the last two, whether or not its network changed.
  A fork whose network is that of its source, as when neither holds a lease, writes `/etc/hosts` too; before, that file still named the source.
  A fork, every resume of a parked sandbox, and a resident reconnect whose network changed replace only the line that is exactly the previous address and the previous hostname, and keep every other line byte for byte.
  The agent keeps the address and hostname a sandbox was parked with in its own memory, so a resume knows which line is its own; only a first boot writes the whole file.
  On a resume that line keeps the hostname the sandbox was parked with, because the kernel keeps it too ([ADR 0034](0034-per-sandbox-state-and-suspension.md)).
  An agent built before this named the resumed Instance there, so a program could not look up its own hostname.
  The resume was tested on the files alone, and none of this was run on KVM.
  A missing `localhost` line is added at the top, and a missing line of the previous identity means that the new one is added at the end.
  Before, the whole file was replaced with those two lines, so lines the workload had written were lost.
  A line to which the workload added a name is the workload's and stays, so it can still name the source.
  A file that is a link, is no regular file or is over 4 MiB is not read, and becomes the two lines as before.
  A fork of a guest whose file cannot be written, for example one made immutable, still fails.
  A first version renamed a new file over all four each time; a review found that this failed the resume of a sandbox whose disk was full or that had mounted a file of its own on one of the paths, and left a container that had mounted the old file with the old content.
  The file in place keeps its owner and mode, and the new bytes go over the old ones before the rest is cut off, so a file that fits the blocks it has needs no free one.
  The repair still fails when the disk is full and one of the files is missing, empty, a link or a FIFO, and when a mount on one of the paths is read-only or no regular file.
- None of this helps when the path lies on a file system that a guest process serves (FUSE).
  Every open, read and rename there waits for that process, whatever the open flags are, and the time limit of the sweep starts to count only between reads.
  A guest that does this to itself holds its own agent until the host's limits end the session or the machine; refusing every path that crosses a mount would also refuse volumes and `/run`.
  Starting a command waits there too, when its working directory or its program is on such a file system: the agent waits for the new process to run its program, and the command's own timeout is not looked at until it does.
  A command whose start is held past its timeout and the host's delivery grace therefore costs the sandbox, where every other command that runs over is reported as `TimedOut`.
  A deadline on the start alone would not keep the sandbox.
  A process that waits for an answer the file system has already been asked for does not end when it is killed, and for a command that names no user the C library the agent is built with holds a process-wide lock until the new process runs its program, so every later command would wait behind it.
  The first was read from the kernel's source and the second from the library the toolchain ships; neither was tried.

### What the agent waits for and holds

These were found by reading in a later review, and hold for Generations built with the agent that carries them.

- A shutdown or restart asked for inside the guest gives processes 3 seconds to exit, and ends earlier when none is left that can.
  Before, it counted the kernel's own threads, which never exit, so every such shutdown took the whole 3 seconds.
- A terminal opened before any command gets the descriptor limit commands get, 65,536, where it kept 1024.
- The agent counts the output of a running command and keeps no copy of it, where it kept all of it until the command ended.
- A listing without details ends before it would overflow one record and says that more remain, as the detailed one does.
  Before, a directory of long names overflowed the record and ended the agent's session, which costs the sandbox.
  A host built before the detailed listing asks for one, and so does a current host when the guest's agent is below API level 2.
  Those agents are older than this fix, so a sandbox of such a Generation is still lost to a directory of long names until the Generation is rebuilt.

### A reconnected session closes the terminal

When the control session fails with an I/O error and a new one is established, the agent closes the terminal session as a close request would, jobs included.
The caller that held it is gone and its successor cannot name it.

A close also ends a job whose first thread has exited while its others run on.
The kernel shows such a process as exited, and it was never signalled before.

### The persistence gate

`scripts/persistence-gate.sh` starts its background process in gate 1 with `setsid sleep 600 >/dev/null 2>&1 &`.
The gate now fails when that process is not running before the stop, and an adapter answers `pgrep -f '[s]leep 600'`.

The gate and the Step A adapter it is run through were corrected in a later round.
`scripts/stepa-gate/host-api.sh` had no `read` call, the adapter sent one, and the gate discarded the adapter's standard error, so gates 1 to 3 reported changed content on every run and the Step A gate could not pass; it failed closed.
The helper now has the `read` call, and its delete and its create from standard input exit non-zero on an answer outside the 200s, where they discarded it.
`scripts/persistence-gate.sh` shows the adapter's standard error, reports a read the adapter could not make as a failed read and not as changed content, and fails gate 1 when the check for a surviving process itself fails, which it used to read as no survivor.
Both reported green for things that did not happen, and a later round closed that.
Gate 2 passed on a host that never rebooted, because the adapter discarded the reboot's status and nothing looked at the boot; the gate now compares the host's boot identity around the reboot, and the soma-api invocation around the gate 3 restart, and fails when it did not change.
The helper checked only the HTTP status of a command, so a command that failed in the guest read as done; it now fails unless the guest command exited zero, and each gate writes a payload of its own so that an earlier gate's file cannot stand in for a lost write.
An adapter must therefore answer two more calls, `boot-id` and `api-id`.
The runtime digest in a Step A report is that of the binary the running `soma-api` was started from, and the sequence ends when it cannot be read; before, it was that of the bundle on disk, which may not be what runs.
Gates 2 and 3 start the service again, from whatever binary is installed by then, so the gate asks for that digest once more after the gates, through a third call, `runtime-digest`, whenever it is given a host, and fails when the answer is another one or cannot be read.
Gate 2 is expected to fail on a host whose state directory does not outlive a reboot.
The service's record of who owns the volume is gone then, the gate runs as a tenant that is not the platform and creates without attaching again, and such a create is answered `VolumeMissing` until the tenant attaches the volume again ([ADR 0053](0053-durable-data-volume.md)).
That was read from the scripts and the code, and it fails closed.
`scripts/stepa-gate.sh` ends when the build host could not send the whole prepared entry; before, files it could not read were missing from the copy and from the manifest made of that copy.
None of this was run against a host: the contracts below use a fake API and an ssh stub.

## Consequences

- `sh -c 'sleep 1000 & echo hi'` runs to its timeout where it returned zero in about 100 milliseconds.
  A background process meant to outlive its command must close stdout and stderr and either leave the group (`setsid`) or ignore `SIGHUP` (`nohup`) before its command exits zero.
  The agent waits up to 250 milliseconds for group members to leave or finish `nohup` setup before signalling the group, and only when the command left something in it.
  Before, `setsid server >log 2>&1 & echo up` lost the server on KVM five times out of five, because the command was over before `setsid` had run.
  Redirecting both its standard output and standard error without `setsid` or `nohup` still ends the background job with `SIGHUP` after those 250 milliseconds.
  `nohup` alone without redirecting stdout and stderr still leaves pipes open (since a command's outputs are pipes, not a terminal), so `sh -c 'nohup server & echo up'` still runs to its timeout and is killed with `SIGKILL`.
  One that leaves the group or uses `nohup` redirects both as well, for the reason the consequence on a detached process below gives.
- A group that keeps starting short-lived processes after the command's own process exited is treated as still holding the output and runs to its deadline, even when that loop redirected its output.
- A command can end up to 100 milliseconds later than before when a group member exits during a check, and on a guest with heavy unrelated process churn occasionally another 100 milliseconds later.
- A process that forks a holder and closes its own copy twice within one reading of the table can still be missed; `writers::held` states this.
- A command whose detached process keeps writing to an inherited pipe, such as `sh -c 'setsid logger-daemon & exit 0'`, can report the output limit or `TimedOut` where it reported its exit status.
  That happens when the pipe-full counted after the wait does not fit the remaining output allowance, or the caller does not take it before the deadline.
  Either status runs the sweep, which kills the detached process unless `/run/soma/survivors` names it.
  A detached process that keeps the command's pipes takes that risk; one that also redirects its standard output and standard error does not.
- A caller that matched on `Signaled(9)` to detect a command that ran over must match on `TimedOut`.
- A caller whose terminal survives a reconnect of the control session must open a new one.

## Upgrade and rollback

The guest agent is built into each Generation.
A Generation published before this change keeps the old agent and its rules, whatever the host runs, until it is rebuilt.
A host therefore serves both behaviors at once while old Generations are in use, and a caller cannot tell from the answer which agent ran the command.
Rolling the host back changes nothing for a Generation that already carries this agent.
The number of the refused invocation is the one the agent already sent, so a host of this build keeps the sandbox with an older agent too, and an older host releases it whatever the agent.

## Evidence

The authors of the changes reported these tests as passing.
They run the executor on the host, not in a guest.

- `output_written_in_the_group_after_the_command_exited_is_delivered`, `a_group_member_that_gave_the_pipes_up_is_not_waited_for` and `a_group_member_that_holds_the_pipes_past_the_deadline_makes_the_command_a_timeout` cover the completion rule.
- `output_a_group_member_left_in_the_pipe_before_it_went_is_delivered_to_a_slow_sink`, `output_left_in_the_pipe_at_the_deadline_makes_the_command_a_timeout` and `a_group_that_let_go_is_done_only_after_what_it_left_was_counted_and_read` cover the count taken when the group lets go.
- `a_pass_whose_time_runs_out_reads_no_further_member_and_answers_as_held` and `the_shipped_reading_of_a_member_answers_as_held_wherever_its_time_runs_out` cover the time bound on a reading, the first with a scripted table and both with a clock the test steps.
  Neither measures how long one read of a large `/proc` takes, and no test measures the lookups that replaced the sort and the list.
  The second test counted the descriptors of a child directly after `spawn` returned and failed once for a reviewer (6 against 15) and passed on every rerun.
  `spawn` can return before the kernel has closed the descriptors the test process marked close-on-exec, so the count could be of a table the reading no longer found.
  The child is now a shell that reports that it runs before anything is counted, and then waits on its standard input.
  After that change the two tests passed in 25 runs of their module and 7 runs of the executor tests on one Linux x86_64 host; the earlier failure was not reproduced there before or after.
- `bytes_another_reader_took_are_not_polled_for_until_the_deadline` covers owed bytes that another reader took, through the output loop with a second reader of the same pipe; without the recount it runs to its deadline and fails.
- `a_process_that_left_the_group_and_gave_the_pipes_up_outlives_a_command_that_ends_at_once` runs the gate's command shape.
- `a_pipe_is_told_by_its_link_text_and_a_file_named_like_one_is_not_a_pipe`, `a_process_whose_first_thread_has_exited_still_holds_what_its_other_threads_do` and `a_pass_in_which_a_member_went_is_not_believed_and_the_next_one_finds_its_child` cover the holder check.
- `terminal_precedence_is_limit_then_deadline_then_ending` covers the status.
- `a_command_that_ran_over_takes_only_what_it_started_and_nothing_listed` and `the_command_sweep_keeps_the_listed_survivor_and_kills_and_collects_the_stray` cover the sweep, the second over a process table limited to the test's own children.
- `a_fifo_is_refused_without_waiting_and_a_file_is_read_whole_or_not_at_all` covers the reads of paths the workload controls.
- `a_fifo_where_an_identity_file_goes_is_replaced_and_never_opened`, `a_fifo_where_a_names_file_goes_is_replaced_and_never_waited_for`, `a_replacement_follows_no_link_and_opens_nothing_that_is_beside_it` and `a_names_file_is_written_where_it_is_when_no_file_can_be_made_beside_it` cover the writes, in a directory of the test's own.
  The last one blocks the name of the new file with a directory; no test here fills a disk or mounts a file.
- `a_process_whose_name_the_kernel_cut_inside_a_character_has_a_row` and `a_member_whose_name_is_not_utf8_still_holds_the_pipe_it_inherited` cover names that are not UTF-8, each with a real process.
- `a_listed_process_that_went_before_it_was_read_costs_one_more_pass_which_finds_its_child` covers the further reading of the sweep, and `a_job_that_ended_under_a_reading_is_worth_one_more_and_its_child_is_then_found` that of a terminal close, over a scripted table.
- `a_held_terminal_shell_and_its_job_are_spared_when_the_times_say_they_are_the_commands` covers a terminal opened in the tick of the command, with a real shell whose start time is not before the command's.
- `a_fork_names_itself_in_the_hosts_file_when_nothing_of_its_link_changed` covers the hosts file of such a fork and that a plain reconnect leaves the file alone, in a directory of the test's own.
- `a_fork_keeps_every_line_of_the_hosts_file_but_the_source_s_own` covers the lines that are kept, and the files that are not read.
- `closing_ends_a_job_whose_first_thread_has_exited` covers that close, with a real process.
- `a_deep_line_of_descent_is_walked_once_and_a_pass_stops_when_its_time_does` counts the reads of a pass over a scripted table; no test measures how long a sweep takes.
- `scripts/tests/persistence-gate-contract.sh` covers the gate against a fake adapter, with cases for a read that cannot be made, a survivor check that fails, a write that is dropped, a reboot and a restart that did not happen, and a restart into another binary than the one the evidence names.
- `scripts/tests/stepa-gate-contract.sh` drives every adapter call, write, read, exec, stop, start, reboot, api-restart, the two identities, the runtime digest and an unknown one, through the generated adapter and the real helper against a strict ssh stub and a fake API, and runs gates 2 and 3 through them; before, it exercised `start` alone.
  Its first-phase ssh stub still answers unknown preflight probes with success, by design.

The sweep after a timeout runs only when the agent is PID 1, so the kill of a detached process after a held-pipe timeout was not observed.
No test closes a terminal through a reconnect.
The author of this record did not rerun the tests.
Nothing was run inside a guest, and nothing was run on KVM.

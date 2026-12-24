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

The rules are in `crates/soma-guest-agent/src/executor.rs`, its submodules `pipes`, `lapse`, `writers` and `wait`, and in `crates/soma-guest-agent/src/survivors.rs`.

### When a command is over

- A command is over when its own process has exited and no live member of its process group holds its standard output or standard error pipe.
- Output written by such a member after the command's own process exited is delivered.
  The command ends when the last holder closes the pipe or exits, and reports the status of its own process.
- A member that still holds a pipe at the command's deadline makes the command a timeout.
  Before, the command reported its own process's status, the output was cut and the member was killed.
- A process outside the group that holds a pipe is waited for at most 100 milliseconds after the exit, as before.
- A group member that holds neither pipe is not waited for.
- Every member left in the group is killed when the command ends, as before.

The agent finds a holder by reading the guest's process table, at most once in 100 milliseconds, and only after the command's own process has exited with a pipe still open.
It compares the link text of each descriptor under `/proc/<pid>/fd` with the name of its own pipes, and calls `stat` on nothing a guest process opened.
A process whose first thread has exited is judged by the descriptors of its other threads.
A reading during which a member disappeared is not believed: the table is read again, up to eight times, and a group that never settles counts as still holding.

### What a timeout is, and what it kills

- A command whose own process was still running at the bound is killed and reported as `TimedOut`.
  `Signaled(9)` is now reported only for a command that something else killed with that signal.
- The end of a command that hit its deadline, overflowed its output or lost its sink no longer kills every process in the guest.
  It kills what the command itself started: processes born at or after the command began that no older parent, process group or session ties to earlier work.
- A process named in `/run/soma/survivors`, by its id, its group or its session, or living in a cgroup named there, is spared.
- A timeout caused by a group member that held a pipe is a timeout like any other, so it also ends what the command moved out of its group.
  `sh -c 'setsid server >/dev/null 2>&1 & tail -f log & echo up'` used to return zero with `server` alive, and now times out and loses `server`.

### A reconnected session closes the terminal

When the control session fails with an I/O error and a new one is established, the agent closes the terminal session as a close request would, jobs included.
The caller that held it is gone and its successor cannot name it.

### The persistence gate

`scripts/persistence-gate.sh` starts its background process in gate 1 with `setsid sleep 600 >/dev/null 2>&1 &`.
The gate now fails when that process is not running before the stop, and an adapter answers `pgrep -f '[s]leep 600'`.

## Consequences

- `sh -c 'sleep 1000 & echo hi'` runs to its timeout where it returned zero in about 100 milliseconds.
  A background process meant to outlive its command must leave the group, with `setsid`, or redirect both its standard output and standard error.
- A group that keeps starting short-lived processes after the command's own process exited is treated as still holding the output and runs to its deadline, even when that loop redirected its output.
- A command can end up to 100 milliseconds later than before when a group member exits during a check, and on a guest with heavy unrelated process churn occasionally another 100 milliseconds later.
- A process that forks a holder and closes its own copy twice within one reading of the table can still be missed; `writers::held` states this.
- A caller that matched on `Signaled(9)` to detect a command that ran over must match on `TimedOut`.
- A caller whose terminal survives a reconnect of the control session must open a new one.

## Upgrade and rollback

The guest agent is built into each Generation.
A Generation published before this change keeps the old agent and its rules, whatever the host runs, until it is rebuilt.
A host therefore serves both behaviors at once while old Generations are in use, and a caller cannot tell from the answer which agent ran the command.
Rolling the host back changes nothing for a Generation that already carries this agent.

## Evidence

The authors of the changes reported these tests as passing.
They run the executor on the host, not in a guest.

- `output_written_in_the_group_after_the_command_exited_is_delivered`, `a_group_member_that_gave_the_pipes_up_is_not_waited_for` and `a_group_member_that_holds_the_pipes_past_the_deadline_makes_the_command_a_timeout` cover the completion rule.
- `a_process_that_left_the_group_and_gave_the_pipes_up_outlives_a_command_that_ends_at_once` runs the gate's command shape.
- `a_pipe_is_told_by_its_link_text_and_a_file_named_like_one_is_not_a_pipe`, `a_process_whose_first_thread_has_exited_still_holds_what_its_other_threads_do` and `a_pass_in_which_a_member_went_is_not_believed_and_the_next_one_finds_its_child` cover the holder check.
- `terminal_precedence_is_limit_then_deadline_then_ending` covers the status.
- `a_command_that_ran_over_takes_only_what_it_started_and_nothing_listed` and `the_command_sweep_keeps_the_listed_survivor_and_kills_and_collects_the_stray` cover the sweep, the second over a process table limited to the test's own children.
- `scripts/tests/persistence-gate-contract.sh` covers the gate against a fake adapter.

The sweep after a timeout runs only when the agent is PID 1, so the kill of a detached process after a held-pipe timeout was not observed.
No test closes a terminal through a reconnect.
The author of this record did not rerun the tests.
Nothing was run inside a guest, and nothing was run on KVM.

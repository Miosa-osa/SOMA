//! The create that waits for its sandbox to be up before it answers.
//!
//! It lives apart from the create that answers early so that each path is one readable piece: this
//! is the one a create-and-run takes, because its command runs on the machine the launch built.

#[allow(
    clippy::wildcard_imports,
    reason = "this module is its parent's body moved wholesale; naming every import would obscure it"
)]
use super::*;
use soma::FileCaller;

/// The stable codes a launch fails with when the host cannot give the network a create asked for:
/// no broker, or none that can be reached (`unsupported_backend`), a broker that refused the
/// policy (`workload_rejected`), or one that failed at its own work or did not complete the
/// exchange (`backend_unavailable`). A broker with no lease left is not one of them: its
/// `capacity_exhausted` says the host is full now, which is retryable like any full host.
const EGRESS_REFUSALS: [&str; 3] = [
    "unsupported_backend",
    "workload_rejected",
    "backend_unavailable",
];

/// The code of a create-and-run whose tenant came to its share of unread answers before the launch.
const ANSWERS_UNREAD: &str = "answers_unread";

/// What the facade call of one waiting create came to.
type Launched = Result<(Result<CreateOutcome, &'static str>, CallTiming), Busy>;

/// The create's journal line, completed from what its launch came to.
///
/// The answer takes its line and its status from here, and so does a create whose request went
/// away, so the two cannot record one launch differently. `networked` says the create asked for a
/// network only a broker can give.
fn journaled(mut entry: Entry, outcome: &Launched, networked: bool) -> Entry {
    match outcome {
        Ok((Ok(created), _)) => {
            entry.status = 201;
            entry.launch = LaunchPreparation::of(created.receipt.preparation());
        }
        Ok((Err(code), _)) if networked && EGRESS_REFUSALS.contains(code) => entry.status = 409,
        Ok((Err(ANSWERS_UNREAD), _)) => entry.status = 429,
        Ok((Err(_), _)) => entry.status = 503,
        Err(_busy) => {
            entry.status = 429;
            entry.refusal = Some(RefusalKind::RuntimeBusy);
        }
    }
    entry
}

impl Runner {
    /// Launches one sandbox, waits for it, and answers the create that asked for it.
    ///
    /// This is where a create-and-run happens. Its command was built while the create body was
    /// parsed, and it runs here, on the same facade lease and the same call the launch was made
    /// on: the machine is the one that was just launched, and neither the command nor the create
    /// waits for a second lease to become free.
    ///
    /// A request that goes away does not stop that call, so the create's journal line is written
    /// when the call ends whether or not anyone is left to answer (see [`detached`]). The
    /// reservation is that call's too: a tenant whose client goes away has its slot back only when
    /// the launch has ended and what it built is gone, so going away buys it no further launch. A
    /// launch that ends with nobody left to answer takes its machine down, and the line says that
    /// no sandbox was created.
    #[expect(
        clippy::too_many_lines,
        reason = "one create: the launch, the command it may carry, and every way it answers. Its                   pieces are named rather than split further, because the alternative is passing \
                  the launch context between them as arguments"
    )]
    pub(super) async fn create_and_wait(
        &self,
        principal: &Principal,
        prepared: &PreparedCreate,
        timing: &mut Timing,
        reservation: Reservation,
    ) -> RunnerResponse {
        let id = &prepared.id;
        let request = match prepared
            .params
            .run
            .as_ref()
            .map(|run| command::command_request(id, run.command.clone(), run.timeout_ms))
        {
            None => None,
            Some(Ok(request)) => Some(request),
            Some(Err(error)) => {
                // Unreachable: the command was built and admitted against the machine's contract
                // while the body was parsed. A runner bug is answered as one rather than as a
                // sandbox this request then has to account for.
                self.sandboxes.abandon(id);
                return with_journal(
                    RunnerResponse::platform(&error),
                    Some(created_entry(principal, prepared, error.status)),
                );
            }
        };
        let launch = prepared.launch.clone();
        // The machine this builds belongs to the record, so the launch settles the record itself,
        // before the command runs. From then on the sandbox exists whether or not this request
        // does. Before that, a request that has gone leaves the machine to be taken down here: see
        // `abandoned_launch`.
        let asked = Arc::new(());
        let request_is = Arc::downgrade(&asked);
        let sandboxes = std::sync::Arc::clone(&self.sandboxes);
        let owned = prepared.id.clone();
        let backend = prepared.backend.clone();
        let starting = backend.clone();
        let produced = self.owing(&principal.key.tenant_id, Length::Open);
        let before = produced.clone();
        let work = async move {
            let launched = backend
                .call(move |facade| {
                    if !facade.hosts_addressable_sandboxes() {
                        return Err("durable_machine_hosting_missing");
                    }
                    // Looked at again now that a facade is here: the create waited for one, and
                    // after the launch there is a sandbox to answer for whatever is unread.
                    if request.is_some() && before.full() {
                        return Err(ANSWERS_UNREAD);
                    }
                    // The receipt comes back so the answer can report the phases
                    // the launch evidence already timed; the runner itself does
                    // not read it for anything else.
                    let started = Instant::now();
                    let receipt = facade
                        .launch(launch)
                        .map(|launched| launched.receipt)
                        .map_err(|failure| {
                            failure::launch_failed(facade, &sandboxes, &owned, started, &failure)
                        })?;
                    if request_is.strong_count() == 0 {
                        return Err(abandoned_launch(facade, &sandboxes, &owned));
                    }
                    let Some(request) = request else {
                        return if sandboxes.confirm(&owned) {
                            Ok(CreateOutcome { receipt, run: None })
                        } else {
                            Err(abandoned_launch(facade, &sandboxes, &owned))
                        };
                    };
                    let Some(commanded) = sandboxes.confirm_commanded(&owned) else {
                        return Err(abandoned_launch(facade, &sandboxes, &owned));
                    };
                    starting.started();
                    let started = Instant::now();
                    let gone = move || request_is.strong_count() == 0;
                    let request = request.asked_by(Some(FileCaller::new(gone)));
                    let outcome = facade.execute(request);
                    let run = Some((started.elapsed(), outcome));
                    drop(commanded);
                    Ok(CreateOutcome { receipt, run })
                })
                .await;
            // Whatever the launch built is gone again unless it confirmed the sandbox, whose slot
            // this leaves alone.
            reservation.end();
            launched
        };
        let networked = prepared.params.windowed
            || prepared
                .params
                .egress
                .is_some_and(EgressRequest::needs_broker);
        let (paperwork, began) = (self.journal.clone(), Instant::now());
        let unread = created_entry(principal, prepared, 0);
        let orphaned = move |outcome: Launched| {
            let mut unread = journaled(unread, &outcome, networked);
            unread.ms = millis(began.elapsed());
            paperwork.record(unread);
        };
        let outcome = detached::finish(work, orphaned).await.unwrap_or(Err(Busy));
        drop(asked);
        let entry = journaled(created_entry(principal, prepared, 0), &outcome, networked);
        match outcome {
            Ok((Ok(created), call)) => {
                timing.call = call;
                let ran = created.run.map(|(duration, outcome)| {
                    timing.run = Some(duration);
                    (millis(duration), command::ran(outcome))
                });
                // The command is part of this call, so the launch evidence's remainder is what is
                // left of `exec` once the command's own segment is taken out of it.
                let launch_only = match &ran {
                    Some((ms, _)) => call.exec.saturating_sub(Duration::from_millis(*ms)),
                    None => call.exec,
                };
                timing.launch = LaunchPhases::from_receipt(&created.receipt, launch_only);
                timing.launch_preparation = entry.launch;
                let finish_started = Instant::now();
                let body = self.created_body(
                    id,
                    &prepared.params,
                    millis(call.pool + call.exec),
                    "running",
                    ran.as_ref(),
                );
                timing.finish = finish_started.elapsed();
                let runner_url = self.runner_url(self.config.host_tag);
                let mut answer =
                    RunnerResponse::new(201, body).header("soma-runner-url", runner_url);
                if ran.is_some() {
                    answer = answer.owed(&produced);
                }
                with_journal(answer, Some(entry))
            }
            Ok((Err(code), call)) => {
                timing.call = call;
                eprintln!("soma-api: runner create {id} failed: {code}");
                self.windows.forget(id);
                if code == ANSWERS_UNREAD {
                    let refusal = RunnerResponse::platform(&unread_answers());
                    return with_journal(refusal, Some(entry));
                }
                // A create that asked for a network this host cannot give is refused for that,
                // once and plainly. The generic answer below is retryable, and a caller that
                // retries a refused network gets the same refusal, or on another host more
                // egress than it asked for.
                if entry.status == 409 {
                    let refusal = PlatformError::new(
                        409,
                        "egress_unavailable",
                        "this host cannot serve the requested network.egress; no sandbox was created",
                        false,
                    );
                    return with_journal(RunnerResponse::platform(&refusal), Some(entry));
                }
                with_journal(RunnerResponse::create_unavailable(), Some(entry))
            }
            Err(_busy) => with_journal(RunnerResponse::runtime_busy(), Some(entry)),
        }
    }
}

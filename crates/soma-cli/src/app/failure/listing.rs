//! What an enumeration reports when it fails.

use soma::ManagedFailure;

use crate::{exit::ProcessExit, model::FailureBody, model::Response};

use super::super::Execution;
use super::{managed_state_details, state_store_body};

/// Reports a failure from an operation that names no Instance.
///
/// An enumeration is the only one. It reads the store and asks the backend what it can reach, so
/// the failures it can produce are the store's; an operation failure carries a receipt for one
/// Instance, which an enumeration never asked about, and reaching this with one would mean the
/// engine answered about a sandbox that was not part of the question.
pub(in crate::app) fn listing_failure(
    command: &'static str,
    failure: &ManagedFailure,
) -> Execution {
    match failure {
        ManagedFailure::StateStore(kind) => Execution {
            response: Response::failure(command, state_store_body(*kind)),
            exit: ProcessExit::Software,
        },
        ManagedFailure::State(state) => {
            let (body, exit) = managed_state_details(*state);
            Execution {
                response: Response::failure(command, body),
                exit,
            }
        }
        ManagedFailure::Backend(_)
        | ManagedFailure::Operation(_)
        | ManagedFailure::ReplayUnavailable(_) => Execution {
            response: Response::failure(
                command,
                FailureBody::new(
                    "internal_error",
                    "the listing reported a failure that names one sandbox",
                    false,
                ),
            ),
            exit: ProcessExit::Software,
        },
    }
}

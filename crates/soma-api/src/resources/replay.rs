//! Answering a repeated resize from the first one's answer instead of applying it twice.

use std::{
    collections::HashMap,
    sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError},
};

use soma::{InstanceId, ManagedFailure, ManagedStateError};
use soma_local::ResizeRequest;

use crate::{envelope::ApiError, failure::managed_error, http::response::Response};

/// Sandboxes whose last answered operation is remembered.
const CAPACITY: usize = 8_192;

/// The keyed attempts of one sandbox. Its lock is held to look and to record, never while the
/// machine is asked: a request that waited for it would hold a pooled facade meanwhile.
type Slot = Arc<Mutex<Attempts>>;

#[derive(Default)]
struct Attempts {
    /// Whether an attempt is being applied, so two deliveries of one never both reach the device.
    applying: bool,
    last: Option<Answered>,
}

struct Answered {
    operation_id: String,
    request: ResizeRequest,
    response: Response,
}

static ATTEMPTS: LazyLock<Mutex<HashMap<String, Slot>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The slot of one sandbox. When the table is full, every slot no request is using is dropped
/// rather than the table grown, which at worst makes a replay apply again, and an apply to the
/// same target is `unchanged`.
fn slot(instance: &InstanceId) -> Slot {
    let mut attempts = lock(&ATTEMPTS);
    if attempts.len() >= CAPACITY && !attempts.contains_key(instance.as_str()) {
        attempts.retain(|_, slot| Arc::strong_count(slot) > 1);
    }
    Arc::clone(attempts.entry(instance.as_str().to_owned()).or_default())
}

/// The one attempt being applied to a sandbox, until dropped, however it ends.
struct Applying(Slot);

impl Drop for Applying {
    fn drop(&mut self) {
        lock(&self.0).applying = false;
    }
}

/// The refusal of a keyed attempt sent while another is being applied to the sandbox.
const APPLYING: ApiError = ApiError::new(
    429,
    "sandbox_busy",
    "a change of this sandbox's size is still being applied; send this one again, with the same \
     operation_id",
    true,
);

/// Answers `operation_id` with what `apply` answers, or with the stored answer when it is the last
/// one answered for `instance`.
///
/// Only the latest attempt per sandbox is kept: a caller replays the attempt it is unsure about,
/// not an old one. An attempt `apply` could not answer is not kept, so it may be tried again.
///
/// One attempt is applied at a time, and nothing waits for it: `apply` may take minutes at a host
/// that does not answer, and each request that waited would then ask that host in its turn.
///
/// # Errors
///
/// Returns a `409` when the last attempt used this id to ask for something else, a retryable
/// `429 sandbox_busy` while an attempt is being applied, and what `apply` refused with.
pub fn once(
    instance: &InstanceId,
    operation_id: &str,
    request: ResizeRequest,
    apply: impl FnOnce() -> Result<Response, ApiError>,
) -> Result<Response, ApiError> {
    let slot = slot(instance);
    let applying = {
        let mut attempts = lock(&slot);
        if let Some(answered) = attempts
            .last
            .as_ref()
            .filter(|answered| answered.operation_id == operation_id)
        {
            return if answered.request == request {
                Ok(answered.response.clone())
            } else {
                Err(managed_error(&ManagedFailure::State(
                    ManagedStateError::OperationConflict,
                )))
            };
        }
        if attempts.applying {
            return Err(APPLYING);
        }
        attempts.applying = true;
        Applying(Arc::clone(&slot))
    };
    let response = apply()?;
    // Recorded before the attempt stops being the one applied, so no repeat falls between.
    lock(&slot).last = Some(Answered {
        operation_id: operation_id.to_owned(),
        request,
        response: response.clone(),
    });
    drop(applying);
    Ok(response)
}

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

/// The last answered attempt of one sandbox. Its lock is held from the lookup until the answer is
/// stored, so two deliveries of one attempt never both reach the device.
type Last = Arc<Mutex<Option<Answered>>>;

struct Answered {
    operation_id: String,
    request: ResizeRequest,
    response: Response,
}

static ATTEMPTS: LazyLock<Mutex<HashMap<String, Last>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The slot of one sandbox. When the table is full, every slot no request is using is dropped
/// rather than the table grown, which at worst makes a replay apply again, and an apply to the
/// same target is `unchanged`.
fn slot(instance: &InstanceId) -> Last {
    let mut attempts = lock(&ATTEMPTS);
    if attempts.len() >= CAPACITY && !attempts.contains_key(instance.as_str()) {
        attempts.retain(|_, last| Arc::strong_count(last) > 1);
    }
    Arc::clone(attempts.entry(instance.as_str().to_owned()).or_default())
}

/// Answers `operation_id` with what `apply` answers, or with the stored answer when it is the last
/// one answered for `instance`.
///
/// Only the latest attempt per sandbox is kept: a caller replays the attempt it is unsure about,
/// not an old one. An attempt `apply` could not answer is not kept, so it may be tried again.
///
/// # Errors
///
/// Returns a `409` when the last attempt used this id to ask for something else, and what `apply`
/// refused with.
pub fn once(
    instance: &InstanceId,
    operation_id: &str,
    request: ResizeRequest,
    apply: impl FnOnce() -> Result<Response, ApiError>,
) -> Result<Response, ApiError> {
    let slot = slot(instance);
    let mut last = lock(&slot);
    if let Some(answered) = last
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
    let response = apply()?;
    *last = Some(Answered {
        operation_id: operation_id.to_owned(),
        request,
        response: response.clone(),
    });
    Ok(response)
}

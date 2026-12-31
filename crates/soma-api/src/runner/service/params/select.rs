//! Image and machine-shape selection for runner create requests.

use serde_json::Value;
use soma::{MachineShape, OciImage};

use crate::runner::{config::LaunchConfig, public_wire::PlatformError};

use super::empty;

pub(super) fn select_image(
    value: Option<&Value>,
    size_image: Option<&str>,
    launch: &LaunchConfig,
) -> Result<Option<OciImage>, PlatformError> {
    if empty(value) {
        return size_image
            .map(|target| {
                OciImage::parse(target.to_owned())
                    .map_err(|_| PlatformError::unsupported("the `image` parameter"))
            })
            .transpose();
    }
    let Some(requested) = value.and_then(Value::as_str) else {
        return Err(PlatformError::unsupported("the `image` parameter"));
    };
    let Some(target) = launch.resolve_size_image(requested, size_image) else {
        return Err(PlatformError::unsupported("the `image` parameter"));
    };
    OciImage::parse(target.to_owned())
        .map(Some)
        .map_err(|_| PlatformError::unsupported("the `image` parameter"))
}

pub(super) fn select_size<'a>(
    value: Option<&Value>,
    launch: &'a LaunchConfig,
) -> Result<(MachineShape, Option<&'a str>), PlatformError> {
    match value.map(Value::as_str) {
        None | Some(Some("xs")) => Ok((launch.shape.clone(), None)),
        Some(Some("small")) => launch
            .small
            .as_ref()
            .map(|small| (small.machine_shape(), small.image()))
            .ok_or_else(|| PlatformError::unsupported("a size other than xs")),
        Some(Some("medium")) => launch
            .medium
            .as_ref()
            .map(|medium| (medium.machine_shape(), medium.image()))
            .ok_or_else(|| PlatformError::unsupported("a size other than xs")),
        Some(Some("large")) => launch
            .large
            .as_ref()
            .map(|large| (large.machine_shape(), large.image()))
            .ok_or_else(|| PlatformError::unsupported("a size other than xs")),
        Some(_) => Err(PlatformError::unsupported(
            "a size other than xs, small, medium, or large",
        )),
    }
}

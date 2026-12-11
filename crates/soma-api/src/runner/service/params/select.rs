//! Image and machine-shape selection for runner create requests.

use serde_json::Value;
use soma::{MachineShape, OciImage};

use crate::runner::{
    config::{LargeShape, LaunchConfig, SizedShape},
    public_wire::PlatformError,
};

use super::empty;

pub(super) fn select_image(
    value: Option<&Value>,
    launch: &LaunchConfig,
) -> Result<Option<OciImage>, PlatformError> {
    if empty(value) {
        return Ok(None);
    }
    let Some(requested) = value.and_then(Value::as_str) else {
        return Err(PlatformError::unsupported("the `image` parameter"));
    };
    let Some(target) = launch.resolve_image(requested) else {
        return Err(PlatformError::unsupported("the `image` parameter"));
    };
    OciImage::parse(target.to_owned())
        .map(Some)
        .map_err(|_| PlatformError::unsupported("the `image` parameter"))
}

pub(super) fn select_shape(
    value: Option<&Value>,
    launch: &LaunchConfig,
) -> Result<MachineShape, PlatformError> {
    match value.map(Value::as_str) {
        None | Some(Some("xs")) => Ok(launch.shape.clone()),
        Some(Some("small")) => launch
            .small
            .as_ref()
            .map(SizedShape::machine_shape)
            .ok_or_else(|| PlatformError::unsupported("a size other than xs")),
        Some(Some("medium")) => launch
            .medium
            .as_ref()
            .map(SizedShape::machine_shape)
            .ok_or_else(|| PlatformError::unsupported("a size other than xs")),
        Some(Some("large")) => launch
            .large
            .as_ref()
            .map(LargeShape::machine_shape)
            .ok_or_else(|| PlatformError::unsupported("a size other than xs")),
        Some(_) => Err(PlatformError::unsupported(
            "a size other than xs, small, medium, or large",
        )),
    }
}

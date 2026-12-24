//! A client's JSON body as an untyped document.

use serde_json::Value;

/// The most values one body may hold. No route reads more than some hundreds.
const MAX_VALUES: usize = 16_384;

/// Parses `body`, or answers `None` when it is not JSON or holds more than [`MAX_VALUES`].
///
/// A [`Value`] costs up to several hundred bytes for a few bytes of text, so a body within its
/// bound of bytes is not yet one worth reading. The values are counted first, in the text, where
/// each but the outermost stands behind a bracket, a brace or a comma. What the text of a string
/// holds is not counted, and costs its own length.
pub(crate) fn parse(body: &[u8]) -> Option<Value> {
    let (mut quoted, mut escaped, mut values) = (false, false, 1_usize);
    for byte in body {
        match byte {
            _ if escaped => escaped = false,
            b'\\' if quoted => escaped = true,
            b'"' => quoted = !quoted,
            b'[' | b'{' | b',' if !quoted => values += 1,
            _ => {}
        }
        if values > MAX_VALUES {
            return None;
        }
    }
    serde_json::from_slice(body).ok()
}

#[cfg(test)]
mod tests {
    use super::{MAX_VALUES, parse};

    #[test]
    fn a_body_of_more_values_than_any_route_reads_is_refused_unparsed() {
        let list = |values: usize| format!("[{}0]", "0,".repeat(values - 2));
        assert!(parse(list(MAX_VALUES).as_bytes()).is_some());
        assert!(parse(list(MAX_VALUES + 1).as_bytes()).is_none());
        assert!(parse("[{\"a\":0}".repeat(MAX_VALUES).as_bytes()).is_none());

        let text = format!(r#"{{"content":"\\\"{}\\"}}"#, "[{,".repeat(MAX_VALUES));
        assert!(parse(text.as_bytes()).is_some(), "a file is one value");
    }
}

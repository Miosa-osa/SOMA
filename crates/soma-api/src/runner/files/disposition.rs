//! The name and filename in one part's `Content-Disposition` header.

use super::params::decode;

/// The form name and filename one part's header block gives it.
pub(super) fn disposition(block: &str) -> Option<(String, Option<String>)> {
    let line = block.split("\r\n").find_map(|line| {
        let (name, value) = line.split_once(':')?;
        name.trim()
            .eq_ignore_ascii_case("content-disposition")
            .then_some(value)
    })?;
    let mut parameters = split_parameters(line).into_iter();
    if !parameters.next()?.eq_ignore_ascii_case("form-data") {
        return None;
    }
    let (mut name, mut filename, mut encoded) = (None, None, None);
    for parameter in parameters {
        let Some((key, value)) = parameter.split_once('=') else {
            continue;
        };
        let value = unquote(value.trim());
        match key.trim().to_ascii_lowercase().as_str() {
            "name" => name = Some(value),
            "filename" => filename = Some(value),
            "filename*" => encoded = Some(value),
            _ => {}
        }
    }
    // The other name is read only when it is the one that is used.
    let filename = match (filename, encoded) {
        (None, Some(encoded)) => Some(extended(&encoded)?),
        (filename, _) => filename,
    };
    Some((name?, filename))
}

/// An RFC 5987 value, `utf-8''<percent-encoded>`, as `Plug` reads one: in no other charset.
fn extended(value: &str) -> Option<String> {
    let (charset, value) = value.split_once('\'')?;
    let (_language, value) = value.split_once('\'')?;
    charset.eq_ignore_ascii_case("utf-8").then_some(())?;
    decode(&value.replace('+', "%2B"))
}

/// Splits a header value on `;` outside quoted strings.
fn split_parameters(value: &str) -> Vec<String> {
    let mut parameters = vec![String::new()];
    let (mut quoted, mut escaped) = (false, false);
    for character in value.chars() {
        let current = parameters.last_mut().expect("never empty");
        match character {
            _ if escaped => {
                current.push(character);
                escaped = false;
            }
            '\\' if quoted => {
                current.push(character);
                escaped = true;
            }
            '"' => {
                current.push(character);
                quoted = !quoted;
            }
            ';' if !quoted => parameters.push(String::new()),
            _ => current.push(character),
        }
    }
    parameters
        .iter()
        .map(|part| part.trim().to_owned())
        .collect()
}

/// A token as it is, or a quoted string without its quotes and escapes.
fn unquote(value: &str) -> String {
    let Some(inner) = value
        .strip_prefix('"')
        .and_then(|rest| rest.strip_suffix('"'))
    else {
        return value.to_owned();
    };
    let mut text = String::with_capacity(inner.len());
    let mut escaped = false;
    for character in inner.chars() {
        if escaped || character != '\\' {
            text.push(character);
            escaped = false;
        } else {
            escaped = true;
        }
    }
    text
}

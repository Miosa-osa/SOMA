//! What an API key's scope list grants on this runner.

use std::collections::HashSet;

use serde::Deserialize;

/// What a key's scope list grants on this runner, as the feed stated it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Scopes {
    /// The feed has never stated `scopes` for the key: a control plane older than the field.
    ///
    /// A key the feed has stated scopes for does not come back to this when a later upsert
    /// leaves them out, for as long as the key table remembers the last ones stated: it forgets
    /// them at a snapshot that leaves the key out, and for all but the last revoked keys.
    #[default]
    Unstated,
    /// The key's scope list. An empty list grants nothing.
    Granted(HashSet<String>),
}

impl Scopes {
    /// Whether the key may use a route that requires `required`, by the control plane's own
    /// rules (`Engine.Identity.ApiKeyScopes.has_scope?/2`): `*`, the exact scope, the resource
    /// wildcard (`sandboxes:*`), or `sandboxes:write` for `sandboxes:create`.
    ///
    /// A key with no stated scopes is unrestricted unless the runner is configured to require
    /// them (`require_stated`), in which case it grants nothing.
    #[must_use]
    pub fn permits(&self, required: &str, require_stated: bool) -> bool {
        let granted = match self {
            Self::Unstated => return !require_stated,
            Self::Granted(granted) => granted,
        };
        let wildcard = required
            .split_once(':')
            .is_some_and(|(resource, _)| granted.contains(&format!("{resource}:*")));
        granted.contains("*")
            || granted.contains(required)
            || wildcard
            || (required == "sandboxes:create" && granted.contains("sandboxes:write"))
    }
}

/// `scopes` on the wire: absent or null is a control plane that does not state them, and a list
/// is the key's scopes. Anything else, and any entry that is not a string, grants nothing: a
/// scope list that cannot be read must narrow the key, never widen it or drop the upsert and
/// leave an earlier, wider record in the table.
pub(crate) fn stated<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Scopes, D::Error> {
    Ok(match serde_json::Value::deserialize(deserializer)? {
        serde_json::Value::Null => Scopes::Unstated,
        serde_json::Value::Array(scopes) => Scopes::Granted(
            scopes
                .iter()
                .filter_map(|scope| scope.as_str().map(str::to_owned))
                .collect(),
        ),
        _ => Scopes::Granted(HashSet::new()),
    })
}

#[cfg(test)]
mod tests {
    use super::Scopes;

    /// The control plane's scope rules, and the two readings of a key whose scopes were never stated.
    #[test]
    fn scopes_grant_what_the_control_plane_says_they_grant() {
        let granted =
            |scopes: &[&str]| Scopes::Granted(scopes.iter().map(|s| (*s).to_owned()).collect());

        assert!(granted(&["*"]).permits("sandboxes:exec", true));
        assert!(granted(&["sandboxes:*"]).permits("sandboxes:write", true));
        assert!(granted(&["sandboxes:write"]).permits("sandboxes:create", true));
        assert!(!granted(&["sandboxes:create"]).permits("sandboxes:write", true));
        assert!(!granted(&["sandboxes:write"]).permits("sandboxes:exec", true));
        assert!(!granted(&["computers:*"]).permits("sandboxes:read", true));
        assert!(
            !granted(&[]).permits("sandboxes:read", false),
            "an empty list grants nothing"
        );
        assert!(Scopes::Unstated.permits("sandboxes:exec", false));
        assert!(
            !Scopes::Unstated.permits("sandboxes:create", true),
            "a runner that requires scopes refuses a key that states none"
        );
    }
}

//! Starting one command inside the container, and what its launcher says before it does.

use super::process::Announced;

/// Looks the program up and becomes it, after one line that says which of the two happened.
///
/// The line is written before the program exists, so nothing the program prints can be taken for
/// it, and the container's root is read-only, so the shell that writes it is the image's own.
/// A started command is named by its process's start time, which the kernel keeps and which every
/// process it goes on to create shares or exceeds.
pub(super) const SCRIPT: &str = r#"
started() { echo "started ${20}"; }
[ -e "$1" ] || { echo "refused 2"; exit 127; }
[ -x "$1" ] && ! [ -d "$1" ] || { echo "refused 13"; exit 126; }
IFS= read -r stat < /proc/self/stat || exit 125
started ${stat##*) }
exec "$@"
"#;

/// The launcher's one line.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Start {
    /// The program was started at this many clock ticks after boot.
    Started { since: u64 },
    /// The program is missing or may not be executed, and none was started.
    Refused { errno: i32 },
    /// The launcher never spoke, so it never reached the program.
    Silent,
}

impl Start {
    pub(super) fn read(announced: Option<&Announced>) -> Self {
        let words = announced.and_then(|announced| announced.line.split_once(' '));
        match words {
            Some(("started", since)) => since
                .parse()
                .map_or(Self::Silent, |since| Self::Started { since }),
            Some(("refused", errno)) => errno
                .parse()
                .map_or(Self::Silent, |errno| Self::Refused { errno }),
            _ => Self::Silent,
        }
    }
}

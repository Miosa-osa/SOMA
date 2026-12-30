//! Parsing `/proc/self/mountinfo` to locate child or sibling bind mounts for an extra volume.

use std::collections::HashSet;

struct Entry {
    mount_id: u64,
    device: String,
    mount_point: String,
}

/// Returns every mount target in `mountinfo` that either lives strictly under `base_mount` or
/// shares `base_mount`'s `major:minor` block device, ordered deepest-first so nested mounts are
/// unmounted before their parents.
///
/// The `base_mount` itself is never included in the returned list.
pub(super) fn extra_mounts_for(mountinfo: &str, base_mount: &str) -> Vec<String> {
    let entries: Vec<Entry> = mountinfo.lines().filter_map(parse_line).collect();
    let base_device = entries
        .iter()
        .find(|entry| entry.mount_point == base_mount)
        .map(|entry| entry.device.as_str());

    let child_prefix = if base_mount.ends_with('/') {
        base_mount.to_owned()
    } else {
        format!("{base_mount}/")
    };

    let mut targets: Vec<&Entry> = entries
        .iter()
        .filter(|entry| {
            entry.mount_point != base_mount
                && (entry.mount_point.starts_with(&child_prefix)
                    || base_device.is_some_and(|device| entry.device == device))
        })
        .collect();

    // Unmount deepest paths first; break ties by higher mount id (newer mount on top).
    targets.sort_by(|left, right| {
        depth(&right.mount_point)
            .cmp(&depth(&left.mount_point))
            .then_with(|| right.mount_point.len().cmp(&left.mount_point.len()))
            .then_with(|| right.mount_id.cmp(&left.mount_id))
    });

    let mut seen = HashSet::new();
    let mut ordered = Vec::with_capacity(targets.len());
    for entry in targets {
        if seen.insert(entry.mount_point.as_str()) {
            ordered.push(entry.mount_point.clone());
        }
    }
    ordered
}

fn depth(path: &str) -> usize {
    path.bytes().filter(|byte| *byte == b'/').count()
}

fn parse_line(line: &str) -> Option<Entry> {
    let mut fields = line.split(' ');
    let mount_id = fields.next()?.parse::<u64>().ok()?;
    let _parent_id = fields.next()?;
    let device = fields.next()?.to_owned();
    let _root = fields.next()?;
    let mount_point = unescape_path(fields.next()?);
    Some(Entry {
        mount_id,
        device,
        mount_point,
    })
}

/// Decodes Linux `seq_show_mountinfo` three-digit octal escapes (`\040`, `\011`, `\012`, `\134`).
fn unescape_path(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'\\'
            && index + 3 < bytes.len()
            && let Some(value) = octal_byte(&bytes[index + 1..index + 4])
        {
            decoded.push(value);
            index += 4;
            continue;
        }
        decoded.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&decoded).into_owned()
}

fn octal_byte(digits: &[u8]) -> Option<u8> {
    let [a, b, c] = *digits else {
        return None;
    };
    if !(b'0'..=b'3').contains(&a) || !(b'0'..=b'7').contains(&b) || !(b'0'..=b'7').contains(&c) {
        return None;
    }
    Some(((a - b'0') << 6) | ((b - b'0') << 3) | (c - b'0'))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "\
22 1 253:0 / / rw,relatime - overlay overlay rw
41 22 253:32 / /mnt/volume rw,nosuid,nodev - ext4 /dev/vdc rw
50 22 253:48 / /mnt/volumes/0 rw,nosuid,nodev,lazytime - ext4 /dev/vdd rw
51 22 253:48 /data /mnt/my\\040data rw,nosuid,nodev - ext4 /dev/vdd rw
52 51 253:48 /data/sub /mnt/my\\040data/nested rw,nosuid,nodev - ext4 /dev/vdd rw
53 50 0:42 / /mnt/volumes/0/tmp rw,nosuid,nodev - tmpfs tmpfs rw
54 22 253:64 / /mnt/volumes/1 rw,nosuid,nodev - ext4 /dev/vde rw
";

    #[test]
    fn finds_bind_and_nested_mounts_deepest_first_and_ignores_other_volumes() {
        let targets = extra_mounts_for(SAMPLE, "/mnt/volumes/0");
        assert_eq!(
            targets,
            vec![
                "/mnt/volumes/0/tmp".to_owned(),
                "/mnt/my data/nested".to_owned(),
                "/mnt/my data".to_owned(),
            ]
        );
    }

    #[test]
    fn returns_empty_when_only_base_mount_exists() {
        assert!(extra_mounts_for(SAMPLE, "/mnt/volumes/1").is_empty());
        assert!(extra_mounts_for(SAMPLE, "/mnt/volumes/2").is_empty());
    }

    #[test]
    fn octal_unescape_handles_spaces_tabs_and_backslashes() {
        assert_eq!(unescape_path("/mnt/a\\040b\\011c\\134d"), "/mnt/a b\tc\\d");
        assert_eq!(unescape_path("/mnt/plain"), "/mnt/plain");
        assert_eq!(unescape_path("/mnt/bad\\999x"), "/mnt/bad\\999x");
    }
}

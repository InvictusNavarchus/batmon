//! Finding the physical drive that holds the root filesystem.
//!
//! Kernel names such as `nvme0` and `hwmon2` are handed out in probe order and
//! swap between boots on a machine with two drives, so neither can identify the
//! system drive. What `/` is mounted from can.

use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt;
use std::path::{Path, PathBuf};

/// Stacked block devices followed before giving up, e.g. LVM on LUKS on RAID.
const MAX_STACK_DEPTH: u8 = 8;

/// The resolved sysfs directories of the block devices backing `/`.
///
/// Usually one partition. Several when `/` sits on a stacked device spanning
/// partitions. Empty when the root has no identifiable block device, as with
/// tmpfs or a network mount.
///
/// A multi-device Btrfs root yields only the member named as its mount source;
/// mountinfo does not list the others.
pub(super) fn root_block_devices(proc_base: &Path, sysfs_base: &Path) -> Vec<PathBuf> {
    let mut devices = Vec::new();
    if let Some(device) = root_device(proc_base, sysfs_base) {
        collect_backing_devices(&device, MAX_STACK_DEPTH, &mut devices);
    }
    devices
}

/// The sysfs directory of the device `/` is mounted from.
fn root_device(proc_base: &Path, sysfs_base: &Path) -> Option<PathBuf> {
    let mountinfo = std::fs::read_to_string(proc_base.join("self/mountinfo")).ok()?;
    // A later mount at the same point hides an earlier one.
    let (device_number, source) = mountinfo.lines().filter_map(parse_root_mount).next_back()?;

    // Btrfs reports an anonymous device number that has no block device, so
    // the mount source is the only route to its partition. The number goes
    // first because it also works when the source is a placeholder such as
    // `/dev/root`.
    std::fs::canonicalize(sysfs_base.join("dev/block").join(device_number))
        .ok()
        .or_else(|| {
            // Resolving the source turns `/dev/mapper/name` into `/dev/dm-N`,
            // which is the name sysfs knows.
            let node = std::fs::canonicalize(unescape(source)).ok()?;
            std::fs::canonicalize(sysfs_base.join("class/block").join(node.file_name()?)).ok()
        })
}

/// Device number and source of a mountinfo line, if it describes `/`.
///
/// The number of optional fields before the `-` separator varies, so the source
/// has to be counted from the separator.
fn parse_root_mount(line: &str) -> Option<(&str, &str)> {
    let (mount, filesystem) = line.split_once(" - ")?;
    let mut mount = mount.split(' ');
    let device_number = mount.nth(2)?;
    let mount_point = mount.nth(1)?;
    let source = filesystem.split(' ').nth(1)?;
    (mount_point == "/").then_some((device_number, source))
}

/// Decode the octal escapes the kernel writes for whitespace, `\` and `#`.
fn unescape(field: &str) -> PathBuf {
    let mut decoded = Vec::with_capacity(field.len());
    let mut rest = field.as_bytes();
    while let Some((&byte, tail)) = rest.split_first() {
        let escaped = (byte == b'\\')
            .then(|| tail.get(..3))
            .flatten()
            .and_then(|digits| std::str::from_utf8(digits).ok())
            .and_then(|digits| u8::from_str_radix(digits, 8).ok());
        decoded.push(escaped.unwrap_or(byte));
        rest = if escaped.is_some() { &tail[3..] } else { tail };
    }
    PathBuf::from(OsString::from_vec(decoded))
}

/// Follow a stacked device (LUKS, LVM, RAID) down to what it is built on.
fn collect_backing_devices(device: &Path, depth: u8, found: &mut Vec<PathBuf>) {
    let slaves: Vec<_> = std::fs::read_dir(device.join("slaves"))
        .map(|entries| entries.filter_map(Result::ok).collect())
        .unwrap_or_default();

    if slaves.is_empty() || depth == 0 {
        found.push(device.to_path_buf());
        return;
    }
    for slave in slaves {
        // An unresolvable member is kept as it is. It matches no drive, which
        // is right: the members that did resolve are not the whole answer.
        let path = slave.path();
        let resolved = std::fs::canonicalize(&path).unwrap_or(path);
        collect_backing_devices(&resolved, depth - 1, found);
    }
}

#[cfg(test)]
mod tests;

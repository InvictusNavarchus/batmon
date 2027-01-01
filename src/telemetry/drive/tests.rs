use std::os::unix::fs::symlink;

use super::*;
use tempfile::TempDir;

/// Fake `/proc`, `/sys` and `/dev` trees under one root.
struct System {
    root: TempDir,
}

impl System {
    fn new() -> Self {
        let root = TempDir::new().unwrap();
        for dir in [
            "proc/self",
            "sys/dev/block",
            "sys/class/block",
            "dev/mapper",
        ] {
            std::fs::create_dir_all(root.path().join(dir)).unwrap();
        }
        Self { root }
    }

    fn at(&self, path: &str) -> PathBuf {
        self.root.path().join(path)
    }

    /// A block device directory, reachable by name, number and `/dev` node.
    fn block(&self, path: &str, number: &str) -> PathBuf {
        let dir = self.at("sys/devices").join(path);
        std::fs::create_dir_all(&dir).unwrap();
        let name = dir.file_name().unwrap();
        symlink(&dir, self.at("sys/class/block").join(name)).unwrap();
        symlink(&dir, self.at("sys/dev/block").join(number)).unwrap();
        std::fs::write(self.at("dev").join(name), "").unwrap();
        std::fs::canonicalize(dir).unwrap()
    }

    fn mountinfo(&self, contents: &str) {
        let dev = self.at("dev");
        std::fs::write(
            self.at("proc/self/mountinfo"),
            contents.replace("DEV", dev.to_str().unwrap()),
        )
        .unwrap();
    }

    fn devices(&self) -> Vec<PathBuf> {
        root_block_devices(&self.at("proc"), &self.at("sys"))
    }
}

/// Record in sysfs that `upper` is built on `lower`.
fn stack(upper: &Path, lower: &Path) {
    let slaves = upper.join("slaves");
    std::fs::create_dir_all(&slaves).unwrap();
    symlink(lower, slaves.join(lower.file_name().unwrap())).unwrap();
}

#[test]
fn finds_the_partition_by_device_number_when_the_source_is_a_placeholder() {
    let system = System::new();
    let partition = system.block("nvme0/nvme0n1/nvme0n1p2", "259:7");
    system.mountinfo("36 1 259:7 / / rw - ext4 /dev/root rw\n");

    assert_eq!(system.devices(), [partition]);
}

#[test]
fn finds_a_btrfs_root_through_its_mount_source() {
    // Btrfs device numbers are anonymous, and the subvolume is field 4, which
    // must not be mistaken for the mount point in field 5.
    let system = System::new();
    let partition = system.block("nvme0/nvme0n1/nvme0n1p3", "259:8");
    system.block("nvme1/nvme1n1/nvme1n1p1", "259:1");
    system.mountinfo(
        "46 1 0:38 /root / rw,relatime shared:1 - btrfs DEV/nvme0n1p3 rw,subvol=/root\n\
         60 46 259:1 / /mnt rw - ext4 DEV/nvme1n1p1 rw\n",
    );

    assert_eq!(system.devices(), [partition]);
}

#[test]
fn a_later_mount_over_root_wins() {
    let system = System::new();
    system.block("nvme0/nvme0n1/nvme0n1p1", "259:1");
    let upper = system.block("nvme1/nvme1n1/nvme1n1p1", "259:5");
    system.mountinfo(
        "1 0 259:1 / / rw - ext4 DEV/nvme0n1p1 rw\n2 1 259:5 / / rw - ext4 DEV/nvme1n1p1 rw\n",
    );

    assert_eq!(system.devices(), [upper]);
}

#[test]
fn follows_btrfs_on_lvm_on_luks_to_the_partition() {
    let system = System::new();
    let partition = system.block("nvme0/nvme0n1/nvme0n1p3", "259:8");
    let luks = system.block("virtual/block/dm-0", "252:0");
    let volume = system.block("virtual/block/dm-1", "252:1");
    stack(&luks, &partition);
    stack(&volume, &luks);
    symlink(system.at("dev/dm-1"), system.at("dev/mapper/vg-root")).unwrap();
    system.mountinfo("46 1 0:38 / / rw - btrfs DEV/mapper/vg-root rw\n");

    assert_eq!(system.devices(), [partition]);
}

#[test]
fn finds_a_btrfs_root_whose_device_name_is_escaped_in_mountinfo() {
    // device-mapper tools store a space as `\x20`, whose backslash the kernel
    // then escapes. A name created without them can hold the space itself.
    for (name, source) in [
        (r"root\x20disk", r"root\134x20disk"),
        ("root disk", r"root\040disk"),
    ] {
        let system = System::new();
        let partition = system.block("nvme0/nvme0n1/nvme0n1p3", "259:8");
        let luks = system.block("virtual/block/dm-0", "252:0");
        stack(&luks, &partition);
        symlink(system.at("dev/dm-0"), system.at("dev/mapper").join(name)).unwrap();
        system.mountinfo(&format!(
            "46 1 0:38 / / rw - btrfs DEV/mapper/{source} rw\n"
        ));

        assert_eq!(system.devices(), [partition], "{name}");
    }
}

#[test]
fn a_root_without_a_block_device_yields_nothing() {
    let system = System::new();
    assert!(system.devices().is_empty(), "missing mountinfo");

    system.mountinfo("1 0 0:27 / / rw - tmpfs tmpfs rw\n");
    assert!(system.devices().is_empty(), "tmpfs");

    system.mountinfo("garbage\n\n1 0 259:1 /\n");
    assert!(system.devices().is_empty(), "malformed");
}

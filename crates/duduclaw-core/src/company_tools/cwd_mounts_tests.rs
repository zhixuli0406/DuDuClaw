use super::*;

fn needs_review(result: io::Result<()>) {
    let error = result.unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
    assert_eq!(error.to_string(), "cwd_needs_admin_review");
}

#[test]
fn mountinfo_parser_distinguishes_root_and_subtree_mounts() {
    let mounts = parse_mountinfo(b"21 1 8:1 / / rw,relatime shared:1 - ext4 /dev/sda1 rw\n\
        42 21 8:1 /agents/bob/work /mnt/bob-work rw - ext4 /dev/sda1 rw\n").unwrap();
    assert_eq!(mounts.len(), 2);
    assert_eq!(mounts[0].root, Path::new("/"));
    assert_eq!(mounts[1].root, Path::new("/agents/bob/work"));
    assert_eq!(mounts[1].point, Path::new("/mnt/bob-work"));
    assert_eq!(mounts[1].device, (8, 1));
}

#[test]
fn mountinfo_parser_decodes_octal_paths_without_utf8_assumptions() {
    let mounts = parse_mountinfo(b"42 21 8:1 /agents/bob/work\\040files /mnt/bob\\040work rw - ext4 /dev/sda1 rw\n").unwrap();
    assert_eq!(mounts[0].root, Path::new("/agents/bob/work files"));
    assert_eq!(mounts[0].point, Path::new("/mnt/bob work"));
    assert_eq!(unescape(b"/tab\\011line\\012slash\\134byte\\377").unwrap(), b"/tab\tline\nslash\\byte\xff");
    let mounts = parse_mountinfo(b"21 1 8:1 / /mnt/\xff rw - ext4 /dev/sda1 rw\n").unwrap();
    assert_eq!(mounts[0].point.as_os_str().as_bytes(), b"/mnt/\xff");
}

#[test]
fn subtree_bind_mount_and_descendant_need_review() {
    let input = b"21 1 8:1 / / rw - ext4 /dev/sda1 rw\n\
        42 21 8:1 /agents/bob/work /mnt/bob\\040work rw - ext4 /dev/sda1 rw\n";
    for path in ["/mnt/bob work", "/mnt/bob work/nested"] {
        needs_review(approve_mountinfo(Path::new(path), (8, 1), Ok(input.to_vec())));
    }
}

#[test]
fn every_matching_ancestor_mount_is_checked() {
    // A more-specific root mount must not hide a suspicious ancestor entry.
    let input = b"21 1 8:1 / / rw - ext4 /dev/sda1 rw\n\
        42 21 8:1 /agents/bob/work /mnt/bob-work rw - ext4 /dev/sda1 rw\n\
        43 42 8:1 / /mnt/bob-work/nested rw - ext4 /dev/sda1 rw\n";
    needs_review(approve_mountinfo(Path::new("/mnt/bob-work/nested"), (8, 1), Ok(input.to_vec())));
}

#[test]
fn cross_device_nested_mount_does_not_hide_subtree_bind() {
    let input = b"21 1 8:1 / / rw - ext4 /dev/sda1 rw\n\
        42 21 8:1 /agents/bob/work /mnt/bob-work rw - ext4 /dev/sda1 rw\n\
        43 42 0:55 / /mnt/bob-work/nested rw - tmpfs tmpfs rw\n";
    for path in ["/mnt/bob-work/nested", "/mnt/bob-work/nested/child"] {
        needs_review(approve_mountinfo(Path::new(path), (0, 55), Ok(input.to_vec())));
    }
}

#[test]
fn normal_mount_allows_outside_tools_and_matches_components_and_device() {
    let input = b"21 1 8:1 / / rw shared:1 future:tag - ext4 /dev/sda1 rw\n\
        42 21 8:1 /agents/bob/work /opt/tool rw - ext4 /dev/sda1 rw\n";
    assert!(approve_mountinfo(Path::new("/opt/tools"), (8, 1), Ok(input.to_vec())).is_ok());
    needs_review(approve_mountinfo(Path::new("/opt/tools"), (8, 2), Ok(input.to_vec())));
    needs_review(approve_mountinfo(Path::new("/opt/tools"), (9, 1), Ok(input.to_vec())));
    let separate_mount = b"44 21 8:3 / /opt/tools rw - ext4 /dev/sdc1 rw\n";
    assert!(approve_mountinfo(Path::new("/opt/tools/bin"), (8, 3), Ok(separate_mount.to_vec())).is_ok());
}

#[test]
fn unreadable_mountinfo_needs_review() {
    needs_review(approve_mountinfo(Path::new("/opt/tools"), (8, 1),
        Err(io::Error::from(io::ErrorKind::PermissionDenied))));
}

#[test]
fn malformed_or_incomplete_mountinfo_needs_review() {
    for input in [
        "", "\n", "21 1 8:1 / / rw - ext4 /dev/sda1 rw",
        "21 1 8:1 / / rw ext4 /dev/sda1 rw\n",
        "21 1 8:1 / / rw - ext4 /dev/sda1\n",
        "21 1 8:1 / / rw - ext4 /dev/sda1 rw extra\n",
        "bad 1 8:1 / / rw - ext4 /dev/sda1 rw\n",
        "21 1 8:1:2 / / rw - ext4 /dev/sda1 rw\n",
        "21 1 8:4294967296 / / rw - ext4 /dev/sda1 rw\n",
        "21 1 8:1 relative / rw - ext4 /dev/sda1 rw\n",
        "21 1 8:1 / /mnt/../tools rw - ext4 /dev/sda1 rw\n",
        "21 1 8:1 / /bad\\04 rw - ext4 /dev/sda1 rw\n",
        "21 1 8:1 / /bad\\080 rw - ext4 /dev/sda1 rw\n",
        "21 1 8:1 / /bad\\400 rw - ext4 /dev/sda1 rw\n",
        "21 1 8:1 / /bad\\000 rw - ext4 /dev/sda1 rw\n",
        "21 1 8:1 / / rw - ext4 /dev/sda1 rw\nmalformed\n",
    ] {
        needs_review(approve_mountinfo(Path::new("/opt/tools"), (8, 1), Ok(input.as_bytes().to_vec())));
    }
}

#[test]
fn injected_statfs_refuses_alias_filesystems_at_device_boundaries() {
    for filesystem in ["nullfs", "bindfs", "fuse", "fusefs", "fuse.bindfs"] {
        needs_review(approve_filesystem(2, 1, Ok(filesystem.as_bytes().to_vec())));
        assert!(approve_filesystem(2, 2, Ok(filesystem.as_bytes().to_vec())).is_ok());
    }
    for filesystem in ["apfs", "hfs", "ufs", "zfs"] {
        assert!(approve_filesystem(2, 1, Ok(filesystem.as_bytes().to_vec())).is_ok());
    }
}

#[test]
fn injected_statfs_failure_needs_review_even_without_device_change() {
    for parent in [1, 2] {
        needs_review(approve_filesystem(2, parent, Err(io::Error::from(io::ErrorKind::Other))));
        needs_review(approve_filesystem(2, parent, Ok(Vec::new())));
    }
}

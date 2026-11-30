use super::*;
use std::ffi::OsStr;
use std::os::unix::process::ExitStatusExt;

#[test]
fn pid1_decision() {
    assert!(should_run(1, None, None));
    assert!(!should_run(42, None, None));
    for child in ["", "0", "1"] {
        assert!(should_run(1, Some(OsStr::new(child)), None));
        assert!(!should_run(42, Some(OsStr::new(child)), None));
        assert!(!should_run(1, Some(OsStr::new(child)), Some(OsStr::new("1"))));
    }
    assert!(!should_run(1, None, Some(OsStr::new("1"))));
    for disable in ["", "0", "true"] {
        assert!(should_run(1, None, Some(OsStr::new(disable))));
    }
}

#[test]
fn pid1_exit_codes() {
    for code in [0, 7, 255] {
        assert_eq!(exit_code(std::process::ExitStatus::from_raw(code << 8)), code);
    }
    assert_eq!(exit_code(std::process::ExitStatus::from_raw(libc::SIGTERM)), 143);
    assert_eq!(exit_code(std::process::ExitStatus::from_raw(libc::SIGKILL)), 137);
}

#[test]
fn pid1_key_fd() {
    assert_eq!(parse_key_fd(OsStr::new("3")), Some(3));
    assert_eq!(parse_key_fd(OsStr::new("123")), Some(123));
    for value in ["", "-1", "0", "1", "2", "+3", " 3", "3\n", "fd3", "2147483648"] {
        assert_eq!(parse_key_fd(OsStr::new(value)), None, "{value:?}");
    }
    use std::os::unix::ffi::OsStrExt;
    assert_eq!(parse_key_fd(OsStr::from_bytes(&[255])), None);
}


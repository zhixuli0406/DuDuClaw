//! R7b part 2: the file-owner inventory spawnd takes itself, once per UID
//! allocation, instead of an installer receipt's `unowned_uids`.
//!
//! Scope: only spawnd's own state directories that can hold employee-owned
//! files ([`INVENTORY_ROOTS`]). spawnd cannot see the host's `/home`, `/root`
//! or `/tmp` by design (its unit hides them), so a file an earlier owner of an
//! id left there is outside this inventory.
//!
//! Every uid and gid owning an entry (the root directories included) that
//! falls inside the employee range is collected; an allocation skips every
//! candidate id found as either (an employee's gid is its uid).
//!
//! Safe as root: each root is opened from `/` without following any symlink
//! through root-owned, not group/other-writable components
//! (`bootstrap_mounts::trusted_directory`); entries are read through
//! directory descriptors and inspected with `fstatat(AT_SYMLINK_NOFOLLOW)`, so
//! a symlink is recorded as itself and never followed; a subdirectory is
//! entered only through `openat2(RESOLVE_BENEATH | RESOLVE_NO_SYMLINKS |
//! RESOLVE_NO_MAGICLINKS | RESOLVE_NO_XDEV)`. A mount point (a mounted
//! employee image or any other mount) is recorded by the owner `fstatat`
//! reports for it from the parent and is not entered.
//!
//! Bounded and fail-closed: at most [`MAX_ENTRIES`] entries in total and
//! [`MAX_DEPTH`] levels below a root. Exceeding a bound, or any error other
//! than a root that does not exist yet (fresh install: an empty contribution),
//! fails the whole inventory, and the allocation is refused: unscanned files
//! are never treated as absent.
use duduclaw_isolation::ids::UidRange;
use std::{
    collections::BTreeSet,
    ffi::{CStr, CString, OsStr},
    io, mem,
    os::{
        fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, IntoRawFd, OwnedFd},
        unix::ffi::OsStrExt,
    },
    path::{Path, PathBuf},
};

/// The spawnd state directories that can hold employee-owned files.
pub const INVENTORY_ROOTS: [&str; 5] = [
    crate::work_anchor::WORK_ANCHOR_DIRECTORY,
    crate::host::STORAGE_IMAGES,
    crate::host::STORAGE_JOURNAL,
    crate::installed::PROJECTIONS_DIRECTORY,
    crate::installed::ETC_STATE_DIRECTORY,
];
/// Entries inspected across all roots, at most.
pub const MAX_ENTRIES: usize = 200_000;
/// Levels below a root, at most (an entry directly in a root is level 1).
pub const MAX_DEPTH: usize = 12;

/// The scan's bounds ([`Limits::INSTALLED`] in production; smaller in tests).
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    pub entries: usize,
    pub depth: usize,
}
impl Limits {
    pub const INSTALLED: Self = Self {
        entries: MAX_ENTRIES,
        depth: MAX_DEPTH,
    };
}

/// In-range owners seen, and how many entries were inspected.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Inventory {
    pub uids: BTreeSet<u32>,
    pub gids: BTreeSet<u32>,
    pub entries: usize,
}
impl Inventory {
    /// Every id found as an owning uid or gid.
    pub fn occupied(&self) -> BTreeSet<u32> {
        self.uids.union(&self.gids).copied().collect()
    }
}

/// `file-owner inventory: <what>`: how a failed scan is reported.
fn refused(what: impl std::fmt::Display) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!("file-owner inventory: {what}"),
    )
}
/// A failure inside one root's walk, prefixed by [`scan`] with the root.
fn failed(what: impl std::fmt::Display) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, what.to_string())
}

/// `fstatat(directory, name, flags)`.
fn stat_at(directory: BorrowedFd<'_>, name: &CStr, flags: i32) -> io::Result<libc::stat> {
    let mut stat: libc::stat = unsafe { mem::zeroed() };
    if unsafe { libc::fstatat(directory.as_raw_fd(), name.as_ptr(), &mut stat, flags) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(stat)
}
fn is_directory(stat: &libc::stat) -> bool {
    stat.st_mode & libc::S_IFMT == libc::S_IFDIR
}

#[repr(C)]
struct OpenHow {
    flags: u64,
    mode: u64,
    resolve: u64,
}
/// `name` beneath `directory` as a directory, on the same mount: no symlink,
/// no magic link, no escape, no mount crossing (EXDEV for a mount point).
fn open_same_mount_directory(directory: BorrowedFd<'_>, name: &CStr) -> io::Result<OwnedFd> {
    let how = OpenHow {
        flags: (libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC) as u64,
        mode: 0,
        resolve: libc::RESOLVE_BENEATH
            | libc::RESOLVE_NO_SYMLINKS
            | libc::RESOLVE_NO_MAGICLINKS
            | libc::RESOLVE_NO_XDEV,
    };
    let raw = unsafe {
        libc::syscall(
            libc::SYS_openat2,
            directory.as_raw_fd(),
            name.as_ptr(),
            &how,
            mem::size_of::<OpenHow>(),
        )
    };
    if raw < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { OwnedFd::from_raw_fd(raw as i32) })
}

/// The names in `directory` (not `.`/`..`), read through a fresh descriptor
/// of it; more than `limit` names is the entry bound.
fn names(directory: BorrowedFd<'_>, limit: usize) -> io::Result<Vec<CString>> {
    let raw = open_same_mount_directory(directory, c".")?.into_raw_fd();
    let stream = unsafe { libc::fdopendir(raw) };
    if stream.is_null() {
        let error = io::Error::last_os_error();
        unsafe {
            libc::close(raw);
        }
        return Err(error);
    }
    struct Stream(*mut libc::DIR);
    impl Drop for Stream {
        fn drop(&mut self) {
            unsafe {
                libc::closedir(self.0);
            }
        }
    }
    let stream = Stream(stream);
    let mut names = Vec::new();
    loop {
        unsafe {
            *libc::__errno_location() = 0;
        }
        let entry = unsafe { libc::readdir(stream.0) };
        if entry.is_null() {
            let error = io::Error::last_os_error();
            if error.raw_os_error() != Some(0) {
                return Err(error);
            }
            return Ok(names);
        }
        let name = unsafe { CStr::from_ptr((*entry).d_name.as_ptr()) };
        if matches!(name.to_bytes(), b"." | b"..") {
            continue;
        }
        if names.len() == limit {
            return Err(failed(format_args!(
                "entry bound exceeded ({limit} entries left)"
            )));
        }
        names.push(name.to_owned());
    }
}

/// Who owns an entry, from its `fstatat`: `(st_uid, st_gid)` in production;
/// tests substitute owners by relative path (they cannot chown).
pub type OwnerOf<'a> = &'a mut dyn FnMut(&Path, &libc::stat) -> (u32, u32);
/// Opens a root directory; `NotFound` means the root does not exist yet.
pub type OpenRoot<'a> = &'a dyn Fn(&Path) -> io::Result<OwnedFd>;

struct Walk<'a> {
    range: UidRange,
    limits: Limits,
    owner: OwnerOf<'a>,
    inventory: Inventory,
}
impl Walk<'_> {
    fn record(&mut self, path: &Path, stat: &libc::stat) {
        let (uid, gid) = (self.owner)(path, stat);
        let range = self.range;
        let inside = |id: u32| id >= range.first && id <= range.last;
        if inside(uid) {
            self.inventory.uids.insert(uid);
        }
        if inside(gid) {
            self.inventory.gids.insert(gid);
        }
    }
    /// Every entry of `directory` (at `relative`, `depth` levels below its
    /// root), recursively; the descriptor chain held is at most the depth bound.
    fn directory(
        &mut self,
        directory: BorrowedFd<'_>,
        relative: &Path,
        depth: usize,
    ) -> io::Result<()> {
        let names = names(directory, self.limits.entries - self.inventory.entries)?;
        self.inventory.entries += names.len();
        let depth = depth + 1;
        for name in names {
            let path = relative.join(OsStr::from_bytes(name.to_bytes()));
            if depth > self.limits.depth {
                return Err(failed(format_args!(
                    "{path:?} deeper than {} levels",
                    self.limits.depth
                )));
            }
            let stat = stat_at(directory, &name, libc::AT_SYMLINK_NOFOLLOW)
                .map_err(|error| failed(format_args!("{path:?}: {error}")))?;
            self.record(&path, &stat);
            if !is_directory(&stat) {
                continue;
            }
            match open_same_mount_directory(directory, &name) {
                Ok(child) => {
                    let opened = stat_at(
                        child.as_fd(),
                        c"",
                        libc::AT_EMPTY_PATH | libc::AT_SYMLINK_NOFOLLOW,
                    )?;
                    if opened.st_dev != stat.st_dev || opened.st_ino != stat.st_ino {
                        return Err(failed(format_args!("{path:?} changed while scanned")));
                    }
                    self.directory(child.as_fd(), &path, depth)?;
                }
                // A mount point: its owner (as seen from here) is recorded; never entered.
                Err(error) if error.raw_os_error() == Some(libc::EXDEV) => {}
                Err(error) => return Err(failed(format_args!("{path:?}: {error}"))),
            }
        }
        Ok(())
    }
}

/// The inventory of `roots` for `range` (see the module documentation).
/// `open_root` and `owner` are the production opener/owner except in tests.
pub fn scan(
    roots: &[impl AsRef<Path>],
    range: UidRange,
    limits: Limits,
    open_root: OpenRoot<'_>,
    owner: OwnerOf<'_>,
) -> io::Result<Inventory> {
    let mut walk = Walk {
        range,
        limits,
        owner,
        inventory: Inventory::default(),
    };
    for root in roots {
        let root = root.as_ref();
        let directory = match open_root(root) {
            Ok(directory) => directory,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(refused(format_args!("{}: {error}", root.display()))),
        };
        let stat = stat_at(
            directory.as_fd(),
            c"",
            libc::AT_EMPTY_PATH | libc::AT_SYMLINK_NOFOLLOW,
        )?;
        if !is_directory(&stat) {
            return Err(refused(format_args!(
                "{} is not a directory",
                root.display()
            )));
        }
        walk.record(Path::new(""), &stat);
        walk.directory(directory.as_fd(), &PathBuf::new(), 0)
            .map_err(|error| refused(format_args!("{}: {error}", root.display())))?;
    }
    Ok(walk.inventory)
}

/// The production inventory: [`INVENTORY_ROOTS`] through the trusted-directory
/// opener, real owners, [`Limits::INSTALLED`]. A failure is logged (it refuses
/// the allocation that asked for it).
pub fn scan_installed(range: UidRange) -> io::Result<Inventory> {
    let result = scan(
        &INVENTORY_ROOTS,
        range,
        Limits::INSTALLED,
        &crate::bootstrap_mounts::trusted_directory,
        &mut |_: &Path, stat: &libc::stat| (stat.st_uid, stat.st_gid),
    );
    if let Err(error) = &result {
        eprintln!("duduclaw-spawnd: UID allocation refused: {error}");
    }
    result
}

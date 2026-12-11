use super::*;
use std::{fs::File, os::windows::{ffi::OsStringExt, io::AsRawHandle}};
// `pin_directories_against_rename`, not `pin_directories`: attribute-only
// handles do not take part in NTFS sharing checks and would not stop a rename.
use crate::private_sqlite::windows::{identity, local_home, pin_directories_against_rename as pin_directories};
use windows_sys::Win32::Storage::FileSystem::GetFinalPathNameByHandleW;

#[derive(Debug)]
pub(super) struct Directory {
    // Every ancestor denies FILE_SHARE_DELETE, including both spellings.
    _pins: Vec<File>,
    final_path: PathBuf,
}

fn final_path(file: &File) -> io::Result<PathBuf> {
    let mut buffer = vec![0u16; 32768];
    let length = unsafe { GetFinalPathNameByHandleW(file.as_raw_handle(), buffer.as_mut_ptr(), buffer.len() as u32, 0) };
    if length == 0 { return Err(io::Error::last_os_error()); }
    if length as usize >= buffer.len() { return Err(denied()); }
    buffer.truncate(length as usize);
    Ok(PathBuf::from(std::ffi::OsString::from_wide(&buffer)))
}

impl Directory {
    pub(super) fn open(home: &Path, agent: &str, path: &Path) -> io::Result<(Self, PathBuf)> {
        let owner_path = local_home(home)?.join("agents").join(agent);
        let mut pins = pin_directories(&owner_path)?.ok_or_else(denied)?;
        let owner_id = identity(pins.last().ok_or_else(denied)?)?;
        let candidate_path = local_home(path)?;
        let candidate = pin_directories(&candidate_path)?.ok_or_else(denied)?;
        let cwd = candidate.last().ok_or_else(denied)?;
        if !super::windows_owner_matches(identity(cwd)?, owner_id) { return Err(denied()); }
        let final_path = final_path(cwd)?;
        // Also pin the final spelling passed to CreateProcess. This prevents a
        // checked ancestor from being renamed between path selection and spawn.
        let final_pins = pin_directories(&local_home(&final_path)?)?.ok_or_else(denied)?;
        if !super::windows_owner_matches(identity(final_pins.last().ok_or_else(denied)?)?, owner_id) {
            return Err(denied());
        }
        pins.extend(candidate);
        pins.extend(final_pins);
        Ok((Self { _pins: pins, final_path: final_path.clone() }, final_path))
    }
}

pub(super) fn apply(directory: Arc<Directory>, command: &mut Command) -> io::Result<()> {
    // Windows has no fchdir-based CreateProcess API. Hold all deny-delete pins
    // through spawn and use the verified handle's final path. Local drive
    // mappings must remain stable; same-account/admin drive remapping is outside
    // this guarantee (the same constraint as secure-db). UNC/reparse paths and
    // outside-home/subdirectory cwd are intentionally refused on Windows.
    command.current_dir(&directory.final_path);
    Ok(())
}

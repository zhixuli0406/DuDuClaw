//! Dedicated global standing-send file lease shared with core lifecycle writers.
//! DB transactions are short and must finish before provider I/O/publication.
use std::{path::Path, time::Duration};
use crate::fs_safe::sqlite::{self, Access, Connection};

pub(crate) const PROVIDER_TIMEOUT: Duration = Duration::from_secs(15);
pub(crate) const WAIT: Duration = duduclaw_core::standing_send_lease::WAIT;

pub(crate) struct SendLease { _guard: duduclaw_core::fs_lock::FileLockGuard }
impl SendLease {
    pub(crate) fn acquire(home: &Path) -> Result<Self, String> {
        crate::approval::verify_live_io()?;
        let guard = duduclaw_core::standing_send_lease::acquire(home, WAIT)
            .map_err(|e| format!("standing send/revoke lease unavailable: {e}"))?;
        crate::approval::verify_live_io()?;
        Ok(Self { _guard: guard })
    }

    pub(crate) fn for_revocation(home: &Path, wait: Duration) -> Result<Option<Self>, String> {
        crate::approval::verify_live_io()?;
        let guard = duduclaw_core::standing_send_lease::for_revocation(home, wait);
        crate::approval::verify_live_io()?;
        Ok(guard.map(|guard| Self { _guard: guard }))
    }
}

pub(crate) fn open_ledger(home: &Path) -> Result<Connection, String> {
    crate::approval::verify_live_io()?;
    let path = sqlite::database_path(home, "approvals.db");
    let conn = sqlite::open_existing(path.parent().ok_or("missing approvals directory")?, "approvals.db", Access::ReadWrite)?;
    conn.busy_timeout(Duration::from_secs(5)).map_err(|e| e.to_string())?;
    Ok(conn)
}

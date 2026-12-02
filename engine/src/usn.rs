//! A volume's NTFS change journal (USN journal), read *without* administrator rights: which
//! folders had entries created, deleted, renamed or changed since a saved position. The
//! Space Lens directory cache uses it like FSEvents on macOS (`dircache.rs`): a folder no
//! record names since its listing was read is trusted without a stat.
//!
//! `FSCTL_QUERY_USN_JOURNAL` works on a handle opened for attributes only, and
//! `FSCTL_READ_UNPRIVILEGED_USN_JOURNAL` (Windows 10 1709+) returns records without the
//! names but with the parent folder's file id, which is all the cache needs.
//!
//! Limit: NTFS posts the data changes of a file that is still open (a log, a database, a VM
//! disk being written) when it is closed, so such a file's folder can look unchanged for a
//! while; `dircache::VOUCHED_AGE` is short on Windows for that reason.

use std::collections::HashMap;
use std::path::Path;
use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_BACKUP_SEMANTICS, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE,
    FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows_sys::Win32::System::IO::DeviceIoControl;
use windows_sys::Win32::System::Ioctl::{
    FSCTL_QUERY_USN_JOURNAL, FSCTL_READ_UNPRIVILEGED_USN_JOURNAL, READ_USN_JOURNAL_DATA_V1,
    USN_JOURNAL_DATA_V0, USN_RECORD_V2,
};

/// Where a volume's journal stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Journal {
    /// Changes when the journal is deleted and created again: older positions mean nothing.
    pub id: u64,
    /// The oldest record still kept (older ones were dropped as the journal wrapped).
    pub first: i64,
    /// Where the next record will go.
    pub next: i64,
}

struct Handle(windows_sys::Win32::Foundation::HANDLE);

impl Drop for Handle {
    fn drop(&mut self) {
        unsafe {
            CloseHandle(self.0);
        }
    }
}

/// A handle on the volume holding `path` (the folder itself, opened for attributes only).
fn open(path: &Path) -> Option<Handle> {
    let w = crate::fs::wide(path);
    let h = unsafe {
        CreateFileW(
            w.as_ptr(),
            FILE_READ_ATTRIBUTES,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            std::ptr::null(),
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS,
            std::ptr::null_mut(),
        )
    };
    (h != INVALID_HANDLE_VALUE).then_some(Handle(h))
}

fn query_on(h: &Handle) -> Option<Journal> {
    let mut jd: USN_JOURNAL_DATA_V0 = unsafe { std::mem::zeroed() };
    let mut got = 0u32;
    let ok = unsafe {
        DeviceIoControl(
            h.0,
            FSCTL_QUERY_USN_JOURNAL,
            std::ptr::null(),
            0,
            (&mut jd as *mut USN_JOURNAL_DATA_V0).cast(),
            std::mem::size_of::<USN_JOURNAL_DATA_V0>() as u32,
            &mut got,
            std::ptr::null_mut(),
        )
    };
    (ok != 0).then_some(Journal {
        id: jd.UsnJournalID,
        first: jd.FirstUsn,
        next: jd.NextUsn,
    })
}

/// The journal of the volume holding `path`; `None` when it has none (FAT, exFAT, network,
/// journal turned off).
pub fn query(path: &Path) -> Option<Journal> {
    query_on(&open(path)?)
}

/// What the journal says since a saved position.
pub enum Changes {
    /// The folders (by file id) that had entries created, deleted, renamed or changed, each
    /// with the position of its last record.
    Folders(HashMap<u64, i64>),
    /// Another journal now, records dropped, too much changed, or the read failed: nothing
    /// can be vouched for (a plain listing is then the same work).
    Lost,
}

/// Folders changed since `from` (a position saved with journal `id`). More than `max`
/// folders is "too much changed".
pub fn changes(path: &Path, id: u64, from: i64, max: usize) -> Changes {
    let Some(h) = open(path) else {
        return Changes::Lost;
    };
    let Some(j) = query_on(&h) else {
        return Changes::Lost;
    };
    if j.id != id || from < j.first || from > j.next {
        return Changes::Lost;
    }
    let mut req = READ_USN_JOURNAL_DATA_V1 {
        StartUsn: from,
        ReasonMask: u32::MAX,
        ReturnOnlyOnClose: 0,
        Timeout: 0,
        BytesToWaitFor: 0,
        UsnJournalID: id,
        MinMajorVersion: 2,
        MaxMajorVersion: 2,
    };
    let mut buf = vec![0u8; 1 << 16];
    let mut folders: HashMap<u64, i64> = HashMap::new();
    let mut at = from;
    while at < j.next {
        let mut got = 0u32;
        let ok = unsafe {
            DeviceIoControl(
                h.0,
                FSCTL_READ_UNPRIVILEGED_USN_JOURNAL,
                (&req as *const READ_USN_JOURNAL_DATA_V1).cast(),
                std::mem::size_of::<READ_USN_JOURNAL_DATA_V1>() as u32,
                buf.as_mut_ptr().cast(),
                buf.len() as u32,
                &mut got,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 {
            return Changes::Lost;
        }
        let got = got as usize;
        if got < 8 {
            break;
        }
        let next = i64::from_le_bytes(buf[..8].try_into().unwrap());
        let mut off = 8usize;
        while off + std::mem::size_of::<USN_RECORD_V2>() <= got {
            // records are 8-byte aligned in the buffer; read the header without assuming more
            let rec: USN_RECORD_V2 =
                unsafe { std::ptr::read_unaligned(buf.as_ptr().add(off).cast()) };
            if rec.RecordLength == 0 {
                break;
            }
            if rec.MajorVersion == 2 {
                let last = folders.entry(rec.ParentFileReferenceNumber).or_insert(rec.Usn);
                *last = (*last).max(rec.Usn);
                if folders.len() > max {
                    return Changes::Lost;
                }
            }
            off += rec.RecordLength as usize;
        }
        if next <= at {
            break;
        }
        at = next;
        req.StartUsn = next;
    }
    Changes::Folders(folders)
}

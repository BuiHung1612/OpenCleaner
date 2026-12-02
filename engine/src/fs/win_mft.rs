//! Whole-volume listing from the NTFS master file table (see `crate::mft`), for a process that
//! is already elevated: the raw volume can't be read otherwise. A scan of a whole drive holds
//! an [`acquire`]d table for its duration, built in memory by reading the MFT front to back;
//! `read_dir` answers from it and returns None for anything it cannot place (the walker then
//! reads that directory normally). Without administrator rights, on ReFS/FAT, or on any error,
//! nothing is loaded and every directory is read the usual way (`win.rs`).
//!
//! ponytail: the table is rebuilt for every scan and not kept current, so it can list a file
//! deleted during the scan. Keeping it current from the USN journal needs a persistent
//! snapshot written by an elevated helper (UAC); that is on branch `wip/windows-mft-uac`,
//! held back until the helper's file location and ACLs are sound.

use super::win::{kind_of, online_only};
use super::{Entry, Kind};
use crate::mft::{self, Table};
use std::ffi::OsString;
use std::io;
use std::os::windows::ffi::OsStringExt;
use std::path::Path;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use windows_sys::Win32::Foundation::{CloseHandle, GENERIC_READ, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_BEGIN, GetVolumeInformationW, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
    ReadFile, SetFilePointerEx,
};
use windows_sys::Win32::System::IO::DeviceIoControl;
use windows_sys::Win32::System::Ioctl::{
    FSCTL_GET_NTFS_VOLUME_DATA, NTFS_VOLUME_DATA_BUFFER,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

const CHUNK: u64 = 1 << 20;
/// Drives whose table could not be built: not tried again every scan.
static FAILED: Mutex<Vec<char>> = Mutex::new(Vec::new());

struct Loaded {
    letter: char,
    serial: u64,
    table: Table,
    /// Directories already resolved: lowercase path below the drive root -> record. The walker
    /// reads every directory by path; walking the tree from the root for each one is quadratic
    /// on wide folders, so each listing records its subfolders for the reads that follow.
    dirs: Mutex<HashMap<String, u32>>,
}

static TABLES: RwLock<Vec<(Arc<Loaded>, usize)>> = RwLock::new(Vec::new());

fn elevated() -> bool {
    static E: OnceLock<bool> = OnceLock::new();
    *E.get_or_init(|| unsafe {
        let mut tok = std::ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut tok) == 0 {
            return false;
        }
        let mut el = TOKEN_ELEVATION { TokenIsElevated: 0 };
        let mut n = 0u32;
        let ok = GetTokenInformation(
            tok,
            TokenElevation,
            (&mut el as *mut TOKEN_ELEVATION).cast(),
            size_of::<TOKEN_ELEVATION>() as u32,
            &mut n,
        );
        CloseHandle(tok);
        ok != 0 && el.TokenIsElevated != 0
    })
}

/// `X:` and the components below it, for `X:\a\b` or `\\?\X:\a\b`.
fn split(path: &Path) -> Option<(char, Vec<String>)> {
    let s = path.to_str()?;
    let s = s.strip_prefix(r"\\?\").unwrap_or(s);
    let mut chars = s.chars();
    let letter = chars.next().filter(char::is_ascii_alphabetic)?;
    if chars.next()? != ':' {
        return None;
    }
    let comps = s[2..].split('\\').filter(|c| !c.is_empty()).map(String::from).collect();
    Some((letter.to_ascii_uppercase(), comps))
}

struct Vol {
    h: windows_sys::Win32::Foundation::HANDLE,
    cluster: u64,
    rec: u64,
    runs: Vec<mft::Run>,
    /// bytes of the MFT's data
    real: u64,
    serial: u64,
}
impl Drop for Vol {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.h) };
    }
}

fn ioctl<T>(h: windows_sys::Win32::Foundation::HANDLE, code: u32, input: Option<&mut [u8]>, out: &mut T) -> bool {
    let mut n = 0u32;
    let (ip, il) = input.map_or((std::ptr::null(), 0), |b| (b.as_ptr().cast(), b.len() as u32));
    unsafe {
        DeviceIoControl(h, code, ip, il, (out as *mut T).cast(), size_of::<T>() as u32, &mut n, std::ptr::null_mut()) != 0
    }
}

impl Vol {
    fn read_at(&self, off: u64, buf: &mut [u8]) -> io::Result<()> {
        let mut got = 0u32;
        let ok = unsafe {
            SetFilePointerEx(self.h, off as i64, std::ptr::null_mut(), FILE_BEGIN) != 0
                && ReadFile(self.h, buf.as_mut_ptr().cast(), buf.len() as u32, &mut got, std::ptr::null_mut()) != 0
        };
        if !ok {
            return Err(io::Error::last_os_error());
        }
        if got as usize != buf.len() {
            return Err(io::Error::from(io::ErrorKind::UnexpectedEof));
        }
        Ok(())
    }

    fn open(letter: char) -> io::Result<Vol> {
        let bad = || io::Error::from(io::ErrorKind::InvalidData);
        let path: Vec<u16> = format!(r"\\.\{letter}:").encode_utf16().chain([0]).collect();
        let h = unsafe {
            CreateFileW(
                path.as_ptr(),
                GENERIC_READ,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                std::ptr::null(),
                OPEN_EXISTING,
                0,
                std::ptr::null_mut(),
            )
        };
        if h == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        let mut vol = Vol { h, cluster: 0, rec: 0, runs: Vec::new(), real: 0, serial: 0 };
        let mut v: NTFS_VOLUME_DATA_BUFFER = unsafe { std::mem::zeroed() };
        // fails on ReFS and FAT: the caller walks folders as usual
        if !ioctl(h, FSCTL_GET_NTFS_VOLUME_DATA, None, &mut v) {
            return Err(io::Error::last_os_error());
        }
        let (cluster, rec) = (v.BytesPerCluster as u64, v.BytesPerFileRecordSegment as u64);
        if rec == 0 || rec > CHUNK || !CHUNK.is_multiple_of(rec) || !CHUNK.is_multiple_of(cluster) {
            return Err(bad());
        }
        let mut rec0 = vec![0u8; rec as usize];
        vol.read_at(v.MftStartLcn as u64 * cluster, &mut rec0)?;
        let (runs, real) = mft::mft_runs(&mut rec0).ok_or_else(bad)?;
        (vol.cluster, vol.rec, vol.runs, vol.real, vol.serial) = (cluster, rec, runs, real, v.VolumeSerialNumber as u64);
        Ok(vol)
    }

    /// The whole table, read front to back.
    fn build(&self, cancel: &AtomicBool) -> io::Result<Table> {
        let (cluster, rec) = (self.cluster, self.rec);
        let mut table = Table::new((self.real / rec) as usize);
        let mut buf = vec![0u8; CHUNK as usize];
        let mut recno = 0u32;
        let mut left = self.real;
        for run in &self.runs {
            let bytes = (run.len * cluster).min(left);
            let Some(lcn) = run.lcn else {
                recno += (bytes / rec) as u32;
                left -= bytes;
                continue;
            };
            let mut done = 0;
            while done < bytes {
                if cancel.load(Ordering::Relaxed) {
                    return Err(io::Error::from(io::ErrorKind::Interrupted));
                }
                let take = CHUNK.min(bytes - done);
                // the volume wants whole sectors: round the read up, parse only `take`
                let read = take.next_multiple_of(cluster);
                self.read_at(lcn * cluster + done, &mut buf[..read as usize])?;
                for r in buf[..take as usize].chunks_exact_mut(rec as usize) {
                    table.add(recno, r);
                    recno += 1;
                }
                done += take;
            }
            left -= bytes;
        }
        table.finish();
        Ok(table)
    }
}

fn is_ntfs(letter: char) -> bool {
    let root: Vec<u16> = format!("{letter}:\\").encode_utf16().chain([0]).collect();
    let mut fs = [0u16; 32];
    let ok = unsafe {
        GetVolumeInformationW(root.as_ptr(), std::ptr::null_mut(), 0, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut(), fs.as_mut_ptr(), 32)
    };
    ok != 0 && fs.starts_with(&"NTFS".encode_utf16().collect::<Vec<_>>()) && fs[4] == 0
}

/// Loads the table of `root`'s drive when `root` is a whole drive (`C:\`), this process is
/// elevated and the drive is NTFS. Returns the letter to hand to [`release`].
pub(super) fn acquire(root: &Path, cancel: &AtomicBool) -> Option<char> {
    let (letter, comps) = split(root)?;
    if !comps.is_empty() || !elevated() {
        return None;
    }
    {
        let mut t = TABLES.write().ok()?;
        if let Some((_, refs)) = t.iter_mut().find(|(l, _)| l.letter == letter) {
            *refs += 1;
            return Some(letter);
        }
    }
    if !is_ntfs(letter) || FAILED.lock().ok()?.contains(&letter) {
        return None;
    }
    let built = Vol::open(letter).and_then(|v| Ok((v.build(cancel)?, v.serial)));
    let (table, serial) = match built {
        Ok(b) => b,
        Err(e) => {
            if e.kind() != io::ErrorKind::Interrupted {
                FAILED.lock().ok()?.push(letter);
            }
            return None;
        }
    };
    let loaded = Loaded { letter, serial, table, dirs: Mutex::new(HashMap::new()) };
    let mut t = TABLES.write().ok()?;
    match t.iter_mut().find(|(l, _)| l.letter == letter) {
        Some((_, refs)) => *refs += 1,
        None => t.push((Arc::new(loaded), 1)),
    }
    Some(letter)
}

pub(super) fn release(letter: char) {
    if let Ok(mut t) = TABLES.write()
        && let Some(i) = t.iter().position(|(l, _)| l.letter == letter)
    {
        t[i].1 -= 1;
        if t[i].1 == 0 {
            t.swap_remove(i);
        }
    }
}

/// Lists `dir` from a loaded table. None: no table for it, or it is not a plain directory in
/// the table (made after the load, a link): read it from the disk instead.
pub(super) fn read_dir(dir: &Path, visit: &mut dyn FnMut(&Entry)) -> Option<()> {
    let (letter, comps) = split(dir)?;
    let loaded = TABLES.read().ok()?.iter().find(|(l, _)| l.letter == letter)?.0.clone();
    let t = &loaded.table;
    let key = comps.iter().map(|c| c.to_lowercase()).collect::<Vec<_>>().join("\\");
    let known = loaded.dirs.lock().ok()?.get(&key).copied();
    let rec = match known {
        Some(r) => r,
        None => t.lookup(comps.iter().map(String::as_str))?,
    };
    let node = t.node(rec)?;
    if !node.is_dir || kind_of(node.attrs, node.tag) != Kind::Dir {
        return None;
    }
    let mut subdirs = Vec::new();
    for (child, name) in t.children(rec) {
        let Some(n) = t.node(child) else { continue };
        let kind = kind_of(n.attrs, n.tag);
        let name = OsString::from_wide(name);
        if kind == Kind::Dir {
            let lower = name.to_string_lossy().to_lowercase();
            subdirs.push((if key.is_empty() { lower } else { format!("{key}\\{lower}") }, child));
        }
        visit(&Entry {
            kind,
            online_only: online_only(n.attrs),
            dev: loaded.serial as u32 as u64,
            ino: n.file_id(child),
            // like the directory listing: no link count, so sizers count once per file id
            nlink: 0,
            alloc: n.alloc,
            len: n.len,
            mtime: super::portable::filetime_to_unix(n.mtime),
            atime: super::portable::filetime_to_unix(n.atime),
            ..Entry::empty(name)
        });
    }
    if let Ok(mut d) = loaded.dirs.lock() {
        d.extend(subdirs);
    }
    Some(())
}

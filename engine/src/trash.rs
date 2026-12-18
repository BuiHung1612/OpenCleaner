//! Moving to the Trash (macOS) or Recycle Bin (Windows) the way the system does it, so the
//! user can put things back from Finder / Explorer.

use std::io;
use std::path::{Path, PathBuf};

/// A relevant macOS Settings pane, not a claim that a TCC grant is missing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub enum PermissionArea {
    FilesAndFolders,
    FullDiskAccess,
    AppManagement,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct PermissionHint {
    pub path: PathBuf,
    pub area: PermissionArea,
}

#[cfg(target_os = "macos")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Attribution {
    Source,
    Unknown, // Could concern a descendant, the Trash destination, etc.
    NoHint,  // Known non-privacy obstruction or an explicitly different path.
}

#[cfg(target_os = "macos")]
#[derive(Debug)]
struct MacDiagnostic {
    message: String,
    errno: Option<i32>,
    attribution: Attribution,
}

#[cfg(target_os = "macos")]
impl std::fmt::Display for MacDiagnostic {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

#[cfg(target_os = "macos")]
impl std::error::Error for MacDiagnostic {}

#[cfg(target_os = "macos")]
fn native_cause(error: &io::Error) -> (Option<i32>, Attribution) {
    error
        .get_ref()
        .and_then(|e| e.downcast_ref::<MacDiagnostic>())
        .map_or((error.raw_os_error(), Attribution::Unknown), |d| {
            (d.errno, d.attribution)
        })
}

/// Only after an actual source failure for a checked selection. Never inspect TCC,
/// probe unrelated protected data, request privileges, or classify localized strings.
#[cfg(target_os = "macos")]
pub(crate) fn permission_hint(
    path: &Path,
    home: &Path,
    error: &io::Error,
) -> Option<PermissionHint> {
    let (errno, attribution) = native_cause(error);
    if errno != Some(libc::EPERM) || attribution == Attribution::NoHint {
        return None;
    }
    let area = permission_area(path, home, Path::new("/Applications"))?;
    if attribution == Attribution::Unknown {
        // A recursive delete or Foundation error without a source location can
        // describe a different entry. Require independent evidence at the selected entry.
        let check = trash_preflight(path).err()?;
        if native_cause(&check) != (Some(libc::EPERM), Attribution::Source) {
            return None;
        }
    }
    let scope_root = if area == PermissionArea::AppManagement {
        Path::new("/Applications")
    } else {
        home
    };
    if !source_allows_privacy_hint(path, scope_root) {
        return None;
    }
    Some(PermissionHint {
        path: path.to_owned(),
        area,
    })
}

#[cfg(not(target_os = "macos"))]
pub(crate) fn permission_hint(_: &Path, _: &Path, _: &io::Error) -> Option<PermissionHint> {
    None
}

#[cfg(target_os = "macos")]
fn permission_area(path: &Path, home: &Path, applications: &Path) -> Option<PermissionArea> {
    if !crate::rules::is_clean_path(path) || in_trash(path) {
        return None;
    }
    if let Ok(rel) = path.strip_prefix(home) {
        // A bundle/data library can have a second protection independent of its
        // containing Desktop/Documents folder. Don't suggest a broader grant.
        if rel.components().any(|part| {
            Path::new(part.as_os_str()).extension().is_some_and(|e| {
                e.eq_ignore_ascii_case("app")
                    || e.eq_ignore_ascii_case("photoslibrary")
                    || e.eq_ignore_ascii_case("photolibrary")
            })
        }) {
            return None;
        }
        let below = |scope: &str| {
            rel.strip_prefix(scope)
                .is_ok_and(|tail| tail.file_name().is_some())
        };
        if ["Desktop", "Documents", "Downloads"].into_iter().any(below) {
            return Some(PermissionArea::FilesAndFolders);
        }
        // No blanket rule for ~/Library. In particular, a cache/container
        // denial is not evidence that Full Disk Access is the right remedy.
        if ["Library/Mail", "Library/Messages", "Library/Safari"]
            .into_iter()
            .any(below)
        {
            return Some(PermissionArea::FullDiskAccess);
        }
    }
    let rel = path.strip_prefix(applications).ok()?;
    if !(1..=2).contains(&rel.components().count())
        || !path.extension().is_some_and(|s| s == "app")
        || !std::fs::symlink_metadata(path).is_ok_and(|m| m.is_dir())
    {
        return None;
    }
    let contents = path.join("Contents");
    let info = contents.join("Info.plist");
    if !std::fs::symlink_metadata(contents).is_ok_and(|m| m.is_dir())
        || !std::fs::symlink_metadata(&info)
            .is_ok_and(|m| m.is_file() && m.len() <= 2 * 1024 * 1024)
    {
        return None;
    }
    let plist = plist::Value::from_file(info).ok()?;
    let dict = plist.as_dictionary()?;
    let id = dict.get("CFBundleIdentifier")?.as_string()?;
    if dict.get("CFBundlePackageType")?.as_string()? != "APPL"
        || id.is_empty()
        || id.to_ascii_lowercase().starts_with("com.apple.")
        || id.to_ascii_lowercase().starts_with("io.github.opencleaner")
    {
        return None;
    }
    Some(PermissionArea::AppManagement)
}

#[cfg(target_os = "macos")]
fn source_allows_privacy_hint(path: &Path, scope_root: &Path) -> bool {
    use std::os::macos::fs::MetadataExt;
    use std::os::unix::ffi::OsStrExt;
    let Some(parent) = path.parent() else {
        return false;
    };
    let (Ok(item), Ok(dir)) = (std::fs::symlink_metadata(path), std::fs::metadata(parent)) else {
        return false;
    };
    const RESTRICTED: u32 = 0x0008_0000; // SF_RESTRICTED
    let uid = unsafe { libc::geteuid() };
    if flag_obstruction(item.st_flags(), dir.st_flags()).is_some()
        || (item.st_flags() | dir.st_flags()) & RESTRICTED != 0
        || item.st_dev() != dir.st_dev()
        || !std::fs::metadata(scope_root).is_ok_and(|root| root.st_dev() == dir.st_dev())
        || (dir.st_mode() & u32::from(libc::S_ISVTX) != 0
            && uid != 0
            && uid != dir.st_uid()
            && uid != item.st_uid())
    {
        return false;
    }
    let Ok(folder) = std::ffi::CString::new(parent.as_os_str().as_bytes()) else {
        return false;
    };
    let mut st: libc::statfs = unsafe { std::mem::zeroed() };
    unsafe {
        libc::statfs(folder.as_ptr(), &mut st) == 0
            && st.f_flags & libc::MNT_RDONLY as u32 == 0
            && st.f_flags & libc::MNT_LOCAL as u32 != 0
    }
}

/// Moves `path` to the Trash; returns where it went when the system says (macOS), so it
/// can be put back from History.
#[cfg(target_os = "macos")]
pub fn move_to_trash(path: &Path) -> io::Result<Option<PathBuf>> {
    // Given something it cannot remove, macOS copies it into the Trash and then reports
    // success or an error depending on the system: never ask it to move what cannot move.
    trash_preflight(path)?;
    let before = Some(source_identity(path)?);
    let to = mac::trash(path)?;
    let now = original_after_trash(source_identity(path))?;
    if now.is_none() {
        return Ok(to);
    }
    // Still there after "success". What it cannot remove (an item on a read-only or
    // protected volume) is *copied* to the Trash and reported as trashed: undo the copy,
    // but only when it is surely one (see is_trash_copy), never the real item.
    let in_trash = to.as_deref().and_then(crate::guard::identity);
    if let Some(copy) = to.as_deref()
        && is_trash_copy(before, now, in_trash)
    {
        remove_trash_copy(copy);
    } else if now != before {
        // it moved, and something new took its place since
        return Ok(to);
    }
    Err(io::Error::other(
        "macOS reported a move to the Trash, but the original is still in place",
    ))
}

#[cfg(target_os = "macos")]
fn source_identity(path: &Path) -> io::Result<crate::guard::Identity> {
    let e = crate::fs::stat(path, crate::fs::Detail::Basic)?;
    Ok(crate::guard::Identity {
        dev: e.dev,
        ino: e.ino,
        kind: e.kind,
    })
}

#[cfg(target_os = "macos")]
fn original_after_trash(
    stat: io::Result<crate::guard::Identity>,
) -> io::Result<Option<crate::guard::Identity>> {
    match stat {
        Ok(id) => Ok(Some(id)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        // Failure to inspect the original is not proof that it has gone. Leave any
        // Trash item alone and don't report a verified removal.
        Err(e) => Err(io::Error::new(
            e.kind(),
            format!(
                "could not verify whether the original moved; check its folder and the Trash: {e}"
            ),
        )),
    }
}

/// After the system reported `path` trashed while the path still exists: is the item in
/// the Trash a copy to undo? Only when the path still holds the very object asked to move
/// (same dev/ino as before) and the Trash item is another object. If something recreated
/// the path in between, the Trash item may be the real one: it is never deleted.
#[cfg(any(target_os = "macos", test))]
fn is_trash_copy(
    before: Option<crate::guard::Identity>,
    now: Option<crate::guard::Identity>,
    in_trash: Option<crate::guard::Identity>,
) -> bool {
    match (before, now, in_trash) {
        (Some(b), Some(n), Some(t)) => {
            b.ino != 0 && t.ino != 0 && b == n && (t.dev, t.ino) != (b.dev, b.ino)
        }
        _ => false,
    }
}

/// Non-mutating, advisory check of the source entry, not the Trash destination.
/// Do not recurse, test by creating a file, or infer rights from file write bits.
#[cfg(target_os = "macos")]
pub(crate) fn trash_preflight(path: &Path) -> io::Result<()> {
    source_preflight(path, false)
}

/// A recommendation must not count an entry if the filesystem could not verify access.
/// The actual Trash action, in contrast, may still let Foundation decide.
#[cfg(target_os = "macos")]
pub(crate) fn verified_source_access(path: &Path) -> io::Result<()> {
    source_preflight(path, true)
}

#[cfg(target_os = "macos")]
fn source_preflight(path: &Path, strict: bool) -> io::Result<()> {
    use std::ffi::CString;
    use std::os::macos::fs::MetadataExt;
    use std::os::unix::ffi::OsStrExt;
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "no enclosing folder for the item",
            )
        })?;
    let c = |p: &Path| {
        CString::new(p.as_os_str().as_bytes())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "path contains a NUL byte"))
    };
    let (file, folder) = (c(path)?, c(parent)?);
    // Follow the enclosing directory but never the leaf: deleting a symlink removes
    // the link, not its target. Inconclusive metadata is not a reason to refuse.
    let flags = std::fs::symlink_metadata(path).ok().map(|m| m.st_flags());
    let parent_flags = std::fs::metadata(parent).ok().map(|m| m.st_flags());
    if strict && (flags.is_none() || parent_flags.is_none()) {
        return Err(io::Error::other("could not inspect the source"));
    }
    if let Some(reason) = flag_obstruction(flags.unwrap_or(0), parent_flags.unwrap_or(0)) {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, reason));
    }
    let mut st: libc::statfs = unsafe { std::mem::zeroed() };
    let stat_ok = unsafe { libc::statfs(folder.as_ptr(), &mut st) } == 0;
    if strict && (!stat_ok || st.f_flags & libc::MNT_LOCAL as u32 == 0) {
        return Err(io::Error::other("could not verify a local volume"));
    }
    if stat_ok && st.f_flags & libc::MNT_RDONLY as u32 != 0
    {
        return Err(io::Error::new(
            io::ErrorKind::ReadOnlyFilesystem,
            "the containing volume is mounted read-only",
        ));
    }
    // Darwin <sys/unistd.h> _DELETE_OK. Unlike parent W_OK (which asks whether
    // entries may be ADDED), this checks the item's and parent's deletion ACLs,
    // sticky-directory semantics and path traversal using the caller's credentials.
    const DELETE_OK: libc::c_int = 1 << 12;
    let rc = unsafe {
        libc::faccessat(
            libc::AT_FDCWD,
            file.as_ptr(),
            DELETE_OK,
            libc::AT_EACCESS | libc::AT_SYMLINK_NOFOLLOW,
        )
    };
    if rc == 0 {
        return Ok(());
    }
    let err = io::Error::last_os_error();
    if strict { return Err(err); }
    delete_check_error(
        err,
        flags.unwrap_or(0),
        parent_flags.unwrap_or(0),
    )
}

#[cfg(target_os = "macos")]
fn delete_check_error(err: io::Error, flags: u32, parent_flags: u32) -> io::Result<()> {
    match err.raw_os_error() {
        // A filesystem may not implement extended access checks. Don't turn an
        // unavailable preflight into a denial; Foundation still makes the real decision.
        Some(libc::ENOTSUP | libc::EINVAL | libc::ENOSYS) => Ok(()),
        Some(libc::EPERM | libc::EACCES) => {
            // <sys/stat.h> SF_RESTRICTED is a fact about the entry, not proof
            // that SIP or Full Disk Access caused this particular denial.
            const RESTRICTED: u32 = 0x0008_0000;
            let detail = if flags & RESTRICTED != 0 {
                "; the item is marked system-restricted"
            } else if parent_flags & RESTRICTED != 0 {
                "; the enclosing folder is marked system-restricted"
            } else {
                ""
            };
            Err(io::Error::new(
                err.kind(),
                MacDiagnostic {
                    message: format!(
                        "macOS denied removal from the enclosing folder{detail}: {err}"
                    ),
                    errno: err.raw_os_error(),
                    attribution: if detail.is_empty() {
                        Attribution::Source
                    } else {
                        Attribution::NoHint
                    },
                },
            ))
        }
        _ => Err(err),
    }
}

#[cfg(target_os = "macos")]
fn flag_obstruction(item: u32, parent: u32) -> Option<&'static str> {
    const IMMUTABLE: u32 = libc::UF_IMMUTABLE | libc::SF_IMMUTABLE;
    const APPEND_ONLY: u32 = libc::UF_APPEND | libc::SF_APPEND;
    // Darwin <sys/stat.h> SF_NOUNLINK applies to removing the marked entry
    // itself, not to removing children when only their parent has that flag.
    const NOUNLINK: u32 = 0x0010_0000;
    if item & IMMUTABLE != 0 {
        Some("the item is locked (immutable flag)")
    } else if item & APPEND_ONLY != 0 {
        Some("the item is marked append-only")
    } else if item & NOUNLINK != 0 {
        Some("the item is marked non-removable (SF_NOUNLINK)")
    } else if parent & IMMUTABLE != 0 {
        Some("the enclosing folder is locked (immutable flag)")
    } else if parent & APPEND_ONLY != 0 {
        Some("the enclosing folder is marked append-only")
    } else {
        None
    }
}

#[cfg(windows)]
pub fn move_to_trash(path: &Path) -> io::Result<Option<PathBuf>> {
    win::trash(path).map(|()| None)
}

#[cfg(not(any(target_os = "macos", windows)))]
pub fn move_to_trash(_path: &Path) -> io::Result<Option<PathBuf>> {
    Err(io::Error::from(io::ErrorKind::Unsupported))
}

/// Add actionable context to permanent deletion exceptions without guessing whether
/// an ambiguous denial came from Full Disk Access, ACLs, or another macOS policy.
pub(crate) fn removal_error(_path: &Path, error: &io::Error) -> String {
    #[cfg(target_os = "macos")]
    if matches!(
        error.raw_os_error(),
        Some(libc::EPERM | libc::EACCES | libc::EROFS)
    ) {
        return match trash_preflight(_path) {
            Err(context) => format!("{context} ({error})"),
            Ok(()) if error.raw_os_error() == Some(libc::EROFS) => {
                format!("A folder or item is on a read-only volume ({error})")
            }
            Ok(()) => format!(
                "macOS did not allow removal. Check the item's lock and its parent folder's delete permissions; permission to read it is separate ({error})"
            ),
        };
    }
    error.to_string()
}

/// Inside a `.Trash` (home) or `.Trashes` (other volumes) folder.
fn in_trash(path: &Path) -> bool {
    path.ancestors().skip(1).any(|a| {
        a.file_name()
            .is_some_and(|n| n == ".Trash" || n == ".Trashes")
    })
}

pub(crate) fn is_restore_candidate(original: &Path, trashed: &Path) -> bool {
    crate::rules::is_clean_path(original)
        && crate::rules::is_clean_path(trashed)
        && in_trash(trashed)
        && std::fs::symlink_metadata(original)
            .is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
        && original.parent().is_some_and(Path::is_dir)
}

/// Moves `trashed` (an item in a Trash folder) back to `original`, only if nothing is
/// there now: an existing file is never replaced.
pub fn put_back(original: &Path, trashed: &Path) -> io::Result<()> {
    let refuse = |why: &str| {
        Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            why.to_string(),
        ))
    };
    if !crate::rules::is_clean_path(original) || !crate::rules::is_clean_path(trashed) {
        return refuse("not a plain absolute path");
    }
    if !in_trash(trashed) {
        return refuse("not in the Trash");
    }
    if std::fs::symlink_metadata(trashed).is_err() {
        return refuse("no longer in the Trash");
    }
    if std::fs::symlink_metadata(original).is_ok() {
        return refuse("something else is there now");
    }
    if !original.parent().is_some_and(|p| p.is_dir()) {
        return refuse("its folder is gone");
    }
    rename_new(trashed, original)
}

/// `put_back` of an item History recorded (`was`: its stamp in the Trash right after it
/// went there): refused when the Trash item now is another object or was changed, since
/// a name in the Trash says nothing about what it holds.
// ponytail: checked just before the rename; a swap in that instant is not caught
pub fn put_back_checked(
    original: &Path,
    trashed: &Path,
    was: &crate::guard::Stamp,
) -> io::Result<()> {
    if crate::guard::stamp(trashed).as_ref() != Some(was) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "not the item OpenCleaner moved to the Trash (replaced or changed)",
        ));
    }
    put_back(original, trashed)
}

/// A rename that fails when the target exists (no check-then-rename race).
#[cfg(target_os = "macos")]
fn rename_new(from: &Path, to: &Path) -> io::Result<()> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let c = |p: &Path| CString::new(p.as_os_str().as_bytes()).map_err(io::Error::other);
    let (from, to) = (c(from)?, c(to)?);
    if unsafe { libc::renamex_np(from.as_ptr(), to.as_ptr(), libc::RENAME_EXCL) } == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

// ponytail: checked just before in put_back; no Trash location is recorded off macOS anyway
#[cfg(not(target_os = "macos"))]
fn rename_new(from: &Path, to: &Path) -> io::Result<()> {
    std::fs::rename(from, to)
}

/// `-[NSFileManager trashItemAtURL:resultingItemURL:error:]` through the Objective-C
/// runtime (four messages; no binding crate needed).
#[cfg(target_os = "macos")]
mod mac {
    use std::ffi::{CString, c_char, c_void};
    use std::io;
    use std::os::unix::ffi::OsStrExt;
    use std::path::{Path, PathBuf};

    type Id = *mut c_void;
    type Sel = *mut c_void;

    #[link(name = "objc")]
    unsafe extern "C" {
        fn objc_getClass(name: *const c_char) -> Id;
        fn sel_registerName(name: *const c_char) -> Sel;
        fn objc_msgSend();
        fn objc_autoreleasePoolPush() -> *mut c_void;
        fn objc_autoreleasePoolPop(pool: *mut c_void);
    }

    #[link(name = "Foundation", kind = "framework")]
    unsafe extern "C" {
        static NSUnderlyingErrorKey: Id;
        static NSFilePathErrorKey: Id;
    }

    fn class(name: &str) -> Id {
        let c = CString::new(name).unwrap();
        unsafe { objc_getClass(c.as_ptr()) }
    }

    fn sel(name: &str) -> Sel {
        let c = CString::new(name).unwrap();
        unsafe { sel_registerName(c.as_ptr()) }
    }

    /// Copy the diagnostic while Foundation's autorelease pool is live. Only take
    /// the localized message and error codes, never dump userInfo (may include paths).
    unsafe fn foundation_error(error: Id, source_path: &Path) -> io::Error {
        unsafe {
            let send: unsafe extern "C" fn(Id, Sel) -> Id =
                std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
            let send_id: unsafe extern "C" fn(Id, Sel, Id) -> Id =
                std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
            let code: unsafe extern "C" fn(Id, Sel) -> isize =
                std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
            let is_kind: unsafe extern "C" fn(Id, Sel, Id) -> u8 =
                std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
            let utf8: unsafe extern "C" fn(Id, Sel) -> *const c_char =
                std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
            let text = |s| {
                let p = utf8(s, sel("UTF8String"));
                (!p.is_null()).then(|| std::ffi::CStr::from_ptr(p).to_string_lossy().into_owned())
            };
            let message = text(send(error, sel("localizedDescription")))
                .unwrap_or_else(|| "could not move to the Trash".into());
            let mut kind = io::ErrorKind::Other;
            let mut errno = None;
            let mut attribution = super::Attribution::Unknown;
            let mut codes = Vec::new();
            let mut current = error;
            // Some providers wrap POSIX errors more than once; impose a depth
            // bound and accept only actual NSError objects from userInfo.
            for _ in 0..4 {
                if current.is_null()
                    || is_kind(current, sel("isKindOfClass:"), class("NSError")) == 0
                {
                    break;
                }
                let domain = text(send(current, sel("domain"))).unwrap_or_else(|| "NSError".into());
                let n = code(current, sel("code"));
                codes.push(format!("{domain} {n}"));
                if domain == "NSPOSIXErrorDomain" {
                    errno = i32::try_from(n).ok();
                    attribution = super::Attribution::Unknown;
                    if let Some(number) = errno {
                        kind = io::Error::from_raw_os_error(number).kind();
                        // Only the POSIX error's own source path counts. Its Cocoa
                        // wrapper often names the requested item even for Trash failures.
                        let reported = send_id(
                            send(current, sel("userInfo")),
                            sel("objectForKey:"),
                            NSFilePathErrorKey,
                        );
                        if is_kind(reported, sel("isKindOfClass:"), class("NSString")) != 0
                            && let Some(p) = text(reported)
                        {
                            attribution = if Path::new(&p) == source_path {
                                super::Attribution::Source
                            } else {
                                super::Attribution::NoHint
                            };
                        }
                    }
                } else if domain == "NSCocoaErrorDomain" && kind == io::ErrorKind::Other {
                    // FoundationErrors.h: don't classify unrelated provider codes
                    // as permissions even when their numeric value is identical.
                    kind = match n {
                        4 | 260 => io::ErrorKind::NotFound,
                        257 | 513 => io::ErrorKind::PermissionDenied,
                        642 => io::ErrorKind::ReadOnlyFilesystem,
                        _ => io::ErrorKind::Other,
                    };
                }
                let inner = send_id(
                    send(current, sel("userInfo")),
                    sel("objectForKey:"),
                    NSUnderlyingErrorKey,
                );
                if inner == current {
                    break;
                }
                current = inner;
            }
            io::Error::new(
                kind,
                super::MacDiagnostic {
                    message: format!("{message} [{}]", codes.join("; caused by ")),
                    errno,
                    attribution,
                },
            )
        }
    }

    pub fn trash(path: &Path) -> io::Result<Option<PathBuf>> {
        let c_path = CString::new(path.as_os_str().as_bytes())
            .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
        unsafe {
            let pool = objc_autoreleasePoolPush();
            let send_ptr: unsafe extern "C" fn(Id, Sel, *const c_char) -> Id =
                std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
            let send_id: unsafe extern "C" fn(Id, Sel, Id) -> Id =
                std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
            let send: unsafe extern "C" fn(Id, Sel) -> Id =
                std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
            let send_trash: unsafe extern "C" fn(Id, Sel, Id, *mut Id, *mut Id) -> u8 =
                std::mem::transmute(objc_msgSend as unsafe extern "C" fn());

            let string = send_ptr(
                class("NSString"),
                sel("stringWithUTF8String:"),
                c_path.as_ptr(),
            );
            if string.is_null() {
                objc_autoreleasePoolPop(pool);
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "invalid UTF-8 file name",
                ));
            }
            let url = send_id(class("NSURL"), sel("fileURLWithPath:"), string);
            let manager = send(class("NSFileManager"), sel("defaultManager"));
            let mut error: Id = std::ptr::null_mut();
            let mut resulting: Id = std::ptr::null_mut();
            let ok = !url.is_null()
                && send_trash(
                    manager,
                    sel("trashItemAtURL:resultingItemURL:error:"),
                    url,
                    &mut resulting,
                    &mut error,
                ) != 0;
            let utf8: unsafe extern "C" fn(Id, Sel) -> *const c_char =
                std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
            let resulting_path = || {
                if resulting.is_null() {
                    return None;
                }
                let p = send(resulting, sel("path"));
                let text = if p.is_null() {
                    std::ptr::null()
                } else {
                    utf8(p, sel("UTF8String"))
                };
                (!text.is_null()).then(|| {
                    PathBuf::from(
                        std::ffi::CStr::from_ptr(text)
                            .to_string_lossy()
                            .into_owned(),
                    )
                })
            };
            // a copy left behind instead of a move is undone by the caller
            let result = if ok {
                Ok(resulting_path())
            } else if !error.is_null() {
                Err(foundation_error(error, path))
            } else {
                Err(io::Error::other("could not move to the Trash"))
            };
            objc_autoreleasePoolPop(pool);
            result
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        #[test]
        fn foundation_error_keeps_nested_codes_not_guesses_from_text() {
            // Exercise the real NSError/NSDictionary bridge with fabricated errors;
            // never invoke NSFileManager or operate on any user data.
            unsafe {
                let pool = objc_autoreleasePoolPush();
                let s: unsafe extern "C" fn(Id, Sel, *const c_char) -> Id =
                    std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
                let make: unsafe extern "C" fn(Id, Sel, Id, isize, Id) -> Id =
                    std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
                let pair: unsafe extern "C" fn(Id, Sel, Id, Id) -> Id =
                    std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
                let string = |p: &std::ffi::CStr| {
                    s(class("NSString"), sel("stringWithUTF8String:"), p.as_ptr())
                };
                let error = |d, n, info| {
                    make(
                        class("NSError"),
                        sel("errorWithDomain:code:userInfo:"),
                        d,
                        n,
                        info,
                    )
                };
                let posix = error(
                    string(c"NSPOSIXErrorDomain"),
                    libc::EROFS as isize,
                    std::ptr::null_mut(),
                );
                let info = pair(
                    class("NSDictionary"),
                    sel("dictionaryWithObject:forKey:"),
                    posix,
                    NSUnderlyingErrorKey,
                );
                let wrapper = error(string(c"NSCocoaErrorDomain"), 513, info);
                let source = Path::new("/synthetic/selected");
                let actual = foundation_error(wrapper, source);
                let unknown = foundation_error(
                    error(string(c"FixtureOnlyProvider"), 513, std::ptr::null_mut()),
                    source,
                );
                let with_path = |path| {
                    let info = pair(
                        class("NSDictionary"),
                        sel("dictionaryWithObject:forKey:"),
                        string(path),
                        NSFilePathErrorKey,
                    );
                    let posix = error(string(c"NSPOSIXErrorDomain"), libc::EPERM as isize, info);
                    let outer = pair(
                        class("NSDictionary"),
                        sel("dictionaryWithObject:forKey:"),
                        posix,
                        NSUnderlyingErrorKey,
                    );
                    foundation_error(error(string(c"NSCocoaErrorDomain"), 513, outer), source)
                };
                let matching = with_path(c"/synthetic/selected");
                let other = with_path(c"/synthetic/.Trash/destination");
                objc_autoreleasePoolPop(pool);
                use super::super::{Attribution, native_cause};
                assert_eq!(
                    native_cause(&actual),
                    (Some(libc::EROFS), Attribution::Unknown)
                );
                assert_eq!(native_cause(&unknown), (None, Attribution::Unknown));
                assert_eq!(
                    native_cause(&matching),
                    (Some(libc::EPERM), Attribution::Source)
                );
                assert_eq!(
                    native_cause(&other),
                    (Some(libc::EPERM), Attribution::NoHint)
                );
                assert_eq!(actual.kind(), io::ErrorKind::ReadOnlyFilesystem);
                assert!(actual.to_string().contains("NSCocoaErrorDomain 513"));
                assert!(
                    actual
                        .to_string()
                        .contains(&format!("NSPOSIXErrorDomain {}", libc::EROFS))
                );
                assert_eq!(unknown.kind(), io::ErrorKind::Other);
                assert!(unknown.to_string().contains("FixtureOnlyProvider 513"));
            }
        }
    }
}

/// Removes a copy the system left in a Trash folder, and nothing else: the path must be
/// inside a `.Trash` (home) or `.Trashes` (other volumes) folder.
#[cfg(target_os = "macos")]
fn remove_trash_copy(copy: &Path) {
    if !in_trash(copy) {
        return;
    }
    let _ = match std::fs::symlink_metadata(copy) {
        Ok(m) if m.is_dir() => std::fs::remove_dir_all(copy),
        Ok(_) => std::fs::remove_file(copy),
        Err(_) => Ok(()),
    };
}

#[cfg(test)]
mod tests {
    use super::is_trash_copy;
    use crate::fs::Kind;
    use crate::guard::Identity;

    #[test]
    fn only_a_sure_copy_in_the_trash_is_undone() {
        let id = |ino| {
            Some(Identity {
                dev: 1,
                ino,
                kind: Kind::File,
            })
        };
        // the original never moved, the Trash holds another object: a copy
        assert!(is_trash_copy(id(5), id(5), id(9)));
        // something recreated the path: the Trash item may be the real one
        assert!(!is_trash_copy(id(5), id(7), id(5)));
        assert!(!is_trash_copy(id(5), id(7), id(9)));
        // the Trash item is the very object, or unknown: never deleted
        assert!(!is_trash_copy(id(5), id(5), id(5)));
        assert!(!is_trash_copy(id(5), id(5), None));
        assert!(!is_trash_copy(None, id(5), id(9)));
        assert!(!is_trash_copy(id(0), id(0), id(9)));
        assert!(!is_trash_copy(id(5), id(5), id(0)));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn permission_hints_require_source_denial_and_a_known_scope() {
        use super::{PermissionArea, delete_check_error, permission_area, permission_hint};
        use std::{fs, io};
        struct Fixture(std::path::PathBuf);
        impl Drop for Fixture {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }
        let fixture = Fixture(
            std::env::temp_dir().join(format!(
                "oc-permission-fixture-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            )),
        );
        let home = fixture.0.join("home");
        let apps = fixture.0.join("Applications");
        let error = |errno, flags| {
            delete_check_error(io::Error::from_raw_os_error(errno), flags, 0).unwrap_err()
        };
        let eperm = error(libc::EPERM, 0);
        for (folder, expected) in [
            ("Desktop", Some(PermissionArea::FilesAndFolders)),
            ("Documents", Some(PermissionArea::FilesAndFolders)),
            ("Downloads", Some(PermissionArea::FilesAndFolders)),
            ("Library/Mail", Some(PermissionArea::FullDiskAccess)),
            ("Library/Messages", Some(PermissionArea::FullDiskAccess)),
            ("Library/Safari", Some(PermissionArea::FullDiskAccess)),
            ("Desktopish", None),
            ("Library/Mailbox", None),
            ("Library/Caches", None),
            ("Documents/Sub.app", None),
            ("Desktop/Example.photoslibrary", None),
            ("Documents/.Trash", None),
        ] {
            let folder = home.join(folder);
            fs::create_dir_all(&folder).unwrap();
            let file = folder.join("fixture");
            fs::write(&file, b"fixture only").unwrap();
            let hint = permission_hint(&file, &home, &eperm);
            assert_eq!(
                hint.as_ref().map(|h| h.area),
                expected,
                "{}",
                file.display()
            );
            if let Some(h) = hint {
                assert_eq!(h.path, file);
                assert!(
                    !serde_json::to_value(h).unwrap()["area"]
                        .as_str()
                        .unwrap()
                        .contains(' ')
                );
            }
            for err in [
                error(libc::EACCES, 0),
                error(libc::EPERM, 0x0008_0000),
                io::Error::from_raw_os_error(libc::EROFS),
                io::Error::new(io::ErrorKind::PermissionDenied, "EPERM denied by macOS"),
                io::Error::from_raw_os_error(libc::EPERM), // no source attribution; writable fixture
            ] {
                assert!(permission_hint(&file, &home, &err).is_none());
            }
            assert_eq!(fs::read(&file).unwrap(), b"fixture only");
        }
        assert_eq!(permission_area(&home.join("Documents"), &home, &apps), None);
        assert_eq!(
            permission_area(&home.join("Documents/../elsewhere"), &home, &apps),
            None
        );
        assert_eq!(
            permission_area(
                std::path::Path::new("/System/Applications/Finder.app"),
                &home,
                &apps
            ),
            None
        );
        assert_eq!(
            permission_area(&fixture.0.join("other/Downloads/x"), &home, &apps),
            None
        );
        let bundle = apps.join("Fixture.app");
        fs::create_dir_all(bundle.join("Contents")).unwrap();
        assert_eq!(permission_area(&bundle, &home, &apps), None);
        let write_bundle = |id: &str| {
            let mut dict = plist::Dictionary::new();
            dict.insert(
                "CFBundlePackageType".into(),
                plist::Value::String("APPL".into()),
            );
            dict.insert("CFBundleIdentifier".into(), plist::Value::String(id.into()));
            plist::Value::Dictionary(dict)
                .to_file_xml(bundle.join("Contents/Info.plist"))
                .unwrap();
        };
        write_bundle("com.apple.fake");
        assert_eq!(permission_area(&bundle, &home, &apps), None);
        write_bundle("test.fixture.app");
        assert_eq!(
            permission_area(&bundle, &home, &apps),
            Some(PermissionArea::AppManagement)
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn preflight_does_not_move_and_checks_links_not_their_targets() {
        use std::fs::{self, OpenOptions};
        use std::os::unix::fs::{OpenOptionsExt, symlink};
        let dir = std::env::temp_dir().join(format!(
            "oc-trash-fixture-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&dir).unwrap();
        let file = dir.join("read-only-file");
        // Read-only FILE permissions at creation, with an ordinary writable parent.
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o444)
            .open(&file)
            .unwrap();
        let missing = dir.join("missing");
        let link = dir.join("dangling-link");
        symlink(&missing, &link).unwrap();
        super::trash_preflight(&file).unwrap();
        super::trash_preflight(&link).unwrap();
        assert_eq!(
            super::trash_preflight(&missing).unwrap_err().raw_os_error(),
            Some(libc::ENOENT)
        );
        assert!(file.is_file());
        assert_eq!(fs::read_link(link).unwrap(), missing);
        fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn preflight_separates_flags_unavailable_checks_and_actual_denials() {
        use super::{delete_check_error, flag_obstruction, original_after_trash};
        use std::io::{Error, ErrorKind};
        assert_eq!(
            flag_obstruction(libc::UF_IMMUTABLE, 0),
            Some("the item is locked (immutable flag)")
        );
        assert_eq!(
            flag_obstruction(0, libc::SF_APPEND),
            Some("the enclosing folder is marked append-only")
        );
        assert!(flag_obstruction(0x0010_0000, 0).is_some()); // SF_NOUNLINK on entry
        assert!(flag_obstruction(0, 0x0010_0000).is_none()); // only on parent
        assert!(delete_check_error(Error::from_raw_os_error(libc::ENOTSUP), 0, 0).is_ok());
        let denied = delete_check_error(Error::from_raw_os_error(libc::EACCES), 0, 0).unwrap_err();
        assert_eq!(denied.kind(), ErrorKind::PermissionDenied);
        assert!(
            denied
                .to_string()
                .contains(&format!("os error {}", libc::EACCES))
        );
        let flagged =
            delete_check_error(Error::from_raw_os_error(libc::EPERM), 0, 0x0008_0000).unwrap_err();
        assert!(
            flagged
                .to_string()
                .contains("enclosing folder is marked system-restricted")
        );
        assert!(
            original_after_trash(Err(Error::from_raw_os_error(libc::ENOENT)))
                .unwrap()
                .is_none()
        );
        for errno in [libc::EACCES, libc::EIO] {
            let unverified =
                original_after_trash(Err(Error::from_raw_os_error(errno))).unwrap_err();
            assert!(unverified.to_string().contains("could not verify"));
            assert!(
                unverified
                    .to_string()
                    .contains(&format!("os error {errno}"))
            );
        }
    }
}

#[cfg(windows)]
mod win {
    use std::io;
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;
    use windows_sys::Win32::Foundation::ERROR_SUCCESS;
    use windows_sys::Win32::Storage::FileSystem::{
        GetDriveTypeW, GetVolumeNameForVolumeMountPointW, GetVolumePathNameW,
    };
    use windows_sys::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD, RegGetValueW,
    };
    use windows_sys::Win32::UI::Shell::{
        FO_DELETE, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT,
        FOF_WANTNUKEWARNING, SHFILEOPSTRUCTW, SHFileOperationW, SHQUERYRBINFO, SHQueryRecycleBinW,
    };

    /// GetDriveTypeW: a hard disk (not removable, network, CD or RAM disk).
    const DRIVE_FIXED: u32 = 3;

    fn wide(s: &std::ffi::OsStr) -> Vec<u16> {
        s.encode_wide().chain([0]).collect()
    }

    fn dword(root: HKEY, key: &str, name: &str) -> Option<u32> {
        let (key, name) = (wide(key.as_ref()), wide(name.as_ref()));
        let (mut v, mut len) = (0u32, 4u32);
        let rc = unsafe {
            RegGetValueW(
                root,
                key.as_ptr(),
                name.as_ptr(),
                RRF_RT_REG_DWORD,
                std::ptr::null_mut(),
                (&mut v as *mut u32).cast(),
                &mut len,
            )
        };
        (rc == ERROR_SUCCESS).then_some(v)
    }

    /// Will the shell really recycle `path`? Asked with no UI, it deletes for good what the
    /// Recycle Bin cannot take (removable or network drive, bin turned off, item larger
    /// than the bin) and still reports success, so those cases are refused up front.
    // Unverified on a real Windows machine (compile-checked only): the registry layout
    // (BitBucket\Volume\{GUID}: NukeOnDelete, MaxCapacity in MB) is the documented
    // Explorer one; when MaxCapacity is absent (the default size) the size is not checked.
    fn recyclable(path: &Path) -> io::Result<()> {
        let refuse = |why: &str| -> io::Result<()> {
            Err(io::Error::other(format!(
                "cannot go to the Recycle Bin ({why})"
            )))
        };
        let p = wide(path.as_os_str());
        let mut root = [0u16; 1024];
        if unsafe { GetVolumePathNameW(p.as_ptr(), root.as_mut_ptr(), root.len() as u32) } == 0 {
            return refuse("unknown drive");
        }
        if unsafe { GetDriveTypeW(root.as_ptr()) } != DRIVE_FIXED {
            return refuse("not a fixed drive");
        }
        let mut info: SHQUERYRBINFO = unsafe { std::mem::zeroed() };
        info.cbSize = std::mem::size_of::<SHQUERYRBINFO>() as u32;
        if unsafe { SHQueryRecycleBinW(root.as_ptr(), &mut info) } != 0 {
            return refuse("this drive has none");
        }
        const POLICY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Policies\\Explorer";
        if [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE]
            .iter()
            .any(|&h| dword(h, POLICY, "NoRecycleFiles") == Some(1))
        {
            return refuse("turned off by policy");
        }
        let mut volume = [0u16; 64];
        if unsafe {
            GetVolumeNameForVolumeMountPointW(
                root.as_ptr(),
                volume.as_mut_ptr(),
                volume.len() as u32,
            )
        } == 0
        {
            return Ok(()); // no volume GUID: the shell's own defaults apply
        }
        let end = volume.iter().position(|&c| c == 0).unwrap_or(volume.len());
        let volume = String::from_utf16_lossy(&volume[..end]); // \\?\Volume{GUID}\
        let Some(guid) = volume
            .find('{')
            .and_then(|a| volume[a..].find('}').map(|b| &volume[a..=a + b]))
        else {
            return Ok(());
        };
        let key = format!(
            "Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\BitBucket\\Volume\\{guid}"
        );
        if dword(HKEY_CURRENT_USER, &key, "NukeOnDelete") == Some(1) {
            return refuse("turned off for this drive");
        }
        if let Some(mb) = dword(HKEY_CURRENT_USER, &key, "MaxCapacity") {
            let opts = crate::size::Options::default();
            let bytes = crate::size::measure(path, &opts).map_or(u64::MAX, |r| r.bytes);
            if bytes > u64::from(mb) << 20 {
                return refuse("larger than the Recycle Bin");
            }
        }
        Ok(())
    }

    pub fn trash(path: &Path) -> io::Result<()> {
        recyclable(path)?;
        // double-NUL-terminated list of one path
        let mut from: Vec<u16> = path.as_os_str().encode_wide().collect();
        from.extend([0, 0]);
        let mut op: SHFILEOPSTRUCTW = unsafe { std::mem::zeroed() };
        op.wFunc = FO_DELETE;
        op.pFrom = from.as_ptr();
        // FOF_WANTNUKEWARNING: should the bin still refuse it, ask before deleting for good
        // instead of doing it silently (it partly overrides FOF_NOCONFIRMATION). Unverified.
        op.fFlags =
            (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_NOERRORUI | FOF_SILENT | FOF_WANTNUKEWARNING)
                as u16;
        let rc = unsafe { SHFileOperationW(&mut op) };
        if rc != 0 || op.fAnyOperationsAborted != 0 {
            return Err(io::Error::other(format!(
                "could not move to the Recycle Bin (error {rc})"
            )));
        }
        Ok(())
    }
}

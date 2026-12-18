//! Space Lens review refuses changed items without moving anything to the Trash.
mod common;

use common::{TempDir, write};
use oc_engine::{context::Context, guard, space};
use std::{collections::HashMap, sync::atomic::AtomicBool};

#[test]
fn selection_is_checked_against_the_scanned_object() {
    let t = TempDir::new();
    let root = t.path();
    // TempDir canonicalizes /var and /tmp to /private on macOS. Use their normal
    // spelling: the Space Lens intentionally disables selecting under /private.
    #[cfg(target_os = "macos")]
    let root = root
        .strip_prefix("/private")
        .map(|p| std::path::Path::new("/").join(p).join("home"))
        .unwrap_or_else(|_| root.join("home"));
    #[cfg(not(target_os = "macos"))]
    let root = root.join("home");
    let home = root;
    let selected = home.join("selected.bin");
    write(&selected, 12);
    let ctx = Context {
        home: home.clone(),
        vars: HashMap::new(),
        data_dir: t.path().join("data"),
    };
    let listing = space::list(&home, None, &AtomicBool::new(false), &mut |_| {}).unwrap();
    let item = listing.entries.iter().find(|i| i.path == selected).unwrap();
    assert!(item.selectable);
    let token = item.trash_token.as_deref().unwrap();
    assert!(guard::check_trash_path_checked(&selected, token, &ctx).is_ok());

    // A file edited in place is refused even when its inode stays the same.
    std::fs::OpenOptions::new()
        .write(true)
        .open(&selected)
        .unwrap()
        .set_len(32)
        .unwrap();
    assert!(guard::check_trash_path_checked(&selected, token, &ctx).is_err());

    // Keep the old inode occupied while introducing a replacement of the original length.
    let original = home.join("original.bin");
    std::fs::rename(&selected, &original).unwrap();
    write(&selected, 12);
    assert!(guard::check_trash_path_checked(&selected, token, &ctx).is_err());
    assert!(original.is_file() && selected.is_file());
}

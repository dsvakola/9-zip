//! Explorer integration for the installer (NSIS) version of 9-zip.
//!
//! The installer runs `9-zip.exe --register-shell --all-users` after
//! installing and `9-zip.exe --unregister-shell --all-users` before
//! uninstalling, so nothing is left behind. The Store (MSIX) version declares its menu in the package instead
//! and never calls these.

use crate::error::AppError;
use std::env;
use windows::Win32::UI::Shell::{SHCNE_ASSOCCHANGED, SHCNF_FLUSH, SHCNF_IDLIST, SHChangeNotify};
use winreg::RegKey;
use winreg::enums::*;

const MENU_PARENTS: [&str; 3] = ["*", "Directory", "Directory\\Background"];
const PROG_ID: &str = "9zip.Archive";
/// ProgID offered in "Open with" for the other archive types. 9-zip never
/// takes them over; the user chooses.
const OTHER_PROG_ID: &str = "9zip.OtherArchive";

/// Archive types offered in Explorer's "Open with" list (the same list as
/// 7-Zip's own, plus the types only 9-zip adds). Kept equal to the MSIX
/// manifest and the Windows 11 menu (checked by a test).
pub const OPEN_WITH_EXTENSIONS: [&str; 50] = [
    "001", "7z", "apfs", "arj", "br", "bz2", "bzip2", "cab", "cpio", "cramfs", "deb", "dmg", "esd",
    "fat", "gz", "gzip", "hfs", "iso", "lha", "lz4", "lzh", "lzma", "msi", "ntfs", "qcow2", "rar",
    "rpm", "squashfs", "swm", "tar", "taz", "tbz", "tbz2", "tgz", "tpz", "txz", "tzst", "udf",
    "vdi", "vhd", "vhdx", "vmdk", "wim", "xar", "xz", "z", "zip", "zipx", "zst", "apm",
];

/// Types whose 9-zip menu has Open, Extract and Test: the "Open with" list
/// plus .9z.
const ARCHIVE_MENU_EXTENSIONS: [&str; 51] = {
    let mut all = ["9z"; 51];
    let mut i = 0;
    while i < OPEN_WITH_EXTENSIONS.len() {
        all[i + 1] = OPEN_WITH_EXTENSIONS[i];
        i += 1;
    }
    all
};

/// Tells Explorer to reload file icons and menus.
fn notify_explorer() {
    unsafe { SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST | SHCNF_FLUSH, None, None) };
}

/// Where the menu is written.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Scope {
    /// This user only (HKCU): the portable program's "Add to Explorer menu".
    CurrentUser,
    /// Every user of the PC (HKLM): the per-machine installer, which runs
    /// as administrator. Writing to HKCU there would give the menu only to
    /// the account that approved the UAC prompt.
    AllUsers,
}

fn open_classes(root: winreg::HKEY) -> std::io::Result<RegKey> {
    RegKey::predef(root).open_subkey_with_flags("Software\\Classes", KEY_ALL_ACCESS)
}

/// Removes everything `register_shell_context_menu` wrote, including the
/// entries of builds released under the old name "9z". `AllUsers` removes
/// both the all-users and this user's entries.
pub fn unregister_shell_context_menu(scope: Scope) -> Result<(), AppError> {
    let classes = open_classes(HKEY_CURRENT_USER)
        .map_err(|e| AppError::new(format!("Cannot open HKCU\\Software\\Classes: {}", e)))?;
    unregister_classes(&classes);
    let machine_left = match open_classes(HKEY_LOCAL_MACHINE) {
        Ok(machine) => {
            unregister_classes(&machine);
            false
        }
        // Without administrator rights the installer's entries stay.
        Err(_) => RegKey::predef(HKEY_LOCAL_MACHINE)
            .open_subkey("Software\\Classes\\Directory\\shell\\9-zip")
            .is_ok(),
    };
    if let Ok(progids) = RegKey::predef(HKEY_CURRENT_USER).open_subkey_with_flags(
        "Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\FileExts\\.9z\\OpenWithProgids",
        KEY_ALL_ACCESS,
    ) {
        for old in ["9z_auto_file", "9z_Archive", PROG_ID] {
            let _ = progids.delete_value(old);
        }
    }
    notify_explorer();
    if machine_left && scope == Scope::CurrentUser {
        return Err(AppError::new(
            "The 9-zip installer added this menu for all users of the PC. It is removed when 9-zip is uninstalled.".to_string(),
        ));
    }
    Ok(())
}

/// Deletes a key only when nothing is left in it (no values, no subkeys),
/// so other programs' entries are never touched.
fn delete_if_empty(classes: &RegKey, path: &str) {
    if let Ok(key) = classes.open_subkey(path)
        && let Ok(info) = key.query_info()
        && info.values == 0
        && info.sub_keys == 0
    {
        drop(key);
        let _ = classes.delete_subkey(path);
    }
}

/// Removes 9-zip's entries from a Classes key (HKCU\Software\Classes, or a
/// test key).
fn unregister_classes(classes: &RegKey) {
    for parent in MENU_PARENTS {
        let _ = classes.delete_subkey_all(format!("{}\\shell\\9-zip", parent));
        let _ = classes.delete_subkey_all(format!("{}\\shell\\9z", parent));
    }
    for ext in ARCHIVE_MENU_EXTENSIONS {
        let base = format!("SystemFileAssociations\\.{ext}");
        let _ = classes.delete_subkey_all(format!("{base}\\shell\\9-zip"));
        delete_if_empty(classes, &format!("{base}\\shell"));
        delete_if_empty(classes, &base);
    }
    delete_if_empty(classes, "SystemFileAssociations");
    // Only release .9z if it still points at 9-zip.
    if let Ok(ext) = classes.open_subkey(".9z") {
        let owner: String = ext.get_value("").unwrap_or_default();
        if owner == PROG_ID || owner == "9z_Archive" {
            let _ = classes.delete_subkey_all(".9z");
        }
    }
    let _ = classes.delete_subkey_all(PROG_ID);
    let _ = classes.delete_subkey_all(OTHER_PROG_ID);
    for ext in OPEN_WITH_EXTENSIONS {
        if let Ok(list) =
            classes.open_subkey_with_flags(format!(".{ext}\\OpenWithProgids"), KEY_ALL_ACCESS)
        {
            let _ = list.delete_value(OTHER_PROG_ID);
            drop(list);
            delete_if_empty(classes, &format!(".{ext}\\OpenWithProgids"));
            delete_if_empty(classes, &format!(".{ext}"));
        }
    }
    let _ = classes.delete_subkey_all("9z_Archive");
    // Left by "Open with" choices of early test builds (nine_z.exe).
    let _ = classes.delete_subkey_all("Applications\\nine_z.exe");
    let _ = classes.delete_subkey_all("9z_auto_file");
}

pub fn register_shell_context_menu(scope: Scope) -> Result<(), AppError> {
    let current_exe = env::current_exe()
        .map_err(|e| AppError::new(format!("Cannot determine exe path: {}", e)))?;
    let exe = current_exe.to_string_lossy();
    let machine = match scope {
        Scope::AllUsers => open_classes(HKEY_LOCAL_MACHINE).ok(),
        Scope::CurrentUser => None,
    };
    let user = open_classes(HKEY_CURRENT_USER)
        .map_err(|e| AppError::new(format!("Cannot open HKCU\\Software\\Classes: {}", e)))?;
    match machine {
        Some(machine) => {
            register_classes(&machine, &exe)?;
            // Entries of older versions in this user's own settings would
            // hide the all-users menu (HKCU wins), so they go.
            unregister_classes(&user);
        }
        // Not administrator (or the portable program): this user only.
        None => register_classes(&user, &exe)?,
    }
    notify_explorer();
    Ok(())
}

/// Writes 9-zip's menu and "Open with" entries into a Classes key.
fn register_classes(classes: &RegKey, exe_path_str: &str) -> Result<(), AppError> {
    let quoted_exe = format!("\"{}\"", exe_path_str);
    let icon_str = format!("\"{}\",0", exe_path_str);

    // 1. Every file: Add and Checksum. Open, Extract and Test are only for
    //    archive types (step 2), so they never show on ordinary files or on
    //    shortcuts: for a shortcut Explorer shows the menu of its target.
    register_menu_for_key(classes, "*", &quoted_exe, &icon_str, MenuKind::AnyFile)?;

    // 2. Archive types: the full menu. A verb of the same name here replaces
    //    the one of "*", so archives show one 9-zip menu.
    for ext in ARCHIVE_MENU_EXTENSIONS {
        register_menu_for_key(
            classes,
            &format!("SystemFileAssociations\\.{ext}"),
            &quoted_exe,
            &icon_str,
            MenuKind::Archive,
        )?;
    }

    // 3. Folders.
    register_menu_for_key(
        classes,
        "Directory",
        &quoted_exe,
        &icon_str,
        MenuKind::Folder,
    )?;

    // 4. The empty part of a folder window: the folder itself ("%V"; "%1" is
    //    not defined there).
    register_menu_for_key(
        classes,
        "Directory\\Background",
        &quoted_exe,
        &icon_str,
        MenuKind::FolderBackground,
    )?;

    // 4. File Associations for .9z
    register_file_association(
        classes,
        ".9z",
        PROG_ID,
        "9-zip Archive",
        &quoted_exe,
        &icon_str,
    )?;

    // 5. "Open with 9-zip" for every other archive type, without taking
    //    any of them over (the user's default program stays as it is).
    let (other, _) = classes.create_subkey(OTHER_PROG_ID)?;
    other.set_value("", &"Archive (9-zip)")?;
    other
        .create_subkey("DefaultIcon")?
        .0
        .set_value("", &icon_str)?;
    other
        .create_subkey("shell\\open\\command")?
        .0
        .set_value("", &format!("{} open \"%1\"", quoted_exe))?;
    for ext in OPEN_WITH_EXTENSIONS {
        let (list, _) = classes.create_subkey(format!(".{ext}\\OpenWithProgids"))?;
        list.set_value(OTHER_PROG_ID, &"")?;
    }
    Ok(())
}

/// Which items a 9-zip menu has.
#[derive(Clone, Copy, PartialEq, Eq)]
enum MenuKind {
    AnyFile,
    Archive,
    Folder,
    FolderBackground,
}

/// The items of a menu: (key name, label, action).
fn menu_items(kind: MenuKind) -> Vec<(&'static str, &'static str, &'static str)> {
    let mut items = Vec::new();
    if kind == MenuKind::Archive {
        items.extend([
            ("01_open", "Open archive", "open"),
            ("02_extract", "Extract files...", "extract"),
            ("03_extract_here", "Extract Here", "extract_here"),
            ("04_extract_to", "Extract to folder", "extract_to"),
            ("05_test", "Test archive", "test"),
        ]);
    }
    items.extend([
        ("06_add", "Add to archive...", "add"),
        (
            "07_quick_9z",
            "Add to .9z archive (self-healing)",
            "quick_9z",
        ),
        ("08_quick_zip", "Add to .zip", "quick_zip"),
        ("09_quick_7z", "Add to .7z", "quick_7z"),
    ]);
    if matches!(kind, MenuKind::AnyFile | MenuKind::Archive) {
        items.push(("10_hash", "CRC SHA Checksum", "hash"));
    }
    items
}

fn register_menu_for_key(
    classes: &RegKey,
    parent_sub: &str,
    quoted_exe: &str,
    icon_str: &str,
    kind: MenuKind,
) -> Result<(), AppError> {
    // Remove the menu left by builds released under the old name "9z".
    let _ = classes.delete_subkey_all(format!("{}\\shell\\9z", parent_sub));
    // Start clean, so no item of an older layout stays behind.
    let _ = classes.delete_subkey_all(format!("{}\\shell\\9-zip", parent_sub));

    let (key_9z, _) = classes
        .create_subkey(format!("{}\\shell\\9-zip", parent_sub))
        .map_err(|e| AppError::new(format!("Registry create failed: {}", e)))?;

    key_9z.set_value("MUIVerb", &"9-zip")?;
    key_9z.set_value("Icon", &icon_str)?;
    key_9z.set_value("SubCommands", &"")?;

    let (shell_sub, _) = key_9z.create_subkey("shell")?;
    let target = if kind == MenuKind::FolderBackground {
        "%V"
    } else {
        "%1"
    };
    for (name, label, action) in menu_items(kind) {
        add_sub_item(
            &shell_sub,
            name,
            label,
            &format!("{quoted_exe} {action} \"{target}\""),
        )?;
    }
    Ok(())
}

fn add_sub_item(
    shell_key: &RegKey,
    name: &str,
    label: &str,
    command_str: &str,
) -> Result<(), AppError> {
    let (item_key, _) = shell_key.create_subkey(name)?;
    item_key.set_value("MUIVerb", &label)?;
    let (cmd_key, _) = item_key.create_subkey("command")?;
    cmd_key.set_value("", &command_str)?;
    Ok(())
}

fn register_file_association(
    classes: &RegKey,
    ext: &str,
    prog_id: &str,
    description: &str,
    quoted_exe: &str,
    icon_str: &str,
) -> Result<(), AppError> {
    let (ext_key, _) = classes.create_subkey(ext)?;
    ext_key.set_value("", &prog_id)?;

    let (prog_key, _) = classes.create_subkey(prog_id)?;
    prog_key.set_value("", &description)?;

    let (icon_key, _) = prog_key.create_subkey("DefaultIcon")?;
    icon_key.set_value("", &icon_str)?;

    let (shell_key, _) = prog_key.create_subkey("shell\\open\\command")?;
    shell_key.set_value("", &format!("{} \"%1\"", quoted_exe))?;

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Registers into a throwaway key (never the real Explorer settings) and
    /// checks that other programs' entries survive register + unregister.
    #[test]
    fn open_with_never_takes_over_and_unregister_cleans_up() {
        let hkcu = RegKey::predef(HKEY_CURRENT_USER);
        let root_path = format!("Software\\9-zip-test-{}", std::process::id());
        let (classes, _) = hkcu
            .create_subkey(format!("{root_path}\\Classes"))
            .expect("test key");
        // Another program owns .rar.
        let (rar, _) = classes.create_subkey(".rar").expect("rar");
        rar.set_value("", &"OtherRar.Archive").expect("set");
        classes
            .create_subkey(".rar\\OpenWithProgids")
            .expect("progids")
            .0
            .set_value("OtherRar.Archive", &"")
            .expect("set");

        register_classes(&classes, r"C:\Program Files\9-zip\9-zip.exe").expect("register");
        let owner: String = classes.open_subkey(".rar").unwrap().get_value("").unwrap();
        assert_eq!(
            owner, "OtherRar.Archive",
            "the default program was taken over"
        );
        for ext in ["rar", "iso", "msi", "7z", "001"] {
            let list = classes
                .open_subkey(format!(".{ext}\\OpenWithProgids"))
                .expect(ext);
            assert!(
                list.get_raw_value(OTHER_PROG_ID).is_ok(),
                ".{ext} not offered"
            );
        }
        let cmd: String = classes
            .open_subkey(format!("{OTHER_PROG_ID}\\shell\\open\\command"))
            .unwrap()
            .get_value("")
            .unwrap();
        assert_eq!(cmd, r#""C:\Program Files\9-zip\9-zip.exe" open "%1""#);
        let nine: String = classes.open_subkey(".9z").unwrap().get_value("").unwrap();
        assert_eq!(nine, PROG_ID);
        // Open/Extract/Test only for archive types, never for every file
        // (shortcuts show the menu of "*" for their target).
        assert!(
            classes
                .open_subkey("*\\shell\\9-zip\\shell\\01_open")
                .is_err()
        );
        assert!(
            classes
                .open_subkey("*\\shell\\9-zip\\shell\\09_quick_7z")
                .is_ok()
        );
        for ext in ["9z", "zip", "rar", "iso"] {
            assert!(
                classes
                    .open_subkey(format!(
                        "SystemFileAssociations\\.{ext}\\shell\\9-zip\\shell\\01_open"
                    ))
                    .is_ok(),
                ".{ext} has no Open archive"
            );
        }
        let background: String = classes
            .open_subkey("Directory\\Background\\shell\\9-zip\\shell\\06_add\\command")
            .unwrap()
            .get_value("")
            .unwrap();
        assert_eq!(background, r#""C:\Program Files\9-zip\9-zip.exe" add "%V""#);
        let folder: String = classes
            .open_subkey("Directory\\shell\\9-zip\\shell\\08_quick_zip\\command")
            .unwrap()
            .get_value("")
            .unwrap();
        assert_eq!(
            folder,
            r#""C:\Program Files\9-zip\9-zip.exe" quick_zip "%1""#
        );

        unregister_classes(&classes);
        let owner: String = classes.open_subkey(".rar").unwrap().get_value("").unwrap();
        assert_eq!(owner, "OtherRar.Archive");
        let list = classes.open_subkey(".rar\\OpenWithProgids").unwrap();
        assert!(
            list.get_raw_value("OtherRar.Archive").is_ok(),
            "another program's entry was removed"
        );
        assert!(list.get_raw_value(OTHER_PROG_ID).is_err());
        assert!(
            classes.open_subkey(".iso").is_err(),
            "an empty key was left behind"
        );
        assert!(classes.open_subkey(OTHER_PROG_ID).is_err());
        assert!(classes.open_subkey(".9z").is_err());
        assert!(classes.open_subkey("*\\shell\\9-zip").is_err());
        assert!(
            classes.open_subkey("SystemFileAssociations").is_err(),
            "archive menus were left behind"
        );
        drop((rar, list, classes));
        hkcu.delete_subkey_all(&root_path).expect("remove test key");
    }

    /// The installer menu, the Store manifest and the Windows 11 menu must
    /// offer the same archive types.
    #[test]
    fn every_package_lists_the_same_archive_types() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let manifest = std::fs::read_to_string(root.join("../msix/AppxManifest.template.xml"))
            .expect("manifest");
        let menu = std::fs::read_to_string(root.join("shell-ext/src/lib.rs")).expect("menu");
        for ext in OPEN_WITH_EXTENSIONS {
            assert!(
                manifest.contains(&format!("<uap:FileType>.{ext}</uap:FileType>")),
                ".{ext} missing in the MSIX manifest"
            );
            assert!(
                menu.contains(&format!("\".{ext}\"")),
                ".{ext} missing in the Windows 11 menu"
            );
        }
        let mut sorted = OPEN_WITH_EXTENSIONS.to_vec();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(
            sorted.len(),
            OPEN_WITH_EXTENSIONS.len(),
            "an extension is listed twice"
        );
    }
}

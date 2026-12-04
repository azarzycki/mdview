//! Installing for the current user: files in `%LOCALAPPDATA%\Programs\mdview`, the
//! Explorer preview handler, "Open with", a Start menu entry and an uninstall entry.
//! Everything is under HKEY_CURRENT_USER, so no administrator rights are needed.

use std::io;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};

use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, IPersistFile,
};
use windows::Win32::UI::Shell::{
    IShellLinkW, SHCNE_ASSOCCHANGED, SHCNF_IDLIST, SHChangeNotify, ShellLink,
};
use windows::core::{HSTRING, Interface};
use windows_registry::CURRENT_USER;

use crate::MARKDOWN_EXTENSIONS;

pub const EXE_NAME: &str = "mdview.exe";
pub const DLL_NAME: &str = "mdview_preview.dll";

/// Class id of the preview handler in `mdview_preview.dll`.
pub const PREVIEW_CLSID: &str = "{6F4DFBAA-1AA9-42FB-8FB9-1ACE04516386}";
pub const PREVIEW_CLSID_VALUE: u128 = 0x6F4DFBAA_1AA9_42FB_8FB9_1ACE04516386;

const PREVIEW_NAME: &str = "mdview Markdown preview";
/// The shell's category id for preview handlers.
const PREVIEW_HANDLER_CATEGORY: &str = "{8895b1c6-b41f-4c1c-a562-0d564250836f}";
/// The 64-bit preview host (`prevhost.exe`) that Explorer runs handlers in.
const PREVIEW_HOST_APPID: &str = "{6d2b5079-2f0b-48dd-ab7f-97cec514d30b}";
const PROG_ID: &str = "mdview.Markdown";

const CLASSES: &str = r"Software\Classes";
const PREVIEW_HANDLERS: &str = r"Software\Microsoft\Windows\CurrentVersion\PreviewHandlers";
const APP_PATH: &str = r"Software\Microsoft\Windows\CurrentVersion\App Paths\mdview.exe";
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const UNINSTALL: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\mdview";

fn env_dir(name: &str) -> io::Result<PathBuf> {
    std::env::var_os(name)
        .map(PathBuf::from)
        .ok_or_else(|| io::Error::other(format!("%{name}% is not set")))
}

pub fn install_dir() -> io::Result<PathBuf> {
    Ok(env_dir("LOCALAPPDATA")?.join("Programs").join("mdview"))
}

fn shortcut_path() -> io::Result<PathBuf> {
    Ok(env_dir("APPDATA")?.join(r"Microsoft\Windows\Start Menu\Programs\mdview.lnk"))
}

fn reg<T>(result: windows_registry::Result<T>) -> io::Result<T> {
    result.map_err(|e| io::Error::other(format!("registry: {e}")))
}

/// Writes one string value; `name` "" is the key's default value.
fn set(key: &str, name: &str, value: &str) -> io::Result<()> {
    reg(reg(CURRENT_USER.create(key))?.set_string(name, value))
}

/// Deletes one value, if the key and the value exist.
fn remove_value(key: &str, name: &str) {
    if let Ok(key) = CURRENT_USER.options().read().write().open(key) {
        let _ = key.remove_value(name);
    }
}

/// Deletes a key that holds no values and no subkeys.
fn remove_if_empty(key: &str) {
    let empty = CURRENT_USER.open(key).is_ok_and(|k| {
        k.keys().is_ok_and(|mut keys| keys.next().is_none())
            && k.values().is_ok_and(|mut values| values.next().is_none())
    });
    if empty {
        let _ = CURRENT_USER.remove_tree(key);
    }
}

/// Points the registry and the Start menu at the files in `dir`.
pub fn register(dir: &Path) -> io::Result<()> {
    let exe = dir.join(EXE_NAME);
    let dll = dir.join(DLL_NAME);
    let exe = exe.to_string_lossy();
    let open = format!("\"{exe}\" \"%1\"");

    // The preview handler: a COM class that Explorer's preview host loads.
    let class = format!(r"{CLASSES}\CLSID\{PREVIEW_CLSID}");
    set(&class, "", PREVIEW_NAME)?;
    set(&class, "DisplayName", PREVIEW_NAME)?;
    set(&class, "AppID", PREVIEW_HOST_APPID)?;
    let server = format!(r"{class}\InprocServer32");
    set(&server, "", &dll.to_string_lossy())?;
    set(&server, "ThreadingModel", "Apartment")?;
    set(PREVIEW_HANDLERS, PREVIEW_CLSID, PREVIEW_NAME)?;

    // A file type of our own, offered under "Open with". The user's default app is not changed.
    let prog = format!(r"{CLASSES}\{PROG_ID}");
    set(&prog, "", "Markdown document")?;
    set(&format!(r"{prog}\shell\open\command"), "", &open)?;
    let app = format!(r"{CLASSES}\Applications\{EXE_NAME}");
    set(&app, "FriendlyAppName", "mdview")?;
    set(&format!(r"{app}\shell\open\command"), "", &open)?;

    for ext in MARKDOWN_EXTENSIONS {
        set(&format!(r"{CLASSES}\.{ext}\shellex\{PREVIEW_HANDLER_CATEGORY}"), "", PREVIEW_CLSID)?;
        set(&format!(r"{CLASSES}\.{ext}\OpenWithProgids"), PROG_ID, "")?;
        set(&format!(r"{app}\SupportedTypes"), &format!(".{ext}"), "")?;
    }

    set(APP_PATH, "", &exe)?;
    set(UNINSTALL, "DisplayName", "mdview")?;
    set(UNINSTALL, "DisplayVersion", env!("CARGO_PKG_VERSION"))?;
    set(UNINSTALL, "Publisher", "Andy Zarzycki")?;
    set(UNINSTALL, "InstallLocation", &dir.to_string_lossy())?;
    set(UNINSTALL, "DisplayIcon", &exe)?;
    set(UNINSTALL, "UninstallString", &format!("\"{exe}\" --uninstall"))?;
    set(UNINSTALL, "QuietUninstallString", &format!("\"{exe}\" --uninstall --quiet"))?;
    let key = reg(CURRENT_USER.create(UNINSTALL))?;
    reg(key.set_u32("NoModify", 1))?;
    reg(key.set_u32("NoRepair", 1))?;

    create_shortcut(Path::new(&*exe), &shortcut_path()?)?;
    stop_preview_host();
    // A mdview kept warm with no window open would hold the files.
    crate::instance::send("quit");
    notify_shell();
    Ok(())
}

/// Removes everything `register` wrote. Missing pieces are not an error.
pub fn unregister() {
    let _ = CURRENT_USER.remove_tree(format!(r"{CLASSES}\CLSID\{PREVIEW_CLSID}"));
    remove_value(PREVIEW_HANDLERS, PREVIEW_CLSID);
    let _ = CURRENT_USER.remove_tree(format!(r"{CLASSES}\{PROG_ID}"));
    let _ = CURRENT_USER.remove_tree(format!(r"{CLASSES}\Applications\{EXE_NAME}"));
    for ext in MARKDOWN_EXTENSIONS {
        // Leave the preview handler of another program alone if it took the type since.
        let handler = format!(r"{CLASSES}\.{ext}\shellex\{PREVIEW_HANDLER_CATEGORY}");
        let ours = CURRENT_USER
            .open(&handler)
            .and_then(|k| k.get_string(""))
            .is_ok_and(|v| v.eq_ignore_ascii_case(PREVIEW_CLSID));
        if ours {
            let _ = CURRENT_USER.remove_tree(&handler);
        }
        let open_with = format!(r"{CLASSES}\.{ext}\OpenWithProgids");
        remove_value(&open_with, PROG_ID);
        // Keys that install had to create and that hold nothing now.
        remove_if_empty(&open_with);
        remove_if_empty(&format!(r"{CLASSES}\.{ext}\shellex"));
        remove_if_empty(&format!(r"{CLASSES}\.{ext}"));
    }
    let _ = CURRENT_USER.remove_tree(APP_PATH);
    let _ = CURRENT_USER.remove_tree(UNINSTALL);
    if let Ok(shortcut) = shortcut_path() {
        let _ = std::fs::remove_file(shortcut);
    }
    notify_shell();
}

/// Unregisters, then removes the installed files and mdview's browser data. The files
/// are in use right now (this program, and the preview DLL inside Explorer's preview
/// host), so a detached command deletes them a moment after this process has ended.
pub fn uninstall() -> io::Result<()> {
    unregister();
    let mut folders = vec![install_dir()?, env_dir("LOCALAPPDATA")?.join("mdview")];
    if let Ok(profile) = env_dir("USERPROFILE") {
        folders.push(profile.join(r"AppData\LocalLow\mdview"));
    }
    stop_preview_host();
    // A mdview kept warm with no window open would hold the files.
    crate::instance::send("quit");
    let mut script = String::from("ping -n 3 127.0.0.1 >nul");
    for folder in folders {
        script.push_str(&format!(" & rmdir /s /q \"{}\" 2>nul", folder.display()));
    }
    std::process::Command::new("cmd")
        .raw_arg(format!("/d /c \"{script}\""))
        .current_dir(std::env::temp_dir())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()?;
    Ok(())
}

/// Ends Explorer's preview host processes. One of them may hold the preview DLL of the
/// version being replaced or removed; Explorer starts a fresh host for the next preview.
fn stop_preview_host() {
    let _ = std::process::Command::new("taskkill")
        .args(["/f", "/im", "prevhost.exe"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .status();
}

/// Whether PowerToys' own Markdown preview ("File Explorer add-ons") holds the preview
/// pane for `.md` files, and how. Call it before `register`, which replaces the entry.
///
/// PowerToys checks its registration each time it starts and writes it again while its
/// Markdown toggle is on. A per-user PowerToys writes to the same place as mdview, so
/// it takes the pane back; a machine-wide one writes elsewhere and mdview's entry wins.
pub fn powertoys_markdown_preview() -> PowerToysPreview {
    /// Class id of PowerToys' Markdown preview handler.
    const POWERTOYS_CLSID: &str = "{45769bcc-e8fd-42d0-947e-02beef77a1f5}";
    let handler = format!(r"{CLASSES}\.md\shellex\{PREVIEW_HANDLER_CATEGORY}");
    let holds = |root: &windows_registry::Key| {
        root.open(&handler)
            .and_then(|k| k.get_string(""))
            .is_ok_and(|v| v.eq_ignore_ascii_case(POWERTOYS_CLSID))
    };
    if holds(CURRENT_USER) {
        PowerToysPreview::PerUser
    } else if holds(windows_registry::LOCAL_MACHINE) {
        PowerToysPreview::MachineWide
    } else {
        PowerToysPreview::Absent
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PowerToysPreview {
    /// Not registered for `.md`: not installed, or its Markdown preview is switched off.
    Absent,
    /// Registered for this user; PowerToys will write its entry over mdview's again.
    PerUser,
    /// Registered for all users; mdview's per-user entry takes precedence.
    MachineWide,
}

/// True when mdview's files are registered as installed.
pub fn is_installed() -> bool {
    CURRENT_USER.open(UNINSTALL).is_ok()
}

fn create_shortcut(target: &Path, shortcut: &Path) -> io::Result<()> {
    let com = |e: windows::core::Error| io::Error::other(format!("shortcut: {e}"));
    if let Some(folder) = shortcut.parent() {
        std::fs::create_dir_all(folder)?;
    }
    unsafe {
        // Fails harmlessly when the thread already has COM set up.
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).map_err(com)?;
        link.SetPath(&HSTRING::from(target)).map_err(com)?;
        link.SetDescription(&HSTRING::from("Markdown viewer")).map_err(com)?;
        let file: IPersistFile = link.cast().map_err(com)?;
        file.Save(&HSTRING::from(shortcut), true).map_err(com)?;
    }
    Ok(())
}

/// Tells Explorer that file type registrations changed, so it picks them up at once.
fn notify_shell() {
    unsafe { SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, None, None) };
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Run by hand (`cargo test -- --ignored`) with the registry prepared: prints what
    /// this machine's registry says about PowerToys' Markdown preview.
    #[test]
    #[ignore]
    fn report_powertoys_markdown_preview() {
        println!("powertoys: {:?}", powertoys_markdown_preview());
    }
}

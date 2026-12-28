//! Wire protocol between `file_explorer_re_dialog.dll` and `file-explorer-re.exe` over a named
//! pipe: a little-endian `u32` byte length, followed by that many bytes of UTF-8 JSON.

use std::io::{Read, Write};

use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Mode {
    #[default]
    Open,
    Save,
    /// Pick a folder (`FOS_PICKFOLDERS`).
    Folder,
}

/// One entry of the "file type" list: e.g. `"Text files"` and `"*.txt;*.md"`.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
pub struct Filter {
    pub name: String,
    pub spec: String,
}

/// One selectable item inside a `ComboBox`, `RadioButtonList`, or `Menu` custom control.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
pub struct CustomItem {
    pub id: u32,
    pub label: String,
    pub enabled: bool,
    pub visible: bool,
}

/// Kind and value of one `IFileDialogCustomize` control.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub enum CustomControlKind {
    CheckButton {
        checked: bool,
    },
    ComboBox {
        items: Vec<CustomItem>,
        selected: Option<u32>,
    },
    RadioButtonList {
        items: Vec<CustomItem>,
        selected: Option<u32>,
    },
    PushButton,
    Menu {
        items: Vec<CustomItem>,
    },
    EditBox {
        text: String,
    },
    Text,
    Separator,
    VisualGroup {
        children: Vec<CustomControl>,
    },
}

/// One declarative `IFileDialogCustomize` control registered by the calling app.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct CustomControl {
    pub id: u32,
    pub label: String,
    pub enabled: bool,
    pub visible: bool,
    pub kind: CustomControlKind,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
pub struct Request {
    pub mode: Mode,
    /// Several files may be picked (Open only).
    pub multi: bool,
    pub title: String,
    pub ok_label: String,
    /// Folder to start in (the app's choice, else its default).
    pub folder: Option<String>,
    pub file_name: String,
    pub filters: Vec<Filter>,
    /// 1-based, matching the COM API convention.
    pub filter_index: u32,
    /// Without the dot (`"txt"`); added on Save when the name has no extension.
    pub default_ext: String,
    pub overwrite_prompt: bool,
    /// The calling app's window (the picker stays above it).
    pub owner: isize,
    /// The calling app's exe name, for the window title and per-app settings.
    pub app: String,
    /// Open only: the app also accepts a folder as the answer, and this is its OK button label
    /// while a folder is selected (e.g. `"Select Folder"` for JetBrains IDEs).
    #[serde(default)]
    pub folder_label: String,
    /// Whether `folder` came from `SetFolder` / an absolute `file_name` (`Some(true)`), or only
    /// from `SetDefaultFolder` / Windows' remembered folder (`Some(false)`).
    #[serde(default)]
    pub folder_from_app: Option<bool>,
    /// Declarative `IFileDialogCustomize` controls registered by the calling app.
    #[serde(default)]
    pub controls: Vec<CustomControl>,
}

/// Whether an app that showed an Open dialog also accepts a folder from it, inferred from what
/// its OK button says for a folder selection versus a file selection (e.g. JetBrains IDEs).
pub fn folder_label_from(for_folder: &str, for_file: &str) -> String {
    let (folder, file) = (for_folder.trim(), for_file.trim());
    if folder.is_empty() || folder == file {
        String::new()
    } else {
        folder.to_string()
    }
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
pub struct Response {
    pub ok: bool,
    pub paths: Vec<String>,
    pub filter_index: u32,
    /// The user chose "Use Windows' dialog for this app": the DLL immediately falls back to
    /// Windows' own dialog configured with the app's state.
    #[serde(default)]
    pub windows: bool,
}

/// Messages sent from `fileshelf.exe` picker to `fileshelf_dialog.dll` while the dialog is open.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub enum PickerMsg {
    /// User changed the active file-type filter (1-based index).
    TypeChanged { filter_index: u32 },
    /// User toggled a `CheckButton`.
    CheckToggled { id: u32, checked: bool },
    /// User selected an item in a `ComboBox`, `RadioButtonList`, or `Menu`.
    ItemSelected { id: u32, item: u32 },
    /// User clicked a `PushButton`.
    ButtonClicked { id: u32 },
    /// User edited an `EditBox`.
    EditChanged { id: u32, text: String },
    /// Final dialog outcome (Accept, Cancel, or Switch to Windows dialog).
    Done(Response),
}

/// Replies sent from `fileshelf_dialog.dll` to `fileshelf.exe` after handling a live `PickerMsg`.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub enum HostMsg {
    /// Updated snapshot of custom controls (plus any app-initiated filename or filter changes).
    Update {
        controls: Vec<CustomControl>,
        #[serde(default)]
        file_name: Option<String>,
        #[serde(default)]
        filter_index: Option<u32>,
    },
    /// The app called `IFileDialog::Close()` during a callback.
    Close,
}

pub const WINDOWS_APPS_FILE: &str = "dialog-windows-apps.txt";

/// Path to the per-app Windows-dialog bypass list (`%LOCALAPPDATA%\fileshelf\dialog-windows-apps.txt`
/// in release builds, `%LOCALAPPDATA%\fileshelf-dev\dialog-windows-apps.txt` in debug builds,
/// or `%FE_CONFIG_DIR%\dialog-windows-apps.txt`).
pub fn windows_apps_path() -> Option<std::path::PathBuf> {
    if let Some(dir) = std::env::var_os("FE_CONFIG_DIR").filter(|v| !v.is_empty()) {
        return Some(std::path::PathBuf::from(dir).join(WINDOWS_APPS_FILE));
    }
    let folder = if cfg!(debug_assertions) {
        "fileshelf-dev"
    } else {
        "fileshelf"
    };
    std::env::var_os("LOCALAPPDATA").map(|base| {
        std::path::PathBuf::from(base)
            .join(folder)
            .join(WINDOWS_APPS_FILE)
    })
}

/// Whether the list file's text names `exe` (case-insensitive; blank lines and `#` comments ignored).
pub fn windows_app_listed(text: &str, exe: &str) -> bool {
    let exe = exe.trim();
    !exe.is_empty()
        && text
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
            .any(|l| l.eq_ignore_ascii_case(exe))
}

/// Serializes the per-app Windows-dialog bypass list.
pub fn windows_apps_text(apps: &[String]) -> String {
    let mut out = String::from(
        "# Programs whose Open / Save windows stay Windows' own. Written by Fileshelf.\n",
    );
    for a in apps {
        let trimmed = a.trim();
        if !trimmed.is_empty() {
            out.push_str(trimmed);
            out.push('\n');
        }
    }
    out
}

pub fn write_msg<T: Serialize>(w: &mut impl Write, msg: &T) -> std::io::Result<()> {
    let body = serde_json::to_vec(msg)?;
    w.write_all(&(body.len() as u32).to_le_bytes())?;
    w.write_all(&body)?;
    w.flush()
}

pub fn read_msg<T: for<'a> Deserialize<'a>>(r: &mut impl Read) -> std::io::Result<T> {
    let mut len = [0u8; 4];
    r.read_exact(&mut len)?;
    let len = u32::from_le_bytes(len) as usize;
    if len > 16 << 20 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "message too large",
        ));
    }
    let mut body = vec![0u8; len];
    r.read_exact(&mut body)?;
    serde_json::from_slice(&body)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
}

/// Does `name` match one of the patterns of `spec` (`"*.txt;*.md"`, `"*.*"`, `"*"`)?
pub fn matches(spec: &str, name: &str) -> bool {
    let name = name.to_lowercase();
    spec.split(';')
        .map(|p| p.trim().to_lowercase())
        .filter(|p| !p.is_empty())
        .any(|p| glob(&p, &name))
}

fn glob(p: &str, s: &str) -> bool {
    if p == "*" || p == "*.*" {
        return true;
    }
    let (p, s): (Vec<char>, Vec<char>) = (p.chars().collect(), s.chars().collect());
    let (mut pi, mut si, mut star, mut mark) = (0, 0, None, 0);
    while si < s.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == s[si]) {
            pi += 1;
            si += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some(pi);
            mark = si;
            pi += 1;
        } else if let Some(st) = star {
            pi = st + 1;
            mark += 1;
            si = mark;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

/// The first concrete extension of a spec (`"*.txt;*.md"` -> `Some("txt")`), for appending to
/// saved file names when the user omitted an extension.
pub fn first_ext(spec: &str) -> Option<String> {
    spec.split(';').map(str::trim).find_map(|p| {
        p.strip_prefix("*.")
            .filter(|e| !e.is_empty() && !e.contains(['*', '?']))
            .map(str::to_string)
    })
}

/// How one pick ends, as the dialog's `Show` sees it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PickEnd {
    /// The app accepted the pick.
    Taken,
    /// The app's `OnFileOk` refused it (`S_FALSE`).
    Refused,
    /// The user dismissed the dialog.
    Cancelled,
    /// `file-explorer-re` could not answer or user requested Windows' own dialog.
    Windows,
}

/// Classifies the end of a pick based on the IPC answer and whether `OnFileOk` refused it.
pub fn pick_end(answer: Option<&Response>, refused: bool) -> PickEnd {
    match answer {
        None => PickEnd::Windows,
        Some(r) if r.windows => PickEnd::Windows,
        Some(r) if !r.ok => PickEnd::Cancelled,
        Some(r) if r.paths.is_empty() => PickEnd::Windows,
        Some(_) if refused => PickEnd::Refused,
        Some(_) => PickEnd::Taken,
    }
}

/// The nearest folder at or above `folder` that exists, or `None` when none of them exists.
pub fn nearest_existing_folder(
    folder: &std::path::Path,
    is_dir: &dyn Fn(&std::path::Path) -> bool,
) -> Option<std::path::PathBuf> {
    folder
        .ancestors()
        .find(|a| !a.as_os_str().is_empty() && is_dir(a))
        .map(std::path::Path::to_path_buf)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_dialog_list_case_insensitive() {
        let text = windows_apps_text(&["MyApp.exe".into(), "other.exe".into()]);
        assert!(windows_app_listed(&text, "myapp.exe"));
        assert!(windows_app_listed(&text, "OTHER.EXE"));
        assert!(!windows_app_listed(&text, "notepad.exe"));
        assert!(!windows_app_listed(&text, ""));
        assert!(!windows_app_listed("# myapp.exe\n", "myapp.exe"));
    }

    #[test]
    fn folder_label_detection() {
        assert_eq!(folder_label_from("Select Folder", "Open"), "Select Folder");
        assert_eq!(folder_label_from("Choose", ""), "Choose");
        assert_eq!(folder_label_from("Open", "Open"), "");
        assert_eq!(folder_label_from("", ""), "");
        assert_eq!(folder_label_from("", "Open"), "");
        assert_eq!(folder_label_from("Import", " Import "), "");
    }

    #[test]
    fn garbage_on_pipe_is_error_not_panic() {
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for round in 0..500 {
            let n = (next() % 64) as usize;
            let mut bytes: Vec<u8> = (0..n).map(|_| next() as u8).collect();
            if round % 3 == 0 && bytes.len() >= 4 {
                let len = (bytes.len() - 4) as u32;
                bytes[..4].copy_from_slice(&len.to_le_bytes());
            }
            let _ = read_msg::<Request>(&mut bytes.as_slice());
            let _ = read_msg::<Response>(&mut bytes.as_slice());
        }
        let mut wrong_shape = Vec::new();
        write_msg(
            &mut wrong_shape,
            &serde_json::json!({ "mode": 7, "paths": "x" }),
        )
        .unwrap();
        assert!(read_msg::<Response>(&mut wrong_shape.as_slice()).is_err());
        let huge = (u32::MAX).to_le_bytes();
        assert!(read_msg::<Request>(&mut huge.as_slice()).is_err());
    }

    #[test]
    fn round_trip_and_pick_end() {
        let r = Request {
            mode: Mode::Save,
            title: "Save".into(),
            filters: vec![Filter {
                name: "Text".into(),
                spec: "*.txt".into(),
            }],
            filter_index: 1,
            ..Default::default()
        };
        let mut buf = Vec::new();
        write_msg(&mut buf, &r).unwrap();
        assert_eq!(read_msg::<Request>(&mut buf.as_slice()).unwrap(), r);

        let picked = Response {
            ok: true,
            paths: vec![r"C:\Users\me\a.txt".into()],
            filter_index: 1,
            windows: false,
        };
        assert_eq!(pick_end(Some(&picked), false), PickEnd::Taken);
        assert_eq!(pick_end(Some(&picked), true), PickEnd::Refused);
        let empty = Response {
            paths: Vec::new(),
            ..picked.clone()
        };
        assert_eq!(pick_end(Some(&empty), false), PickEnd::Windows);
        let cancelled = Response {
            ok: false,
            paths: Vec::new(),
            filter_index: 1,
            windows: false,
        };
        assert_eq!(pick_end(Some(&cancelled), false), PickEnd::Cancelled);
        assert_eq!(pick_end(None, false), PickEnd::Windows);
        assert_eq!(
            pick_end(
                Some(&Response {
                    windows: true,
                    ..Default::default()
                }),
                false
            ),
            PickEnd::Windows
        );
    }

    #[test]
    fn patterns_and_nearest_folder() {
        assert!(matches("*.txt;*.md", "Notes.MD"));
        assert!(!matches("*.txt;*.md", "a.rs"));
        assert!(matches("*.*", "README"));
        assert!(matches("report-??.pdf", "report-01.pdf"));
        assert!(!matches("report-??.pdf", "report-1.pdf"));
        assert_eq!(first_ext("*.jpg;*.jpeg"), Some("jpg".into()));
        assert_eq!(first_ext("*.*"), None);

        use std::path::{Path, PathBuf};
        let existing = |p: &Path| matches!(p.to_str(), Some("a") | Some("a/b"));
        assert_eq!(
            nearest_existing_folder(Path::new("a/b/c/d"), &existing),
            Some(PathBuf::from("a/b"))
        );
        assert_eq!(
            nearest_existing_folder(Path::new("x/y"), &existing),
            None
        );
    }
}

//! `file-explorer-re` as the Windows Open / Save dialog.
//!
//! Registered per-user (HKCU, no admin) as the in-process COM server for `CLSID_FileOpenDialog`
//! and `CLSID_FileSaveDialog`. Each COM object wraps Windows' real `comdlg32.dll` dialog so
//! every call is mirrored; `Show` delegates to `fileshelf.exe --pick <pipe>` (including
//! `IFileDialogCustomize` controls and live control/filter events), and falls back seamlessly to
//! the already-configured native dialog whenever the app uses an unsupported customization, is on
//! the blocklist, or the picker cannot answer.

#![allow(non_snake_case)]

pub mod proto;
#[cfg(windows)]
#[cfg_attr(test, allow(dead_code))]
mod ipc;

/// Appends one diagnostic line to `%LOCALAPPDATA%\fileshelf\dialog.log` (capped at 256 KiB).
pub(crate) fn log(line: &str) {
    use std::io::Write;
    let Some(base) = std::env::var_os("LOCALAPPDATA") else {
        return;
    };
    let folder = if cfg!(debug_assertions) {
        "fileshelf-dev"
    } else {
        "fileshelf"
    };
    let dir = std::path::PathBuf::from(base).join(folder);
    let path = dir.join("dialog.log");
    if std::fs::metadata(&path).is_ok_and(|m| m.len() > 256 << 10) {
        let _ = std::fs::remove_file(&path);
    }
    let _ = std::fs::create_dir_all(&dir);
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
    {
        let secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let app = std::env::current_exe()
            .ok()
            .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
            .unwrap_or_default();
        let _ = writeln!(
            f,
            "{secs} {app}[{}] dll {} {line}",
            std::process::id(),
            env!("CARGO_PKG_VERSION")
        );
    }
}

#[cfg(windows)]
pub use com::*;

#[cfg(windows)]
mod com {
    use std::cell::RefCell;
    use std::ffi::c_void;

    use windows::Win32::Foundation::{
        CLASS_E_CLASSNOTAVAILABLE, CLASS_E_NOAGGREGATION, E_FAIL, E_NOINTERFACE, E_POINTER,
        ERROR_CANCELLED, HWND, S_FALSE, S_OK,
    };
    use windows::Win32::System::Com::{
        CoTaskMemAlloc, CoTaskMemFree, IClassFactory, IClassFactory_Impl,
    };
    use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW};
    use windows::Win32::System::Ole::IOleWindow;
    use windows::Win32::System::Threading::GetCurrentProcessId;
    use windows::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, GetActiveWindow};
    use windows::Win32::UI::Shell::Common::{COMDLG_FILTERSPEC, ITEMIDLIST};
    use windows::Win32::UI::Shell::PropertiesSystem::{IPropertyDescriptionList, IPropertyStore};
    use windows::Win32::UI::Shell::*;
    use windows::Win32::UI::WindowsAndMessaging::{
        GA_ROOT, GetAncestor, GetForegroundWindow, GetWindowThreadProcessId, SetForegroundWindow,
    };
    use windows::core::{GUID, HRESULT, IUnknown, Interface, PCWSTR, PWSTR, Ref, Result, implement, w};
    use windows_core::{BOOL as WBOOL, IUnknownImpl as _};

    use crate::proto::{
        CustomControl, CustomControlKind, CustomItem, Filter, HostMsg, Mode, PickerMsg, Request,
    };

    /// Delay before re-offering a pick after `OnFileOk` returns `S_FALSE` (e.g. Firefox's
    /// `FileDialogInputProtector` 500ms delay).
    const SECOND_OFFER_MS: u64 = 700;

    type DllGetClassObjectFn =
        unsafe extern "system" fn(*const GUID, *const GUID, *mut *mut c_void) -> HRESULT;

    /// Loads `comdlg32.dll`'s own `DllGetClassObject` directly to bypass our HKCU COM registration.
    fn comdlg32_class_object() -> Result<DllGetClassObjectFn> {
        unsafe {
            let lib = LoadLibraryW(w!("comdlg32.dll"))?;
            let f = GetProcAddress(lib, windows::core::s!("DllGetClassObject"))
                .ok_or_else(|| windows::core::Error::from(E_FAIL))?;
            Ok(std::mem::transmute::<
                unsafe extern "system" fn() -> isize,
                DllGetClassObjectFn,
            >(f))
        }
    }

    fn real_dialog(clsid: &GUID) -> Result<IFileDialog> {
        unsafe {
            let f = comdlg32_class_object()?;
            let mut factory: *mut c_void = std::ptr::null_mut();
            f(clsid, &IClassFactory::IID, &mut factory).ok()?;
            let factory = IClassFactory::from_raw(factory);
            factory.CreateInstance::<Option<&IUnknown>, IFileDialog>(None)
        }
    }

    fn wstr(p: &PCWSTR) -> String {
        if p.is_null() {
            String::new()
        } else {
            unsafe { p.to_string().unwrap_or_default() }
        }
    }

    fn co_string(s: &str) -> Result<PWSTR> {
        let w: Vec<u16> = s.encode_utf16().chain(std::iter::once(0)).collect();
        unsafe {
            let p = CoTaskMemAlloc(w.len() * 2) as *mut u16;
            if p.is_null() {
                return Err(E_FAIL.into());
            }
            std::ptr::copy_nonoverlapping(w.as_ptr(), p, w.len());
            Ok(PWSTR(p))
        }
    }

    fn item_path(item: &IShellItem) -> Option<String> {
        unsafe {
            let p = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
            let s = p.to_string().ok();
            CoTaskMemFree(Some(p.0 as *const c_void));
            s
        }
    }

    /// Creates a real filesystem `IShellItem` (using `STGM_CREATE` bind context for non-existent
    /// Save targets so print drivers and Qt 6 apps see `SFGAO_FILESYSTEM`).
    fn item_for(path: &str) -> Result<IShellItem> {
        let wide: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
        unsafe {
            if let Ok(i) =
                SHCreateItemFromParsingName::<_, _, IShellItem>(PCWSTR(wide.as_ptr()), None)
            {
                return Ok(i);
            }
            if let Ok(bc) = windows::Win32::System::Com::CreateBindCtx(0) {
                let opts = windows::Win32::System::Com::BIND_OPTS {
                    cbStruct: std::mem::size_of::<windows::Win32::System::Com::BIND_OPTS>() as u32,
                    grfFlags: 0,
                    grfMode: windows::Win32::System::Com::STGM_CREATE.0,
                    dwTickCountDeadline: 0,
                };
                if bc.SetBindOptions(&opts).is_ok() {
                    if let Ok(i) = SHCreateItemFromParsingName::<_, _, IShellItem>(
                        PCWSTR(wide.as_ptr()),
                        &bc,
                    ) {
                        return Ok(i);
                    }
                }
            }
            let pidl = SHSimpleIDListFromPath(PCWSTR(wide.as_ptr()));
            if pidl.is_null() {
                return Err(E_FAIL.into());
            }
            let r = SHCreateItemFromIDList::<IShellItem>(pidl);
            CoTaskMemFree(Some(pidl as *const c_void));
            r
        }
    }

    /// Builds an `IShellItemArray` whose items carry real `SFGAO_FILESYSTEM` attributes.
    fn items_for(paths: &[String]) -> Result<IShellItemArray> {
        let mut pidls: Vec<*mut ITEMIDLIST> = Vec::new();
        for p in paths {
            let pidl = item_for(p)
                .ok()
                .and_then(|i| unsafe { SHGetIDListFromObject(&i) }.ok())
                .unwrap_or_else(|| {
                    let wide: Vec<u16> = p.encode_utf16().chain(std::iter::once(0)).collect();
                    unsafe { SHSimpleIDListFromPath(PCWSTR(wide.as_ptr())) }
                });
            if !pidl.is_null() {
                pidls.push(pidl);
            }
        }
        let consts: Vec<*const ITEMIDLIST> = pidls.iter().map(|p| *p as *const _).collect();
        let r = unsafe { SHCreateShellItemArrayFromIDLists(&consts) };
        for p in pidls {
            unsafe { CoTaskMemFree(Some(p as *const c_void)) };
        }
        r
    }

    /// `FE_DIALOG_TRACE=1`: logs every COM call to `dialog.log`.
    fn trace(call: &str) {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if *ON.get_or_init(|| std::env::var_os("FE_DIALOG_TRACE").is_some()) {
            crate::log(&format!("call {call}"));
        }
    }

    fn exe_name() -> String {
        std::env::current_exe()
            .ok()
            .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
            .unwrap_or_default()
    }

    fn state_flags(enabled: bool, visible: bool) -> CDCONTROLSTATEF {
        CDCONTROLSTATEF((if enabled { 1 } else { 0 }) | (if visible { 2 } else { 0 }))
    }

    fn from_state_flags(s: CDCONTROLSTATEF) -> (bool, bool) {
        ((s.0 & 1) != 0, (s.0 & 2) != 0)
    }

    fn find_control_in(list: &[CustomControl], id: u32) -> Option<&CustomControl> {
        for c in list {
            if c.id == id {
                return Some(c);
            }
            if let CustomControlKind::VisualGroup { children } = &c.kind
                && let Some(found) = find_control_in(children, id)
            {
                return Some(found);
            }
        }
        None
    }

    fn find_control_mut_in(list: &mut [CustomControl], id: u32) -> Option<&mut CustomControl> {
        for c in list {
            if c.id == id {
                return Some(c);
            }
            if let CustomControlKind::VisualGroup { children } = &mut c.kind
                && let Some(found) = find_control_mut_in(children, id)
            {
                return Some(found);
            }
        }
        None
    }

    #[derive(Default)]
    struct State {
        options: FILEOPENDIALOGOPTIONS,
        title: String,
        ok_label: String,
        filters: Vec<Filter>,
        type_index: u32,
        default_ext: String,
        folder: Option<String>,
        default_folder: Option<String>,
        file_name: String,
        unsupported_custom: bool,
        controls: Vec<CustomControl>,
        open_group_id: Option<u32>,
        closed_by_host: Option<HRESULT>,
        file_name_dirty: bool,
        type_index_dirty: bool,
        sinks: Vec<(u32, IFileDialogEvents)>,
        properties: Option<IPropertyStore>,
        result: Option<Vec<String>>,
        probe: Option<String>,
        showing_owner: Option<isize>,
    }

    impl State {
        fn add_control(&mut self, ctrl: CustomControl) {
            if let Some(gid) = self.open_group_id
                && let Some(group) = find_control_mut_in(&mut self.controls, gid)
                && let CustomControlKind::VisualGroup { children } = &mut group.kind
            {
                children.push(ctrl);
                return;
            }
            self.controls.push(ctrl);
        }

        fn find_control(&self, id: u32) -> Option<&CustomControl> {
            find_control_in(&self.controls, id)
        }

        fn find_control_mut(&mut self, id: u32) -> Option<&mut CustomControl> {
            find_control_mut_in(&mut self.controls, id)
        }

        fn is_live(&self) -> bool {
            self.showing_owner.is_some() || self.result.is_some()
        }
    }

    #[implement(
        IFileOpenDialog,
        IFileSaveDialog,
        IFileDialog2,
        IFileDialogCustomize,
        IOleWindow,
        windows::Win32::System::Ole::IObjectWithSite,
        Agile = false
    )]
    pub struct Dialog {
        save: bool,
        real: IFileDialog,
        st: RefCell<State>,
    }

    impl Dialog {
        fn picked(&self) -> Option<Vec<String>> {
            self.st.borrow().result.clone()
        }

        fn first_picked(&self) -> Option<String> {
            self.st
                .borrow()
                .result
                .as_ref()
                .and_then(|r| r.first().cloned())
        }
    }

    impl Drop for Dialog {
        fn drop(&mut self) {
            let cookies: Vec<u32> = self.st.get_mut().sinks.drain(..).map(|(c, _)| c).collect();
            for c in cookies {
                let _ = unsafe { self.real.Unadvise(c) };
            }
        }
    }

    const TABLES: [(GUID, usize); 7] = [
        (
            IUnknown::IID,
            size_of::<windows_core::IInspectable_Vtbl>() / size_of::<usize>(),
        ),
        (
            IFileOpenDialog::IID,
            size_of::<IFileOpenDialog_Vtbl>() / size_of::<usize>(),
        ),
        (
            IFileSaveDialog::IID,
            size_of::<IFileSaveDialog_Vtbl>() / size_of::<usize>(),
        ),
        (
            IFileDialog2::IID,
            size_of::<IFileDialog2_Vtbl>() / size_of::<usize>(),
        ),
        (
            IFileDialogCustomize::IID,
            size_of::<IFileDialogCustomize_Vtbl>() / size_of::<usize>(),
        ),
        (
            IOleWindow::IID,
            size_of::<windows::Win32::System::Ole::IOleWindow_Vtbl>() / size_of::<usize>(),
        ),
        (
            windows::Win32::System::Ole::IObjectWithSite::IID,
            size_of::<windows::Win32::System::Ole::IObjectWithSite_Vtbl>() / size_of::<usize>(),
        ),
    ];

    static COPIES: std::sync::Mutex<Vec<(usize, usize)>> = std::sync::Mutex::new(Vec::new());

    unsafe extern "system" fn query_without_inspectable(
        this: *mut c_void,
        iid: *const GUID,
        out: *mut *mut c_void,
    ) -> HRESULT {
        unsafe {
            if !iid.is_null() && *iid == windows::core::IInspectable::IID {
                if !out.is_null() {
                    *out = std::ptr::null_mut();
                }
                return E_NOINTERFACE;
            }
            let table = *(this as *const *const usize);
            let original = *table.sub(1) as *const usize;
            let query: unsafe extern "system" fn(
                *mut c_void,
                *const GUID,
                *mut *mut c_void,
            ) -> HRESULT = std::mem::transmute(*original);
            query(this, iid, out)
        }
    }

    /// Strips `IInspectable` from the generated `#[implement]` vtables so .NET CsWinRT apps do
    /// not misclassify the COM dialog as a WinRT object.
    fn make(save: bool) -> Result<IUnknown> {
        let unk: IUnknown = Dialog::new(save)?.into();
        let mut copies = COPIES.lock().unwrap_or_else(|e| e.into_inner());
        for (iid, len) in TABLES {
            let mut slot = std::ptr::null_mut();
            if unsafe { unk.query(&iid, &mut slot) }.is_err() || slot.is_null() {
                continue;
            }
            let field = unsafe { IUnknown::from_raw(slot) }.as_raw() as *mut usize;
            let table = unsafe { *field };
            if copies.iter().any(|&(_, copy)| copy == table) {
                continue;
            }
            let copy = match copies.iter().find(|&&(orig, _)| orig == table) {
                Some(&(_, copy)) => copy,
                None => {
                    let mut t = Vec::with_capacity(len + 1);
                    t.push(table);
                    t.push(query_without_inspectable as *const () as usize);
                    t.extend((1..len).map(|i| unsafe { *(table as *const usize).add(i) }));
                    let copy = unsafe { Box::leak(t.into_boxed_slice()).as_ptr().add(1) } as usize;
                    copies.push((table, copy));
                    copy
                }
            };
            unsafe { *field = copy };
        }
        Ok(unk)
    }

    impl Dialog {
        fn new(save: bool) -> Result<Dialog> {
            let real = real_dialog(if save {
                &FileSaveDialog
            } else {
                &FileOpenDialog
            })?;
            let options = unsafe { real.GetOptions() }.unwrap_or_default();
            Ok(Dialog {
                save,
                real,
                st: RefCell::new(State {
                    type_index: 1,
                    options,
                    ..Default::default()
                }),
            })
        }

        fn request(&self, owner: HWND) -> Request {
            let st = self.st.borrow();
            let mode = if st.options.0 & FOS_PICKFOLDERS.0 != 0 {
                Mode::Folder
            } else if self.save {
                Mode::Save
            } else {
                Mode::Open
            };
            let (file_dir, clean_file_name) = {
                let p = std::path::Path::new(&st.file_name);
                if p.is_absolute() {
                    (
                        p.parent().map(|d| d.to_string_lossy().into_owned()),
                        p.file_name()
                            .map(|n| n.to_string_lossy().into_owned())
                            .unwrap_or_else(|| st.file_name.clone()),
                    )
                } else {
                    (None, st.file_name.clone())
                }
            };
            let folder_from_app = st.folder.is_some() || file_dir.is_some();
            let folder = st
                .folder
                .clone()
                .or_else(|| st.default_folder.clone())
                .or(file_dir)
                .or_else(|| unsafe { self.real.GetFolder() }.ok().and_then(|item| item_path(&item)));
            let folder = folder.and_then(|f| {
                crate::proto::nearest_existing_folder(std::path::Path::new(&f), &|p| p.is_dir())
                    .map(|p| p.to_string_lossy().into_owned())
            });
            Request {
                mode,
                multi: st.options.0 & FOS_ALLOWMULTISELECT.0 != 0,
                title: st.title.clone(),
                ok_label: st.ok_label.clone(),
                folder,
                file_name: clean_file_name,
                filters: st.filters.clone(),
                filter_index: st.type_index.max(1),
                default_ext: st.default_ext.trim_start_matches('.').to_string(),
                overwrite_prompt: self.save && st.options.0 & FOS_OVERWRITEPROMPT.0 != 0,
                owner: owner.0 as isize,
                app: exe_name(),
                folder_label: String::new(),
                folder_from_app: Some(folder_from_app),
                controls: st.controls.clone(),
            }
        }
    }

    fn probe_paths() -> Option<(String, String)> {
        let dir = std::path::PathBuf::from(
            std::env::var_os("SystemRoot").or_else(|| std::env::var_os("windir"))?,
        );
        let file = ["win.ini", "notepad.exe", "explorer.exe"]
            .iter()
            .map(|n| dir.join(n))
            .find(|p| p.is_file())?;
        dir.is_dir()
            .then(|| (dir.to_string_lossy().into_owned(), file.to_string_lossy().into_owned()))
    }

    impl Dialog_Impl {
        fn folder_label(&self) -> String {
            let (sinks, before, plain_open) = {
                let st = self.st.borrow();
                (
                    st.sinks
                        .iter()
                        .map(|(_, s)| s.clone())
                        .collect::<Vec<IFileDialogEvents>>(),
                    st.ok_label.clone(),
                    !self.save && st.options.0 & FOS_PICKFOLDERS.0 == 0,
                )
            };
            if !plain_open || sinks.is_empty() {
                return String::new();
            }
            let Some((folder, file)) = probe_paths() else {
                return String::new();
            };
            let Ok(me) = self.to_interface::<IFileOpenDialog>().cast::<IFileDialog>() else {
                return String::new();
            };
            let ask = |path: &str| -> String {
                {
                    let mut st = self.st.borrow_mut();
                    st.probe = Some(path.to_string());
                    st.ok_label = String::new();
                }
                for s in &sinks {
                    let _ = unsafe {
                        (Interface::vtable(s).OnSelectionChange)(
                            Interface::as_raw(s),
                            Interface::as_raw(&me),
                        )
                    };
                }
                self.st.borrow().ok_label.clone()
            };
            let for_folder = ask(&folder);
            let for_file = ask(&file);
            {
                let mut st = self.st.borrow_mut();
                st.probe = None;
                st.ok_label = if for_file.trim().is_empty() {
                    before
                } else {
                    for_file.clone()
                };
            }
            crate::proto::folder_label_from(&for_folder, &for_file)
        }

        #[cfg_attr(test, allow(dead_code))]
        fn handle_picker_event(&self, ev: PickerMsg) -> HostMsg {
            {
                let mut st = self.st.borrow_mut();
                st.file_name_dirty = false;
                st.type_index_dirty = false;
            }
            let sinks: Vec<IFileDialogEvents> =
                self.st.borrow().sinks.iter().map(|(_, s)| s.clone()).collect();
            let me = self.to_interface::<IFileOpenDialog>().cast::<IFileDialog>().ok();
            let me_custom = self.to_interface::<IFileDialogCustomize>();

            match ev {
                PickerMsg::TypeChanged { filter_index } => {
                    let ix = filter_index.max(1);
                    self.st.borrow_mut().type_index = ix;
                    let _ = unsafe { self.real.SetFileTypeIndex(ix) };
                    if let Some(me) = me.as_ref() {
                        for s in &sinks {
                            let _ = unsafe {
                                (Interface::vtable(s).OnTypeChange)(
                                    Interface::as_raw(s),
                                    Interface::as_raw(me),
                                )
                            };
                        }
                    }
                }
                PickerMsg::CheckToggled { id, checked } => {
                    if let Some(c) = self.st.borrow_mut().find_control_mut(id)
                        && let CustomControlKind::CheckButton { checked: ref mut cur } = c.kind
                    {
                        *cur = checked;
                    }
                    if let Ok(real_c) = self.real.cast::<IFileDialogCustomize>() {
                        let _ = unsafe { real_c.SetCheckButtonState(id, checked) };
                    }
                    for s in &sinks {
                        if let Ok(ce) = s.cast::<IFileDialogControlEvents>() {
                            let _ = unsafe {
                                (Interface::vtable(&ce).OnCheckButtonToggled)(
                                    Interface::as_raw(&ce),
                                    Interface::as_raw(&me_custom),
                                    id,
                                    WBOOL::from(checked),
                                )
                            };
                        }
                    }
                }
                PickerMsg::ItemSelected { id, item } => {
                    if let Some(c) = self.st.borrow_mut().find_control_mut(id) {
                        match &mut c.kind {
                            CustomControlKind::ComboBox { selected, .. }
                            | CustomControlKind::RadioButtonList { selected, .. } => {
                                *selected = Some(item);
                            }
                            _ => {}
                        }
                    }
                    if let Ok(real_c) = self.real.cast::<IFileDialogCustomize>() {
                        let _ = unsafe { real_c.SetSelectedControlItem(id, item) };
                    }
                    for s in &sinks {
                        if let Ok(ce) = s.cast::<IFileDialogControlEvents>() {
                            let _ = unsafe {
                                (Interface::vtable(&ce).OnItemSelected)(
                                    Interface::as_raw(&ce),
                                    Interface::as_raw(&me_custom),
                                    id,
                                    item,
                                )
                            };
                        }
                    }
                }
                PickerMsg::ButtonClicked { id } => {
                    for s in &sinks {
                        if let Ok(ce) = s.cast::<IFileDialogControlEvents>() {
                            let _ = unsafe {
                                (Interface::vtable(&ce).OnButtonClicked)(
                                    Interface::as_raw(&ce),
                                    Interface::as_raw(&me_custom),
                                    id,
                                )
                            };
                        }
                    }
                }
                PickerMsg::EditChanged { id, text } => {
                    if let Some(c) = self.st.borrow_mut().find_control_mut(id)
                        && let CustomControlKind::EditBox { text: ref mut cur } = c.kind
                    {
                        *cur = text.clone();
                    }
                    if let Ok(real_c) = self.real.cast::<IFileDialogCustomize>() {
                        let wide: Vec<u16> = text.encode_utf16().chain(Some(0)).collect();
                        let _ = unsafe { real_c.SetEditBoxText(id, PCWSTR(wide.as_ptr())) };
                    }
                }
                PickerMsg::Done(_) => {}
            }

            let st = self.st.borrow();
            if st.closed_by_host.is_some() {
                return HostMsg::Close;
            }
            HostMsg::Update {
                controls: st.controls.clone(),
                file_name: st.file_name_dirty.then(|| st.file_name.clone()),
                filter_index: st.type_index_dirty.then_some(st.type_index),
            }
        }
    }

    impl IModalWindow_Impl for Dialog_Impl {
        fn Show(&self, owner: HWND) -> Result<()> {
            trace("Show");
            struct Shown<'a>(&'a RefCell<State>);
            impl Drop for Shown<'_> {
                fn drop(&mut self) {
                    self.0.borrow_mut().showing_owner = None;
                }
            }
            let _shown = Shown(&self.st);
            let off = std::env::var_os("FE_DIALOG_OFF").is_some();
            if off || self.st.borrow().unsupported_custom {
                crate::log(&format!(
                    "show: Windows dialog (unsupported_custom={})",
                    self.st.borrow().unsupported_custom
                ));
                return self.show_native(owner);
            }
            let folder_label = self.folder_label();
            let has_owner = !owner.is_invalid();
            let restore_owner = unsafe {
                let candidate = if has_owner {
                    owner
                } else {
                    let active = GetActiveWindow();
                    if !active.is_invalid() {
                        active
                    } else {
                        let fg = GetForegroundWindow();
                        let mut fg_pid = 0u32;
                        if !fg.is_invalid() {
                            GetWindowThreadProcessId(fg, Some(&mut fg_pid));
                        }
                        if fg_pid != 0 && fg_pid == GetCurrentProcessId() {
                            fg
                        } else {
                            HWND::default()
                        }
                    }
                };
                if candidate.is_invalid() {
                    HWND::default()
                } else {
                    let root = GetAncestor(candidate, GA_ROOT);
                    if root.is_invalid() { candidate } else { root }
                }
            };
            if has_owner {
                unsafe {
                    let _ = EnableWindow(owner, false);
                }
            }
            {   let mut st = self.st.borrow_mut();
                st.showing_owner = Some(owner.0 as isize);
                st.closed_by_host = None;
            }
            // Notify sinks of initial folder and (if custom controls exist) initial file type
            // before capturing `req`, so apps like Photoshop can initialize control states.
            {
                let (sinks, has_controls) = {
                    let st = self.st.borrow();
                    (
                        st.sinks.iter().map(|(_, s)| s.clone()).collect::<Vec<_>>(),
                        !st.controls.is_empty(),
                    )
                };
                if !sinks.is_empty()
                    && let Ok(me) = self.to_interface::<IFileOpenDialog>().cast::<IFileDialog>()
                {
                    for s in &sinks {
                        let _ = unsafe {
                            (Interface::vtable(s).OnFolderChange)(
                                Interface::as_raw(s),
                                Interface::as_raw(&me),
                            )
                        };
                        if has_controls {
                            let _ = unsafe {
                                (Interface::vtable(s).OnTypeChange)(
                                    Interface::as_raw(s),
                                    Interface::as_raw(&me),
                                )
                            };
                        }
                    }
                }
            }
            let mut req = self.request(if has_owner { owner } else { restore_owner });
            if !folder_label.is_empty() {
                crate::log(&format!(
                    "show: app accepts folders too (folder_label={folder_label:?})"
                ));
            }
            req.folder_label = folder_label;
            #[cfg(test)]
            let answer = tests::CANNED.with(|c| c.borrow_mut().take());
            #[cfg(not(test))]
            let answer = crate::ipc::pick(&req, owner, |ev| self.handle_picker_event(ev));
            if has_owner {
                unsafe {
                    let _ = EnableWindow(owner, true);
                    if !restore_owner.is_invalid() && restore_owner != owner {
                        let _ = EnableWindow(restore_owner, true);
                    }
                }
            }
            if !restore_owner.is_invalid() {
                unsafe {
                    if GetForegroundWindow() != restore_owner {
                        let _ = SetForegroundWindow(restore_owner);
                    }
                }
            }
            if let Some(hr) = self.st.borrow_mut().closed_by_host.take() {
                crate::log(&format!("show: closed by host ({hr:?})"));
                return if hr == S_OK { Ok(()) } else { Err(hr.into()) };
            }
            let Some(resp) = answer else {
                crate::log(&format!(
                    "show: no answer from fileshelf ({:?}), falling back to Windows dialog",
                    req.mode
                ));
                return self.show_native(owner);
            };
            match crate::proto::pick_end(Some(&resp), false) {
                crate::proto::PickEnd::Windows => {
                    if resp.windows {
                        crate::log("show: user chose Windows dialog for this app");
                    } else {
                        crate::log("show: empty paths on ok, falling back to Windows dialog");
                    }
                    return self.show_native(owner);
                }
                crate::proto::PickEnd::Cancelled => {
                    crate::log("show: cancelled");
                    return Err(ERROR_CANCELLED.to_hresult().into());
                }
                _ => {}
            }
            crate::log(&format!(
                "show: {:?} picked {} item(s), {} sink(s)",
                req.mode,
                resp.paths.len(),
                self.st.borrow().sinks.len()
            ));
            {
                let mut st = self.st.borrow_mut();
                st.type_index = resp.filter_index.max(1);
                st.file_name = std::path::Path::new(&resp.paths[0])
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                st.result = Some(resp.paths.clone());
            }
            let me: IFileDialog = self.to_interface::<IFileOpenDialog>().cast()?;
            let sinks: Vec<IFileDialogEvents> =
                self.st.borrow().sinks.iter().map(|(_, s)| s.clone()).collect();
            let picked_in = {
                let st = self.st.borrow();
                let first = st
                    .result
                    .as_ref()
                    .and_then(|r| r.first().cloned())
                    .unwrap_or_default();
                if req.mode == Mode::Folder {
                    Some(first)
                } else {
                    std::path::Path::new(&first)
                        .parent()
                        .map(|d| d.to_string_lossy().into_owned())
                }
            };
            if let Some(dir) = picked_in.filter(|d| !d.is_empty())
                && let Ok(item) = item_for(&dir)
            {
                for s in &sinks {
                    let _ = unsafe {
                        (Interface::vtable(s).OnFolderChanging)(
                            Interface::as_raw(s),
                            Interface::as_raw(&me),
                            Interface::as_raw(&item),
                        )
                    };
                }
            }
            let mut refused = false;
            for s in sinks {
                let ok = || unsafe {
                    (Interface::vtable(&s).OnFileOk)(Interface::as_raw(&s), Interface::as_raw(&me))
                };
                let mut hr = ok();
                if hr == S_FALSE {
                    std::thread::sleep(std::time::Duration::from_millis(SECOND_OFFER_MS));
                    hr = ok();
                }
                if hr == S_FALSE {
                    crate::log("show: app refused choice in OnFileOk (S_FALSE)");
                    refused = true;
                    break;
                }
            }
            if crate::proto::pick_end(Some(&resp), refused) == crate::proto::PickEnd::Refused {
                self.st.borrow_mut().result = None;
                crate::log("show: app refused pick, falling back to Windows dialog");
                return self.show_native(owner);
            }
            Ok(())
        }
    }

    impl Dialog {
        /// Marks `owner` with `Fileshelf.DirectPicker` while Windows' native dialog is shown so
        /// Fileshelf's out-of-process `#32770` fallback catcher leaves bypassed dialogs alone.
        fn show_native(&self, owner: HWND) -> Result<()> {
            use windows::Win32::Foundation::HANDLE;
            use windows::Win32::UI::WindowsAndMessaging::{RemovePropW, SetPropW};
            use windows::core::w;

            struct DirectGuard(HWND, bool);
            impl Drop for DirectGuard {
                fn drop(&mut self) {
                    if self.1 {
                        unsafe {
                            let _ = RemovePropW(self.0, w!("Fileshelf.DirectPicker"));
                        }
                    }
                }
            }

            let marked = !owner.is_invalid()
                && unsafe {
                    SetPropW(owner, w!("Fileshelf.DirectPicker"), Some(HANDLE(owner.0))).is_ok()
                };
            let _guard = DirectGuard(owner, marked);
            unsafe { self.real.Show(Some(owner)) }
        }
    }

    impl windows::Win32::System::Ole::IOleWindow_Impl for Dialog_Impl {
        fn GetWindow(&self) -> Result<HWND> {
            trace("GetWindow");
            if let Some(h) = self.st.borrow().showing_owner {
                return Ok(HWND(h as *mut c_void));
            }
            unsafe {
                self.real
                    .cast::<windows::Win32::System::Ole::IOleWindow>()?
                    .GetWindow()
            }
        }
        fn ContextSensitiveHelp(&self, enter: WBOOL) -> Result<()> {
            trace("ContextSensitiveHelp");
            unsafe {
                self.real
                    .cast::<windows::Win32::System::Ole::IOleWindow>()?
                    .ContextSensitiveHelp(enter.as_bool())
            }
        }
    }

    impl IFileDialog2_Impl for Dialog_Impl {
        fn SetCancelButtonLabel(&self, label: &PCWSTR) -> Result<()> {
            trace("SetCancelButtonLabel");
            unsafe { self.real.cast::<IFileDialog2>()?.SetCancelButtonLabel(*label) }
        }
        fn SetNavigationRoot(&self, psi: Ref<IShellItem>) -> Result<()> {
            trace("SetNavigationRoot");
            unsafe { self.real.cast::<IFileDialog2>()?.SetNavigationRoot(psi.ok()?) }
        }
    }

    impl windows::Win32::System::Ole::IObjectWithSite_Impl for Dialog_Impl {
        fn SetSite(&self, site: Ref<IUnknown>) -> Result<()> {
            trace("SetSite");
            unsafe {
                self.real
                    .cast::<windows::Win32::System::Ole::IObjectWithSite>()?
                    .SetSite(site.as_ref())
            }
        }
        fn GetSite(&self, iid: *const GUID, out: *mut *mut c_void) -> Result<()> {
            trace("GetSite");
            let site = self
                .real
                .cast::<windows::Win32::System::Ole::IObjectWithSite>()?;
            unsafe { (Interface::vtable(&site).GetSite)(Interface::as_raw(&site), iid, out).ok() }
        }
    }

    impl IFileDialog_Impl for Dialog_Impl {
        fn SetFileTypes(&self, n: u32, specs: *const COMDLG_FILTERSPEC) -> Result<()> {
            trace("SetFileTypes");
            if specs.is_null() {
                return Err(E_POINTER.into());
            }
            let specs = unsafe { std::slice::from_raw_parts(specs, n as usize) };
            self.st.borrow_mut().filters = specs
                .iter()
                .map(|s| Filter {
                    name: wstr(&s.pszName),
                    spec: wstr(&s.pszSpec),
                })
                .collect();
            unsafe { self.real.SetFileTypes(specs) }
        }
        fn SetFileTypeIndex(&self, i: u32) -> Result<()> {
            trace("SetFileTypeIndex");
            {   let mut st = self.st.borrow_mut();
                st.type_index = i;
                if st.showing_owner.is_some() {
                    st.type_index_dirty = true;
                }
            }
            unsafe { self.real.SetFileTypeIndex(i) }
        }
        fn GetFileTypeIndex(&self) -> Result<u32> {
            trace("GetFileTypeIndex");
            if self.st.borrow().is_live() {
                return Ok(self.st.borrow().type_index);
            }
            unsafe { self.real.GetFileTypeIndex() }
        }
        fn Advise(&self, sink: Ref<IFileDialogEvents>) -> Result<u32> {
            trace("Advise");
            let s = sink.ok()?;
            let me = self.to_interface::<IFileOpenDialog>().cast::<IFileDialog>()?;
            let me_custom = self.to_interface::<IFileDialogCustomize>();
            let relay: IFileDialogEvents = Relay {
                app: s.clone(),
                me: me.as_raw(),
                me_custom: me_custom.as_raw(),
            }
            .into();
            let cookie = unsafe { self.real.Advise(&relay)? };
            self.st.borrow_mut().sinks.push((cookie, s.clone()));
            Ok(cookie)
        }
        fn Unadvise(&self, cookie: u32) -> Result<()> {
            trace("Unadvise");
            self.st.borrow_mut().sinks.retain(|(c, _)| *c != cookie);
            unsafe { self.real.Unadvise(cookie) }
        }
        fn SetOptions(&self, fos: FILEOPENDIALOGOPTIONS) -> Result<()> {
            trace("SetOptions");
            self.st.borrow_mut().options = fos;
            unsafe { self.real.SetOptions(fos) }
        }
        fn GetOptions(&self) -> Result<FILEOPENDIALOGOPTIONS> {
            trace("GetOptions");
            unsafe { self.real.GetOptions() }
        }
        fn SetDefaultFolder(&self, psi: Ref<IShellItem>) -> Result<()> {
            trace("SetDefaultFolder");
            let i = psi.ok()?;
            self.st.borrow_mut().default_folder = item_path(i);
            unsafe { self.real.SetDefaultFolder(i) }
        }
        fn SetFolder(&self, psi: Ref<IShellItem>) -> Result<()> {
            trace("SetFolder");
            let i = psi.ok()?;
            self.st.borrow_mut().folder = item_path(i);
            unsafe { self.real.SetFolder(i) }
        }
        fn GetFolder(&self) -> Result<IShellItem> {
            trace("GetFolder");
            if let Some(first) = self.first_picked() {
                if let Some(dir) = std::path::Path::new(&first).parent() {
                    return item_for(&dir.to_string_lossy());
                }
            }
            unsafe { self.real.GetFolder() }
        }
        fn GetCurrentSelection(&self) -> Result<IShellItem> {
            trace("GetCurrentSelection");
            let probe = self.st.borrow().probe.clone();
            if let Some(p) = probe {
                return item_for(&p);
            }
            if let Some(first) = self.first_picked() {
                return item_for(&first);
            }
            unsafe { self.real.GetCurrentSelection() }
        }
        fn SetFileName(&self, name: &PCWSTR) -> Result<()> {
            trace("SetFileName");
            {   let mut st = self.st.borrow_mut();
                st.file_name = wstr(name);
                if st.showing_owner.is_some() {
                    st.file_name_dirty = true;
                }
            }
            unsafe { self.real.SetFileName(*name) }
        }
        fn GetFileName(&self) -> Result<PWSTR> {
            trace("GetFileName");
            if self.st.borrow().probe.is_some() || self.st.borrow().result.is_some() {
                return co_string(&self.st.borrow().file_name);
            }
            unsafe { self.real.GetFileName() }
        }
        fn SetTitle(&self, title: &PCWSTR) -> Result<()> {
            trace("SetTitle");
            self.st.borrow_mut().title = wstr(title);
            unsafe { self.real.SetTitle(*title) }
        }
        fn SetOkButtonLabel(&self, text: &PCWSTR) -> Result<()> {
            trace("SetOkButtonLabel");
            self.st.borrow_mut().ok_label = wstr(text);
            unsafe { self.real.SetOkButtonLabel(*text) }
        }
        fn SetFileNameLabel(&self, label: &PCWSTR) -> Result<()> {
            trace("SetFileNameLabel");
            unsafe { self.real.SetFileNameLabel(*label) }
        }
        fn GetResult(&self) -> Result<IShellItem> {
            trace("GetResult");
            if let Some(first) = self.first_picked() {
                return item_for(&first);
            }
            unsafe { self.real.GetResult() }
        }
        fn AddPlace(&self, psi: Ref<IShellItem>, fdap: FDAP) -> Result<()> {
            trace("AddPlace");
            unsafe { self.real.AddPlace(psi.ok()?, fdap) }
        }
        fn SetDefaultExtension(&self, ext: &PCWSTR) -> Result<()> {
            trace("SetDefaultExtension");
            self.st.borrow_mut().default_ext = wstr(ext);
            unsafe { self.real.SetDefaultExtension(*ext) }
        }
        fn Close(&self, hr: HRESULT) -> Result<()> {
            trace("Close");
            if self.st.borrow().showing_owner.is_some() {
                self.st.borrow_mut().closed_by_host = Some(hr);
                return Ok(());
            }
            unsafe { self.real.Close(hr) }
        }
        fn SetClientGuid(&self, guid: *const GUID) -> Result<()> {
            trace("SetClientGuid");
            if guid.is_null() {
                return Err(E_POINTER.into());
            }
            unsafe { self.real.SetClientGuid(&*guid) }
        }
        fn ClearClientData(&self) -> Result<()> {
            trace("ClearClientData");
            unsafe { self.real.ClearClientData() }
        }
        fn SetFilter(&self, filter: Ref<IShellItemFilter>) -> Result<()> {
            trace("SetFilter");
            unsafe { self.real.SetFilter(filter.ok()?) }
        }
    }

    impl IFileOpenDialog_Impl for Dialog_Impl {
        fn GetResults(&self) -> Result<IShellItemArray> {
            trace("GetResults");
            if let Some(r) = self.picked() {
                return items_for(&r);
            }
            unsafe { self.real.cast::<IFileOpenDialog>()?.GetResults() }
        }
        fn GetSelectedItems(&self) -> Result<IShellItemArray> {
            trace("GetSelectedItems");
            if let Some(r) = self.picked() {
                return items_for(&r);
            }
            unsafe { self.real.cast::<IFileOpenDialog>()?.GetSelectedItems() }
        }
    }

    impl IFileSaveDialog_Impl for Dialog_Impl {
        fn SetSaveAsItem(&self, psi: Ref<IShellItem>) -> Result<()> {
            trace("SetSaveAsItem");
            let i = psi.ok()?;
            if let Some(p) = item_path(i) {
                let path = std::path::Path::new(&p);
                let mut st = self.st.borrow_mut();
                st.folder = path.parent().map(|d| d.to_string_lossy().into_owned());
                st.file_name = path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
            }
            unsafe { self.real.cast::<IFileSaveDialog>()?.SetSaveAsItem(i) }
        }
        fn SetProperties(&self, store: Ref<IPropertyStore>) -> Result<()> {
            trace("SetProperties");
            let s = store.ok()?;
            self.st.borrow_mut().properties = Some(s.clone());
            unsafe { self.real.cast::<IFileSaveDialog>()?.SetProperties(s) }
        }
        fn SetCollectedProperties(
            &self,
            list: Ref<IPropertyDescriptionList>,
            append_default: WBOOL,
        ) -> Result<()> {
            trace("SetCollectedProperties");
            unsafe {
                self.real
                    .cast::<IFileSaveDialog>()?
                    .SetCollectedProperties(list.ok()?, append_default.as_bool())
            }
        }
        fn GetProperties(&self) -> Result<IPropertyStore> {
            trace("GetProperties");
            if self.st.borrow().result.is_some() {
                if let Some(s) = self.st.borrow().properties.clone() {
                    return Ok(s);
                }
                let mut p: *mut c_void = std::ptr::null_mut();
                unsafe {
                    windows::Win32::UI::Shell::PropertiesSystem::PSCreateMemoryPropertyStore(
                        &IPropertyStore::IID,
                        &mut p,
                    )?
                };
                return Ok(unsafe { IPropertyStore::from_raw(p) });
            }
            unsafe { self.real.cast::<IFileSaveDialog>()?.GetProperties() }
        }
        fn ApplyProperties(
            &self,
            psi: Ref<IShellItem>,
            store: Ref<IPropertyStore>,
            hwnd: HWND,
            sink: Ref<IFileOperationProgressSink>,
        ) -> Result<()> {
            trace("ApplyProperties");
            unsafe {
                self.real
                    .cast::<IFileSaveDialog>()?
                    .ApplyProperties(psi.ok()?, store.ok()?, hwnd, sink.as_ref())
            }
        }
    }

    #[implement(IFileDialogEvents, IFileDialogControlEvents)]
    struct Relay {
        app: IFileDialogEvents,
        me: *mut c_void,
        me_custom: *mut c_void,
    }

    fn pass(hr: HRESULT) -> Result<()> {
        if hr == S_OK {
            Ok(())
        } else {
            Err(windows::core::Error::from_hresult(hr))
        }
    }

    impl IFileDialogEvents_Impl for Relay_Impl {
        fn OnFileOk(&self, _: Ref<IFileDialog>) -> Result<()> {
            pass(unsafe {
                (Interface::vtable(&self.app).OnFileOk)(Interface::as_raw(&self.app), self.me)
            })
        }
        fn OnFolderChanging(&self, _: Ref<IFileDialog>, folder: Ref<IShellItem>) -> Result<()> {
            let f = folder.as_ref().map_or(std::ptr::null_mut(), Interface::as_raw);
            pass(unsafe {
                (Interface::vtable(&self.app).OnFolderChanging)(
                    Interface::as_raw(&self.app),
                    self.me,
                    f,
                )
            })
        }
        fn OnFolderChange(&self, _: Ref<IFileDialog>) -> Result<()> {
            pass(unsafe {
                (Interface::vtable(&self.app).OnFolderChange)(Interface::as_raw(&self.app), self.me)
            })
        }
        fn OnSelectionChange(&self, _: Ref<IFileDialog>) -> Result<()> {
            pass(unsafe {
                (Interface::vtable(&self.app).OnSelectionChange)(
                    Interface::as_raw(&self.app),
                    self.me,
                )
            })
        }
        fn OnShareViolation(
            &self,
            _: Ref<IFileDialog>,
            item: Ref<IShellItem>,
        ) -> Result<FDE_SHAREVIOLATION_RESPONSE> {
            let i = item.as_ref().map_or(std::ptr::null_mut(), Interface::as_raw);
            let mut r = FDE_SHAREVIOLATION_RESPONSE::default();
            pass(unsafe {
                (Interface::vtable(&self.app).OnShareViolation)(
                    Interface::as_raw(&self.app),
                    self.me,
                    i,
                    &mut r,
                )
            })
            .map(|_| r)
        }
        fn OnTypeChange(&self, _: Ref<IFileDialog>) -> Result<()> {
            pass(unsafe {
                (Interface::vtable(&self.app).OnTypeChange)(Interface::as_raw(&self.app), self.me)
            })
        }
        fn OnOverwrite(
            &self,
            _: Ref<IFileDialog>,
            item: Ref<IShellItem>,
        ) -> Result<FDE_OVERWRITE_RESPONSE> {
            let i = item.as_ref().map_or(std::ptr::null_mut(), Interface::as_raw);
            let mut r = FDE_OVERWRITE_RESPONSE::default();
            pass(unsafe {
                (Interface::vtable(&self.app).OnOverwrite)(
                    Interface::as_raw(&self.app),
                    self.me,
                    i,
                    &mut r,
                )
            })
            .map(|_| r)
        }
    }

    impl IFileDialogControlEvents_Impl for Relay_Impl {
        fn OnItemSelected(&self, _: Ref<IFileDialogCustomize>, id: u32, item: u32) -> Result<()> {
            let c: IFileDialogControlEvents = self
                .app
                .cast()
                .map_err(|_| windows::core::Error::from(windows::Win32::Foundation::E_NOTIMPL))?;
            pass(unsafe {
                (Interface::vtable(&c).OnItemSelected)(
                    Interface::as_raw(&c),
                    self.me_custom,
                    id,
                    item,
                )
            })
        }
        fn OnButtonClicked(&self, _: Ref<IFileDialogCustomize>, id: u32) -> Result<()> {
            let c: IFileDialogControlEvents = self
                .app
                .cast()
                .map_err(|_| windows::core::Error::from(windows::Win32::Foundation::E_NOTIMPL))?;
            pass(unsafe {
                (Interface::vtable(&c).OnButtonClicked)(Interface::as_raw(&c), self.me_custom, id)
            })
        }
        fn OnCheckButtonToggled(
            &self,
            _: Ref<IFileDialogCustomize>,
            id: u32,
            checked: WBOOL,
        ) -> Result<()> {
            let c: IFileDialogControlEvents = self
                .app
                .cast()
                .map_err(|_| windows::core::Error::from(windows::Win32::Foundation::E_NOTIMPL))?;
            pass(unsafe {
                (Interface::vtable(&c).OnCheckButtonToggled)(
                    Interface::as_raw(&c),
                    self.me_custom,
                    id,
                    checked,
                )
            })
        }
        fn OnControlActivating(&self, _: Ref<IFileDialogCustomize>, id: u32) -> Result<()> {
            let c: IFileDialogControlEvents = self
                .app
                .cast()
                .map_err(|_| windows::core::Error::from(windows::Win32::Foundation::E_NOTIMPL))?;
            pass(unsafe {
                (Interface::vtable(&c).OnControlActivating)(
                    Interface::as_raw(&c),
                    self.me_custom,
                    id,
                )
            })
        }
    }

    macro_rules! custom {
        ($self:ident, $unsupported:expr, $call:expr) => {{
            if $unsupported {
                $self.st.borrow_mut().unsupported_custom = true;
            }
            let c: IFileDialogCustomize = $self.real.cast()?;
            #[allow(unused_unsafe)]
            unsafe {
                $call(c)
            }
        }};
    }

    fn items_mut(ctrl: &mut CustomControl) -> Option<&mut Vec<CustomItem>> {
        match &mut ctrl.kind {
            CustomControlKind::ComboBox { items, .. }
            | CustomControlKind::RadioButtonList { items, .. }
            | CustomControlKind::Menu { items } => Some(items),
            _ => None,
        }
    }

    fn items_ref(ctrl: &CustomControl) -> Option<&[CustomItem]> {
        match &ctrl.kind {
            CustomControlKind::ComboBox { items, .. }
            | CustomControlKind::RadioButtonList { items, .. }
            | CustomControlKind::Menu { items } => Some(items),
            _ => None,
        }
    }

    impl IFileDialogCustomize_Impl for Dialog_Impl {
        fn EnableOpenDropDown(&self, id: u32) -> Result<()> {
            trace(&format!("Customize::EnableOpenDropDown({id})"));
            custom!(self, true, |c: IFileDialogCustomize| c.EnableOpenDropDown(id))
        }
        fn AddMenu(&self, id: u32, label: &PCWSTR) -> Result<()> {
            let lbl = wstr(label);
            trace(&format!("Customize::AddMenu({id}, {lbl:?})"));
            self.st.borrow_mut().add_control(CustomControl {
                id,
                label: lbl,
                enabled: true,
                visible: true,
                kind: CustomControlKind::Menu { items: Vec::new() },
            });
            custom!(self, false, |c: IFileDialogCustomize| c.AddMenu(id, *label))
        }
        fn AddPushButton(&self, id: u32, label: &PCWSTR) -> Result<()> {
            let lbl = wstr(label);
            trace(&format!("Customize::AddPushButton({id}, {lbl:?})"));
            self.st.borrow_mut().add_control(CustomControl {
                id,
                label: lbl,
                enabled: true,
                visible: true,
                kind: CustomControlKind::PushButton,
            });
            custom!(self, false, |c: IFileDialogCustomize| c.AddPushButton(id, *label))
        }
        fn AddComboBox(&self, id: u32) -> Result<()> {
            trace(&format!("Customize::AddComboBox({id})"));
            self.st.borrow_mut().add_control(CustomControl {
                id,
                label: String::new(),
                enabled: true,
                visible: true,
                kind: CustomControlKind::ComboBox {
                    items: Vec::new(),
                    selected: None,
                },
            });
            custom!(self, false, |c: IFileDialogCustomize| c.AddComboBox(id))
        }
        fn AddRadioButtonList(&self, id: u32) -> Result<()> {
            trace(&format!("Customize::AddRadioButtonList({id})"));
            self.st.borrow_mut().add_control(CustomControl {
                id,
                label: String::new(),
                enabled: true,
                visible: true,
                kind: CustomControlKind::RadioButtonList {
                    items: Vec::new(),
                    selected: None,
                },
            });
            custom!(self, false, |c: IFileDialogCustomize| c.AddRadioButtonList(id))
        }
        fn AddCheckButton(&self, id: u32, label: &PCWSTR, checked: WBOOL) -> Result<()> {
            let lbl = wstr(label);
            let chk = checked.as_bool();
            trace(&format!("Customize::AddCheckButton({id}, {lbl:?}, {chk})"));
            self.st.borrow_mut().add_control(CustomControl {
                id,
                label: lbl,
                enabled: true,
                visible: true,
                kind: CustomControlKind::CheckButton { checked: chk },
            });
            custom!(self, false, |c: IFileDialogCustomize| {
                c.AddCheckButton(id, *label, chk)
            })
        }
        fn AddEditBox(&self, id: u32, text: &PCWSTR) -> Result<()> {
            let txt = wstr(text);
            trace(&format!("Customize::AddEditBox({id}, {txt:?})"));
            self.st.borrow_mut().add_control(CustomControl {
                id,
                label: String::new(),
                enabled: true,
                visible: true,
                kind: CustomControlKind::EditBox { text: txt },
            });
            custom!(self, false, |c: IFileDialogCustomize| c.AddEditBox(id, *text))
        }
        fn AddSeparator(&self, id: u32) -> Result<()> {
            trace(&format!("Customize::AddSeparator({id})"));
            self.st.borrow_mut().add_control(CustomControl {
                id,
                label: String::new(),
                enabled: true,
                visible: true,
                kind: CustomControlKind::Separator,
            });
            custom!(self, false, |c: IFileDialogCustomize| c.AddSeparator(id))
        }
        fn AddText(&self, id: u32, text: &PCWSTR) -> Result<()> {
            let txt = wstr(text);
            trace(&format!("Customize::AddText({id}, {txt:?})"));
            self.st.borrow_mut().add_control(CustomControl {
                id,
                label: txt,
                enabled: true,
                visible: true,
                kind: CustomControlKind::Text,
            });
            custom!(self, false, |c: IFileDialogCustomize| c.AddText(id, *text))
        }
        fn SetControlLabel(&self, id: u32, label: &PCWSTR) -> Result<()> {
            let lbl = wstr(label);
            trace(&format!("Customize::SetControlLabel({id}, {lbl:?})"));
            if let Some(c) = self.st.borrow_mut().find_control_mut(id) {
                c.label = lbl;
            }
            custom!(self, false, |c: IFileDialogCustomize| c.SetControlLabel(id, *label))
        }
        fn GetControlState(&self, id: u32) -> Result<CDCONTROLSTATEF> {
            trace(&format!("Customize::GetControlState({id})"));
            {   let st = self.st.borrow();
                if st.is_live()
                    && let Some(c) = st.find_control(id)
                {
                    return Ok(state_flags(c.enabled, c.visible));
                }
            }
            custom!(self, false, |c: IFileDialogCustomize| c.GetControlState(id))
        }
        fn SetControlState(&self, id: u32, state: CDCONTROLSTATEF) -> Result<()> {
            trace(&format!("Customize::SetControlState({id}, {:?})", state.0));
            let (enabled, visible) = from_state_flags(state);
            if let Some(c) = self.st.borrow_mut().find_control_mut(id) {
                c.enabled = enabled;
                c.visible = visible;
            }
            custom!(self, false, |c: IFileDialogCustomize| c.SetControlState(id, state))
        }
        fn GetEditBoxText(&self, id: u32) -> Result<*mut u16> {
            trace(&format!("Customize::GetEditBoxText({id})"));
            {   let st = self.st.borrow();
                if st.is_live()
                    && let Some(c) = st.find_control(id)
                    && let CustomControlKind::EditBox { text } = &c.kind
                {
                    return co_string(text).map(|p| p.0);
                }
            }
            custom!(self, false, |c: IFileDialogCustomize| c.GetEditBoxText(id))
        }
        fn SetEditBoxText(&self, id: u32, text: &PCWSTR) -> Result<()> {
            let txt = wstr(text);
            trace(&format!("Customize::SetEditBoxText({id}, {txt:?})"));
            if let Some(c) = self.st.borrow_mut().find_control_mut(id)
                && let CustomControlKind::EditBox { text: ref mut cur } = c.kind
            {
                *cur = txt;
            }
            custom!(self, false, |c: IFileDialogCustomize| c.SetEditBoxText(id, *text))
        }
        fn GetCheckButtonState(&self, id: u32) -> Result<WBOOL> {
            trace(&format!("Customize::GetCheckButtonState({id})"));
            {   let st = self.st.borrow();
                if st.is_live()
                    && let Some(c) = st.find_control(id)
                    && let CustomControlKind::CheckButton { checked } = c.kind
                {
                    return Ok(WBOOL::from(checked));
                }
            }
            custom!(self, false, |c: IFileDialogCustomize| c.GetCheckButtonState(id))
        }
        fn SetCheckButtonState(&self, id: u32, checked: WBOOL) -> Result<()> {
            let chk = checked.as_bool();
            trace(&format!("Customize::SetCheckButtonState({id}, {chk})"));
            if let Some(c) = self.st.borrow_mut().find_control_mut(id)
                && let CustomControlKind::CheckButton { checked: ref mut cur } = c.kind
            {
                *cur = chk;
            }
            custom!(self, false, |c: IFileDialogCustomize| {
                c.SetCheckButtonState(id, chk)
            })
        }
        fn AddControlItem(&self, id: u32, item: u32, label: &PCWSTR) -> Result<()> {
            let lbl = wstr(label);
            trace(&format!("Customize::AddControlItem({id}, {item}, {lbl:?})"));
            if let Some(c) = self.st.borrow_mut().find_control_mut(id)
                && let Some(items) = items_mut(c)
            {
                items.push(CustomItem {
                    id: item,
                    label: lbl,
                    enabled: true,
                    visible: true,
                });
            }
            custom!(self, false, |c: IFileDialogCustomize| {
                c.AddControlItem(id, item, *label)
            })
        }
        fn RemoveControlItem(&self, id: u32, item: u32) -> Result<()> {
            trace(&format!("Customize::RemoveControlItem({id}, {item})"));
            if let Some(c) = self.st.borrow_mut().find_control_mut(id)
                && let Some(items) = items_mut(c)
            {
                items.retain(|it| it.id != item);
            }
            custom!(self, false, |c: IFileDialogCustomize| {
                c.RemoveControlItem(id, item)
            })
        }
        fn RemoveAllControlItems(&self, id: u32) -> Result<()> {
            trace(&format!("Customize::RemoveAllControlItems({id})"));
            if let Some(c) = self.st.borrow_mut().find_control_mut(id) {
                if let Some(items) = items_mut(c) {
                    items.clear();
                }
                match &mut c.kind {
                    CustomControlKind::ComboBox { selected, .. }
                    | CustomControlKind::RadioButtonList { selected, .. } => {
                        *selected = None;
                    }
                    _ => {}
                }
            }
            custom!(self, false, |c: IFileDialogCustomize| {
                c.RemoveAllControlItems(id)
            })
        }
        fn GetControlItemState(&self, id: u32, item: u32) -> Result<CDCONTROLSTATEF> {
            trace(&format!("Customize::GetControlItemState({id}, {item})"));
            {   let st = self.st.borrow();
                if st.is_live()
                    && let Some(c) = st.find_control(id)
                    && let Some(items) = items_ref(c)
                    && let Some(it) = items.iter().find(|it| it.id == item)
                {
                    return Ok(state_flags(it.enabled, it.visible));
                }
            }
            custom!(self, false, |c: IFileDialogCustomize| {
                c.GetControlItemState(id, item)
            })
        }
        fn SetControlItemState(
            &self,
            id: u32,
            item: u32,
            state: CDCONTROLSTATEF,
        ) -> Result<()> {
            trace(&format!(
                "Customize::SetControlItemState({id}, {item}, {:?})",
                state.0
            ));
            let (enabled, visible) = from_state_flags(state);
            if let Some(c) = self.st.borrow_mut().find_control_mut(id)
                && let Some(items) = items_mut(c)
                && let Some(it) = items.iter_mut().find(|it| it.id == item)
            {
                it.enabled = enabled;
                it.visible = visible;
            }
            custom!(self, false, |c: IFileDialogCustomize| {
                c.SetControlItemState(id, item, state)
            })
        }
        fn GetSelectedControlItem(&self, id: u32) -> Result<u32> {
            trace(&format!("Customize::GetSelectedControlItem({id})"));
            {   let st = self.st.borrow();
                if st.is_live()
                    && let Some(c) = st.find_control(id)
                {
                    match &c.kind {
                        CustomControlKind::ComboBox { selected: Some(s), .. }
                        | CustomControlKind::RadioButtonList { selected: Some(s), .. } => {
                            return Ok(*s);
                        }
                        _ => {}
                    }
                }
            }
            custom!(self, false, |c: IFileDialogCustomize| {
                c.GetSelectedControlItem(id)
            })
        }
        fn SetSelectedControlItem(&self, id: u32, item: u32) -> Result<()> {
            trace(&format!("Customize::SetSelectedControlItem({id}, {item})"));
            if let Some(c) = self.st.borrow_mut().find_control_mut(id) {
                match &mut c.kind {
                    CustomControlKind::ComboBox { selected, .. }
                    | CustomControlKind::RadioButtonList { selected, .. } => {
                        *selected = Some(item);
                    }
                    _ => {}
                }
            }
            custom!(self, false, |c: IFileDialogCustomize| {
                c.SetSelectedControlItem(id, item)
            })
        }
        fn StartVisualGroup(&self, id: u32, label: &PCWSTR) -> Result<()> {
            let lbl = wstr(label);
            trace(&format!("Customize::StartVisualGroup({id}, {lbl:?})"));
            {   let mut st = self.st.borrow_mut();
                st.add_control(CustomControl {
                    id,
                    label: lbl,
                    enabled: true,
                    visible: true,
                    kind: CustomControlKind::VisualGroup {
                        children: Vec::new(),
                    },
                });
                st.open_group_id = Some(id);
            }
            custom!(self, false, |c: IFileDialogCustomize| {
                c.StartVisualGroup(id, *label)
            })
        }
        fn EndVisualGroup(&self) -> Result<()> {
            trace("Customize::EndVisualGroup");
            self.st.borrow_mut().open_group_id = None;
            custom!(self, false, |c: IFileDialogCustomize| c.EndVisualGroup())
        }
        fn MakeProminent(&self, id: u32) -> Result<()> {
            trace(&format!("Customize::MakeProminent({id})"));
            custom!(self, false, |c: IFileDialogCustomize| c.MakeProminent(id))
        }
        fn SetControlItemText(&self, id: u32, item: u32, label: &PCWSTR) -> Result<()> {
            let lbl = wstr(label);
            trace(&format!("Customize::SetControlItemText({id}, {item}, {lbl:?})"));
            if let Some(c) = self.st.borrow_mut().find_control_mut(id)
                && let Some(items) = items_mut(c)
                && let Some(it) = items.iter_mut().find(|it| it.id == item)
            {
                it.label = lbl;
            }
            custom!(self, false, |c: IFileDialogCustomize| {
                c.SetControlItemText(id, item, *label)
            })
        }
    }

    /// Apps that always keep Windows' own unwrapped dialog object (Win11 24H2 safety list).
    const UNTOUCHED: [&str; 5] = [
        "PickerHost.exe",
        "SLDWORKS.exe",
        "WindowsTerminal.exe",
        "dia.exe",
        "reaper.exe",
    ];

    /// Third-party hook DLLs that conflict with wrapped dialogs (Sangfor DLP).
    const HOOKED_BY: [PCWSTR; 2] = [w!("SecurityEv_x64.dll"), w!("SecurityEv.dll")];

    /// Windows shell processes that must never be wrapped.
    const SHELL: [&str; 12] = [
        "explorer.exe",
        "sihost.exe",
        "ShellExperienceHost.exe",
        "StartMenuExperienceHost.exe",
        "ShellHost.exe",
        "SearchHost.exe",
        "SearchApp.exe",
        "TextInputHost.exe",
        "ApplicationFrameHost.exe",
        "RuntimeBroker.exe",
        "LockApp.exe",
        "taskhostw.exe",
    ];

    fn is_shell(exe: &str) -> bool {
        SHELL.iter().any(|s| exe.eq_ignore_ascii_case(s))
    }

    fn hooked_by() -> Option<String> {
        HOOKED_BY
            .iter()
            .find(|m| unsafe { GetModuleHandleW(**m) }.is_ok())
            .map(|m| wstr(m))
    }

    #[implement(IClassFactory)]
    struct Factory {
        save: bool,
    }

    impl IClassFactory_Impl for Factory_Impl {
        fn CreateInstance(
            &self,
            outer: Ref<IUnknown>,
            iid: *const GUID,
            object: *mut *mut c_void,
        ) -> Result<()> {
            if object.is_null() || iid.is_null() {
                return Err(E_POINTER.into());
            }
            unsafe { *object = std::ptr::null_mut() };
            if outer.is_some() {
                return Err(CLASS_E_NOAGGREGATION.into());
            }
            let exe = exe_name();
            let listed = || {
                crate::proto::windows_apps_path()
                    .and_then(|p| std::fs::read_to_string(p).ok())
                    .is_some_and(|t| crate::proto::windows_app_listed(&t, &exe))
            };
            let env_bypass = || {
                crate::env_bypass_enabled(std::env::var("FE_WINDOWS_DIALOG").ok().as_deref())
            };
            if let Some(app) = UNTOUCHED
                .iter()
                .copied()
                .find(|a| exe.eq_ignore_ascii_case(a))
                .or_else(|| env_bypass().then_some("FE_WINDOWS_DIALOG"))
                .or_else(|| listed().then_some("listed by the user"))
            {
                crate::log(&format!("create: {app}, Windows dialog"));
                let real = real_dialog(if self.save {
                    &FileSaveDialog
                } else {
                    &FileOpenDialog
                })?;
                return unsafe { real.query(iid, object).ok() };
            }
            let unk = make(self.save)?;
            unsafe { unk.query(iid, object).ok() }
        }
        fn LockServer(&self, _lock: WBOOL) -> Result<()> {
            Ok(())
        }
    }

    /// COM entry point for `CLSID_FileOpenDialog` and `CLSID_FileSaveDialog`.
    ///
    /// # Safety
    /// Called by COM with valid pointers.
    #[unsafe(no_mangle)]
    pub unsafe extern "system" fn DllGetClassObject(
        clsid: *const GUID,
        iid: *const GUID,
        out: *mut *mut c_void,
    ) -> HRESULT {
        if clsid.is_null() || iid.is_null() || out.is_null() {
            return E_POINTER;
        }
        unsafe { *out = std::ptr::null_mut() };
        let save = match unsafe { *clsid } {
            c if c == FileOpenDialog => false,
            c if c == FileSaveDialog => true,
            _ => return CLASS_E_CLASSNOTAVAILABLE,
        };
        if is_shell(&exe_name()) {
            return match comdlg32_class_object() {
                Ok(f) => unsafe { f(clsid, iid, out) },
                Err(e) => e.code(),
            };
        }
        if let Some(m) = hooked_by() {
            crate::log(&format!("create: {m} is loaded, Windows dialog class"));
            return match comdlg32_class_object() {
                Ok(f) => unsafe { f(clsid, iid, out) },
                Err(e) => e.code(),
            };
        }
        let f: IClassFactory = Factory { save }.into();
        unsafe { f.query(iid, out) }
    }

    #[unsafe(no_mangle)]
    pub extern "system" fn DllCanUnloadNow() -> HRESULT {
        S_FALSE
    }

    #[cfg(test)]
    pub(super) mod tests {
        use super::*;
        use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};

        thread_local! {
            pub static CANNED: RefCell<Option<crate::proto::Response>> = const { RefCell::new(None) };
        }

        #[test]
        fn dialog_is_not_inspectable_or_agile() {
            const NO: [GUID; 3] = [
                windows::core::IInspectable::IID,
                GUID::from_u128(0x94ea2b94_e9cc_49e0_c0ff_ee64ca8f5b90), // IAgileObject
                GUID::from_u128(0x00000003_0000_0000_c000_000000000046), // IMarshal
            ];
            unsafe {
                let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
                for save in [false, true] {
                    let unk = make(save).unwrap();
                    for iid in NO {
                        let mut p = std::ptr::null_mut();
                        assert_eq!(unk.query(&iid, &mut p), E_NOINTERFACE);
                        assert!(p.is_null());
                    }
                    let dialog: IFileDialog = unk.cast().unwrap();
                    dialog.SetTitle(w!("fe-dialog test")).unwrap();
                    dialog.SetOptions(FOS_NOCHANGEDIR).unwrap();
                    assert!(dialog.GetOptions().unwrap().contains(FOS_NOCHANGEDIR));
                }
            }
        }

        #[test]
        fn picked_items_have_sfgao_filesystem() {
            use windows::Win32::System::SystemServices::{SFGAO_FILESYSTEM, SFGAO_FOLDER};
            let temp = std::env::temp_dir();
            let temp = temp
                .canonicalize()
                .map(|p| std::path::PathBuf::from(p.to_string_lossy().trim_start_matches(r"\\?\")))
                .unwrap_or(temp);
            let dir = temp.join(format!("fe-dialog-items-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            let not_yet = dir.join("new file.txt");
            unsafe {
                let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
                let paths = vec![
                    dir.to_string_lossy().into_owned(),
                    not_yet.to_string_lossy().into_owned(),
                ];
                let arr = items_for(&paths).unwrap();
                assert_eq!(arr.GetCount().unwrap(), 2);
                let folder = arr.GetItemAt(0).unwrap();
                let attrs = folder
                    .GetAttributes(SFGAO_FILESYSTEM | SFGAO_FOLDER)
                    .unwrap();
                assert!(attrs.contains(SFGAO_FILESYSTEM) && attrs.contains(SFGAO_FOLDER));
                let file = arr.GetItemAt(1).unwrap();
                assert!(
                    file.GetAttributes(SFGAO_FILESYSTEM)
                        .unwrap()
                        .contains(SFGAO_FILESYSTEM)
                );
            }
            let _ = std::fs::remove_dir_all(&dir);
        }

        #[test]
        fn shell_processes_are_excluded() {
            for exe in [
                "explorer.exe",
                "EXPLORER.EXE",
                "sihost.exe",
                "StartMenuExperienceHost.exe",
            ] {
                assert!(is_shell(exe));
            }
            for exe in ["notepad.exe", "chrome.exe", "fileshelf.exe", ""] {
                assert!(!is_shell(exe));
            }
        }
    }
}

/// Whether `FE_WINDOWS_DIALOG` enables native Windows dialogs for this process and its children.
pub(crate) fn env_bypass_enabled(val: Option<&str>) -> bool {
    val.map(str::trim).is_some_and(|v| {
        v.eq_ignore_ascii_case("1")
            || v.eq_ignore_ascii_case("true")
            || v.eq_ignore_ascii_case("yes")
            || v.eq_ignore_ascii_case("on")
    })
}

#[cfg(test)]
mod tests {
    use super::env_bypass_enabled;

    #[test]
    fn env_bypass_parses_truthy_values() {
        assert!(env_bypass_enabled(Some("1")));
        assert!(env_bypass_enabled(Some(" true ")));
        assert!(env_bypass_enabled(Some("YES")));
        assert!(env_bypass_enabled(Some("On")));
        assert!(!env_bypass_enabled(None));
        assert!(!env_bypass_enabled(Some("")));
        assert!(!env_bypass_enabled(Some("0")));
        assert!(!env_bypass_enabled(Some("false")));
    }
}

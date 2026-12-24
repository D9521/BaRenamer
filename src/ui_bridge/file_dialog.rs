//! Native Windows 10 modern file & folder picker using Win32 COM (`IFileOpenDialog` / `IFileSaveDialog`).
//! Zero extra heavy crates, zero build scripts, native Explorer experience.

use std::path::PathBuf;

#[cfg(windows)]
#[expect(
    unsafe_code,
    reason = "Windows COM IFileOpenDialog/IFileSaveDialog FFI"
)]
mod imp {
    use std::path::PathBuf;
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoCreateInstance,
        CoInitializeEx, CoTaskMemFree, CoUninitialize,
    };
    use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
    use windows::Win32::UI::Shell::{
        FOS_ALLOWMULTISELECT, FOS_FILEMUSTEXIST, FOS_FORCEFILESYSTEM, FOS_OVERWRITEPROMPT,
        FOS_PATHMUSTEXIST, FOS_PICKFOLDERS, FileOpenDialog, FileSaveDialog, IFileOpenDialog,
        IFileSaveDialog, IShellItem, SIGDN_FILESYSPATH,
    };
    use windows::core::{HSTRING, PCWSTR};

    struct ComGuard(bool);

    impl ComGuard {
        fn init() -> Self {
            // SAFETY: Standard Win32 COM apartment initialization for the calling UI thread.
            let hr =
                unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
            Self(hr.is_ok())
        }
    }

    impl Drop for ComGuard {
        fn drop(&mut self) {
            if self.0 {
                // SAFETY: Paired with successful `CoInitializeEx` on the same thread.
                unsafe { CoUninitialize() };
            }
        }
    }

    fn shell_item_to_path(item: &IShellItem) -> Option<PathBuf> {
        // SAFETY: `GetDisplayName` allocates a CoTaskMem UTF-16 string freed immediately below.
        let pwstr = unsafe { item.GetDisplayName(SIGDN_FILESYSPATH).ok()? };
        let path_str = unsafe { pwstr.to_string().ok() };
        unsafe { CoTaskMemFree(Some(pwstr.0.cast())) };
        path_str.map(PathBuf::from)
    }

    pub fn pick_files(title: &str) -> Option<Vec<PathBuf>> {
        let _com = ComGuard::init();
        // SAFETY: Standard COM instantiation of the Windows Shell `FileOpenDialog`.
        let dialog: IFileOpenDialog =
            unsafe { CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()? };
        let title_h = HSTRING::from(title);
        unsafe {
            drop(dialog.SetTitle(PCWSTR(title_h.as_ptr())));
            if let Ok(opts) = dialog.GetOptions() {
                drop(dialog.SetOptions(
                    opts | FOS_ALLOWMULTISELECT | FOS_FORCEFILESYSTEM | FOS_FILEMUSTEXIST,
                ));
            }
            dialog.Show(None).ok()?;
            let results = dialog.GetResults().ok()?;
            let count = results.GetCount().ok()?;
            let mut out = Vec::with_capacity(count as usize);
            for i in 0..count {
                if let Ok(item) = results.GetItemAt(i)
                    && let Some(p) = shell_item_to_path(&item)
                {
                    out.push(p);
                }
            }
            (!out.is_empty()).then_some(out)
        }
    }

    pub fn pick_folder(title: &str) -> Option<PathBuf> {
        let _com = ComGuard::init();
        // SAFETY: Standard COM instantiation of `FileOpenDialog` in folder-picker mode.
        let dialog: IFileOpenDialog =
            unsafe { CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()? };
        let title_h = HSTRING::from(title);
        unsafe {
            drop(dialog.SetTitle(PCWSTR(title_h.as_ptr())));
            if let Ok(opts) = dialog.GetOptions() {
                drop(
                    dialog.SetOptions(
                        opts | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST,
                    ),
                );
            }
            dialog.Show(None).ok()?;
            let item = dialog.GetResult().ok()?;
            shell_item_to_path(&item)
        }
    }

    pub fn pick_filtered_file(
        title: &str,
        filter_label: &str,
        filter_pattern: &str,
    ) -> Option<PathBuf> {
        let _com = ComGuard::init();
        // SAFETY: Standard COM instantiation of `FileOpenDialog` with caller-supplied file filter.
        let dialog: IFileOpenDialog =
            unsafe { CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()? };
        let title_h = HSTRING::from(title);
        let filter_name = HSTRING::from(filter_label);
        let filter_spec = HSTRING::from(filter_pattern);
        let filters = [COMDLG_FILTERSPEC {
            pszName: PCWSTR(filter_name.as_ptr()),
            pszSpec: PCWSTR(filter_spec.as_ptr()),
        }];
        unsafe {
            drop(dialog.SetTitle(PCWSTR(title_h.as_ptr())));
            drop(dialog.SetFileTypes(&filters));
            if let Ok(opts) = dialog.GetOptions() {
                drop(dialog.SetOptions(opts | FOS_FORCEFILESYSTEM | FOS_FILEMUSTEXIST));
            }
            dialog.Show(None).ok()?;
            let item = dialog.GetResult().ok()?;
            shell_item_to_path(&item)
        }
    }

    pub fn save_filtered_file(
        title: &str,
        default_name: &str,
        default_ext: &str,
        filter_label: &str,
        filter_pattern: &str,
    ) -> Option<PathBuf> {
        let _com = ComGuard::init();
        // SAFETY: Standard COM instantiation of `FileSaveDialog` with caller-supplied file filter.
        let dialog: IFileSaveDialog =
            unsafe { CoCreateInstance(&FileSaveDialog, None, CLSCTX_INPROC_SERVER).ok()? };
        let title_h = HSTRING::from(title);
        let default_h = HSTRING::from(default_name);
        let ext_h = HSTRING::from(default_ext);
        let filter_name = HSTRING::from(filter_label);
        let filter_spec = HSTRING::from(filter_pattern);
        let filters = [COMDLG_FILTERSPEC {
            pszName: PCWSTR(filter_name.as_ptr()),
            pszSpec: PCWSTR(filter_spec.as_ptr()),
        }];
        unsafe {
            drop(dialog.SetTitle(PCWSTR(title_h.as_ptr())));
            drop(dialog.SetFileTypes(&filters));
            drop(dialog.SetDefaultExtension(PCWSTR(ext_h.as_ptr())));
            drop(dialog.SetFileName(PCWSTR(default_h.as_ptr())));
            if let Ok(opts) = dialog.GetOptions() {
                drop(dialog.SetOptions(opts | FOS_FORCEFILESYSTEM | FOS_OVERWRITEPROMPT));
            }
            dialog.Show(None).ok()?;
            let item = dialog.GetResult().ok()?;
            shell_item_to_path(&item)
        }
    }
}

#[cfg(not(windows))]
mod imp {
    use std::path::PathBuf;

    pub fn pick_files(_title: &str) -> Option<Vec<PathBuf>> {
        None
    }
    pub fn pick_folder(_title: &str) -> Option<PathBuf> {
        None
    }
    pub fn pick_filtered_file(
        _title: &str,
        _filter_label: &str,
        _filter_pattern: &str,
    ) -> Option<PathBuf> {
        None
    }
    pub fn save_filtered_file(
        _title: &str,
        _default_name: &str,
        _default_ext: &str,
        _filter_label: &str,
        _filter_pattern: &str,
    ) -> Option<PathBuf> {
        None
    }
}

pub fn pick_files(title: &str) -> Option<Vec<PathBuf>> {
    imp::pick_files(title)
}

pub fn pick_folder(title: &str) -> Option<PathBuf> {
    imp::pick_folder(title)
}

pub fn pick_json_file(title: &str) -> Option<PathBuf> {
    imp::pick_filtered_file(title, "BaRenamer 預設方案 (*.json)", "*.json")
}

pub fn save_json_file(title: &str, default_name: &str) -> Option<PathBuf> {
    imp::save_filtered_file(
        title,
        default_name,
        "json",
        "BaRenamer 預設方案 (*.json)",
        "*.json",
    )
}

pub fn pick_csv_file(title: &str) -> Option<PathBuf> {
    imp::pick_filtered_file(
        title,
        "CSV / TSV 表格檔案 (*.csv;*.tsv;*.txt)",
        "*.csv;*.tsv;*.txt",
    )
}

pub fn save_csv_file(title: &str, default_name: &str) -> Option<PathBuf> {
    imp::save_filtered_file(title, default_name, "csv", "CSV 檔案 (*.csv)", "*.csv")
}

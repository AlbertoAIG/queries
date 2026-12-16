//! Enviar ficheros a la Papelera de reciclaje (se pueden recuperar).

use std::path::Path;

#[cfg(windows)]
mod win {
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;

    // En Windows de 32 bits la estructura está empaquetada a 1 byte (shellapi.h).
    #[cfg_attr(target_arch = "x86", repr(C, packed(1)))]
    #[cfg_attr(not(target_arch = "x86"), repr(C))]
    #[allow(non_snake_case)]
    struct SHFILEOPSTRUCTW {
        hwnd: *mut c_void,
        wFunc: u32,
        pFrom: *const u16,
        pTo: *const u16,
        fFlags: u16,
        fAnyOperationsAborted: i32,
        hNameMappings: *mut c_void,
        lpszProgressTitle: *const u16,
    }

    #[link(name = "shell32")]
    extern "system" {
        fn SHFileOperationW(op: *mut SHFILEOPSTRUCTW) -> i32;
    }

    const FO_DELETE: u32 = 3;
    const FOF_SILENT: u16 = 0x0004;
    const FOF_NOCONFIRMATION: u16 = 0x0010;
    const FOF_ALLOWUNDO: u16 = 0x0040;
    const FOF_NOERRORUI: u16 = 0x0400;

    pub fn to_recycle_bin(p: &std::path::Path) -> Result<(), String> {
        let abs = std::fs::canonicalize(p).map_err(|e| e.to_string())?;
        let mut s = abs.as_os_str().to_string_lossy().into_owned();
        // canonicalize devuelve \\?\C:\..., que SHFileOperation no admite
        if let Some(rest) = s.strip_prefix(r"\\?\") {
            s = rest.to_string();
        }
        let mut wide: Vec<u16> = std::ffi::OsStr::new(&s).encode_wide().collect();
        wide.push(0);
        wide.push(0); // lista terminada en doble nulo
        let mut op = SHFILEOPSTRUCTW {
            hwnd: std::ptr::null_mut(),
            wFunc: FO_DELETE,
            pFrom: wide.as_ptr(),
            pTo: std::ptr::null(),
            fFlags: FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_SILENT | FOF_NOERRORUI,
            fAnyOperationsAborted: 0,
            hNameMappings: std::ptr::null_mut(),
            lpszProgressTitle: std::ptr::null(),
        };
        let r = unsafe { SHFileOperationW(&mut op) };
        if r == 0 {
            Ok(())
        } else {
            Err(format!("Windows devolvió el código {r:#x}"))
        }
    }
}

/// Mueve el fichero a la papelera del sistema.
pub fn to_trash(p: &Path) -> Result<(), String> {
    #[cfg(windows)]
    {
        win::to_recycle_bin(p)
    }
    #[cfg(target_os = "macos")]
    {
        let home = dirs::home_dir().ok_or("sin carpeta personal")?;
        let trash = home.join(".Trash");
        let name = p.file_name().ok_or("nombre no válido")?;
        let mut dest = trash.join(name);
        let mut n = 1;
        while dest.exists() {
            dest = trash.join(format!("{} ({n})", name.to_string_lossy()));
            n += 1;
        }
        std::fs::rename(p, &dest).map_err(|e| e.to_string())
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        std::fs::remove_file(p).map_err(|e| e.to_string())
    }
}

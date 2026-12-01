use std::io;
use std::os::windows::ffi::OsStrExt;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
use windows::Win32::System::Registry::*;

const RUN: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
const NAME: PCWSTR = w!("G435Battery");

pub fn enabled() -> io::Result<bool> {
    let mut size = 0;
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            RUN,
            NAME,
            RRF_RT_ANY,
            None,
            None,
            Some(&mut size),
        )
    };
    match status {
        ERROR_SUCCESS => Ok(true),
        ERROR_FILE_NOT_FOUND => Ok(false),
        error => Err(io::Error::from_raw_os_error(error.0 as i32)),
    }
}

pub fn set_enabled(enable: bool) -> io::Result<()> {
    let command: Vec<u8> = if enable {
        let exe = std::env::current_exe()?;
        let arg: Vec<u16> = [34]
            .into_iter()
            .chain(exe.as_os_str().encode_wide())
            .chain([34, 0])
            .collect();
        if arg.len() > 261 {
            return Err(io::Error::other(
                "Путь к программе слишком длинный для автозагрузки",
            ));
        }
        arg.into_iter().flat_map(u16::to_le_bytes).collect()
    } else {
        Vec::new()
    };
    unsafe {
        let mut key = HKEY::default();
        let status = if enable {
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                RUN,
                None,
                PCWSTR::null(),
                REG_OPTION_NON_VOLATILE,
                KEY_SET_VALUE,
                None,
                &mut key,
                None,
            )
        } else {
            let status = RegOpenKeyExW(HKEY_CURRENT_USER, RUN, None, KEY_SET_VALUE, &mut key);
            if status == ERROR_FILE_NOT_FOUND {
                return Ok(());
            }
            status
        };
        if status != ERROR_SUCCESS {
            return Err(io::Error::from_raw_os_error(status.0 as i32));
        }
        let result = if enable {
            RegSetValueExW(key, NAME, None, REG_SZ, Some(&command))
        } else {
            RegDeleteValueW(key, NAME)
        };
        let _ = RegCloseKey(key);
        if result == ERROR_SUCCESS || (!enable && result == ERROR_FILE_NOT_FOUND) {
            Ok(())
        } else {
            Err(io::Error::from_raw_os_error(result.0 as i32))
        }
    }
}

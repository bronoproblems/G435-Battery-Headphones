#![cfg_attr(not(test), windows_subsystem = "windows")]

mod audio;
mod debug_log;
mod headset;
mod icon;
mod startup;

use headset::{Check, Reading};
use icon::{Glyph, Icon};
use std::cell::RefCell;
use std::os::windows::io::{FromRawHandle, OwnedHandle};
use std::thread::{self, JoinHandle};
use windows::core::{w, Error, Result, PCWSTR};
use windows::Win32::Foundation::{
    GetLastError, ERROR_ALREADY_EXISTS, HINSTANCE, HWND, LPARAM, LRESULT, POINT, WPARAM,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_SHOWTIP, NIF_TIP, NIIF_INFO,
    NIIF_WARNING, NIM_ADD, NIM_DELETE, NIM_MODIFY, NIM_SETVERSION, NIN_SELECT, NOTIFYICONDATAW,
    NOTIFYICON_VERSION_4, NOTIFY_ICON_INFOTIP_FLAGS,
};
use windows::Win32::UI::WindowsAndMessaging::*;

const TITLE: PCWSTR = w!("G435 Battery");
const TRAY_EVENT: u32 = WM_APP + 1;
const READ_FINISHED: u32 = WM_APP + 2;
const POLL_TIMER: usize = 1;
const FINISH_TIMER: usize = 2;
const APP_ICON_ID: u32 = 1;
const CHECK_PERCENT: i32 = 1;
const EXIT: i32 = 4;
const FORCE_CHECK: i32 = 5;
const AUTOSTART: i32 = 6;

#[derive(Default)]
struct LowBattery {
    sent: bool,
}

impl LowBattery {
    fn needs_alert(&mut self, percent: u8) -> bool {
        if percent >= 8 {
            self.sent = false;
        }
        percent < 5 && !self.sent
    }
}

struct PendingRead {
    thread: JoinHandle<Reading>,
    check: Check,
}

struct Tray {
    window: HWND,
    explorer_restart: u32,
    icon: Option<Icon>,
    job: Option<PendingRead>,
    level: Option<u8>,
    reading: Option<Reading>,
    waiting_for_idle: bool,
    low_battery: LowBattery,
}

impl Tray {
    fn data(&self) -> NOTIFYICONDATAW {
        NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.window,
            uID: APP_ICON_ID,
            ..Default::default()
        }
    }

    fn tooltip(&self) -> String {
        let last = self.level.map_or_else(
            || "G435".to_owned(),
            |p| format!("G435 · последний замер {p}%"),
        );
        match self.reading {
            Some(Reading::Voltage(mv)) => {
                format!("G435 · около {}% · {mv} мВ", headset::percentage(mv))
            }
            Some(Reading::AudioBusy) => format!("{last} · ждём паузы звука и микрофона"),
            Some(Reading::AudioUnknown) => format!("{last} · не удалось проверить аудиосессии"),
            Some(Reading::NoReceiver) => "G435 · подключите USB-приёмник LIGHTSPEED".to_owned(),
            Some(Reading::HeadsetOff) => "G435 · включите наушники".to_owned(),
            Some(Reading::Failed) => format!("{last} · замер недоступен"),
            None => "G435 · проверка заряда".to_owned(),
        }
    }

    fn refresh_icon(&mut self) {
        let glyph = self.level.map_or(Glyph::Headphones, Glyph::Charge);
        let Ok(icon) = Icon::new(glyph) else {
            return;
        };
        let mut data = self.data();
        data.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_SHOWTIP;
        data.uCallbackMessage = TRAY_EVENT;
        data.hIcon = icon.0;
        fill_wide(&mut data.szTip, &self.tooltip());
        let add = self.icon.is_none();
        let operation = if add { NIM_ADD } else { NIM_MODIFY };
        if unsafe { Shell_NotifyIconW(operation, &data) }.as_bool() {
            self.icon = Some(icon);
            if add {
                data.Anonymous.uVersion = NOTIFYICON_VERSION_4;
                unsafe {
                    let _ = Shell_NotifyIconW(NIM_SETVERSION, &data);
                }
            }
        }
    }

    fn notify(&self, title: &str, message: &str, style: NOTIFY_ICON_INFOTIP_FLAGS) -> bool {
        let mut data = self.data();
        data.uFlags = NIF_INFO;
        data.dwInfoFlags = style;
        fill_wide(&mut data.szInfoTitle, title);
        fill_wide(&mut data.szInfo, message);
        unsafe { Shell_NotifyIconW(NIM_MODIFY, &data) }.as_bool()
    }

    fn start_read(&mut self, check: Check) {
        if self.job.is_some() {
            return;
        }
        unsafe {
            let _ = KillTimer(Some(self.window), POLL_TIMER);
        }
        let window = self.window.0 as usize;
        let worker = thread::Builder::new()
            .name("g435-hid".into())
            .spawn(move || {
                let reading = headset::read(check).unwrap_or(Reading::Failed);
                unsafe {
                    let _ =
                        PostMessageW(Some(HWND(window as _)), READ_FINISHED, WPARAM(0), LPARAM(0));
                }
                reading
            });
        match worker {
            Ok(thread) => self.job = Some(PendingRead { thread, check }),
            Err(_) => self.show_reading(Reading::Failed, check),
        }
    }

    fn finish_read(&mut self) {
        if let Some(job) = self.job.take() {
            let reading = job.thread.join().unwrap_or(Reading::Failed);
            self.show_reading(reading, job.check);
        }
    }

    fn show_reading(&mut self, reading: Reading, check: Check) {
        let manual = check != Check::Automatic;
        let queued_result = self.waiting_for_idle && reading != Reading::AudioBusy;
        self.waiting_for_idle =
            (self.waiting_for_idle || check == Check::Requested) && reading == Reading::AudioBusy;
        self.level = match reading {
            Reading::Voltage(mv) => Some(headset::percentage(mv)),
            Reading::NoReceiver | Reading::HeadsetOff => None,
            _ => self.level,
        };
        let changed = self.reading != Some(reading) || self.icon.is_none();
        self.reading = Some(reading);
        if changed {
            self.refresh_icon();
        }

        let mut low_battery_warning_shown = false;
        let mut next_check_ms = 30_000;
        if let Reading::Voltage(mv) = reading {
            let percent = headset::percentage(mv);
            low_battery_warning_shown = self.warn_if_low(percent);
            if percent > 15 {
                next_check_ms = 120_000;
            }
        } else if self.waiting_for_idle {
            next_check_ms = 10_000;
        }
        if (manual || queued_result) && !low_battery_warning_shown {
            self.notify_reading(reading);
        }
        unsafe {
            SetTimer(Some(self.window), POLL_TIMER, next_check_ms, None);
        }
    }

    fn warn_if_low(&mut self, percent: u8) -> bool {
        if !self.low_battery.needs_alert(percent) {
            return false;
        }
        let shown = self.notify(
            "Низкий заряд Logitech G435",
            &format!("Осталось около {percent}%. Подключите наушники к зарядке."),
            NIIF_WARNING,
        );
        self.low_battery.sent = shown;
        shown
    }

    fn notify_reading(&self, reading: Reading) {
        let (message, style) = match reading {
            Reading::Voltage(mv) => (
                format!("Заряд около {}% ({mv} мВ).", headset::percentage(mv)),
                NIIF_INFO,
            ),
            Reading::NoReceiver => (
                "Подключите USB-приёмник LIGHTSPEED.".to_owned(),
                NIIF_WARNING,
            ),
            Reading::HeadsetOff => (
                "Включите наушники и проверьте подключение к приёмнику.".to_owned(),
                NIIF_WARNING,
            ),
            Reading::AudioBusy => (
                "Замер начнётся, когда освободятся звук и микрофон G435.".to_owned(),
                NIIF_INFO,
            ),
            Reading::AudioUnknown => (
                "Windows не сообщила, свободна ли гарнитура. Подробности в логе.".to_owned(),
                NIIF_WARNING,
            ),
            Reading::Failed => (
                r"Замер не удался. Лог: %LOCALAPPDATA%\G435Battery\debug.log".to_owned(),
                NIIF_WARNING,
            ),
        };
        self.notify("Заряд Logitech G435", &message, style);
    }

    fn show_menu(&mut self, mut point: POINT) {
        unsafe {
            if point.x == -1 && point.y == -1 {
                let _ = GetCursorPos(&mut point);
            }
            let Ok(menu) = CreatePopupMenu() else {
                return;
            };
            let status = wide(&self.tooltip());
            let refresh_flags = if self.job.is_some() {
                MF_GRAYED
            } else {
                MF_STRING
            };
            let _ = AppendMenuW(menu, MF_GRAYED, 0, PCWSTR(status.as_ptr()));
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
            let _ = AppendMenuW(
                menu,
                refresh_flags,
                CHECK_PERCENT as usize,
                w!("Проверить процент"),
            );
            let _ = AppendMenuW(
                menu,
                refresh_flags,
                FORCE_CHECK as usize,
                w!("Измерить сейчас (пауза звука)"),
            );
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
            let autostart = startup::enabled();
            let flags = match autostart {
                Ok(true) => MF_CHECKED,
                Ok(false) => MF_UNCHECKED,
                Err(_) => MF_GRAYED,
            };
            let _ = AppendMenuW(menu, flags, AUTOSTART as usize, w!("Запускать с Windows"));
            let _ = AppendMenuW(menu, MF_STRING, EXIT as usize, w!("Выход"));
            let _ = SetForegroundWindow(self.window);
            let command = TrackPopupMenuEx(
                menu,
                (TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON).0,
                point.x,
                point.y,
                self.window,
                None,
            )
            .0;
            let _ = DestroyMenu(menu);
            let _ = PostMessageW(Some(self.window), WM_NULL, WPARAM(0), LPARAM(0));
            match command {
                AUTOSTART => {
                    if let Err(error) = autostart.and_then(|enabled| startup::set_enabled(!enabled))
                    {
                        let text = wide(&format!("Не удалось изменить автозагрузку.\n{error}"));
                        MessageBoxW(
                            Some(self.window),
                            PCWSTR(text.as_ptr()),
                            TITLE,
                            MB_ICONERROR,
                        );
                    }
                }
                CHECK_PERCENT => self.start_read(Check::Requested),
                FORCE_CHECK => self.start_read(Check::Forced),
                EXIT => {
                    let _ = PostMessageW(Some(self.window), WM_CLOSE, WPARAM(0), LPARAM(0));
                }
                _ => (),
            }
        }
    }
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

fn fill_wide(target: &mut [u16], text: &str) {
    let limit = target.len() - 1;
    for (cell, unit) in target[..limit].iter_mut().zip(text.encode_utf16()) {
        *cell = unit;
    }
}

unsafe extern "system" fn window_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let state = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const RefCell<Tray>;
    if let Some(state) = state.as_ref() {
        if msg == WM_CLOSE {
            PostQuitMessage(0);
            return LRESULT(0);
        }
        if let Ok(mut tray) = state.try_borrow_mut() {
            match msg {
                WM_TIMER if wparam.0 == POLL_TIMER => tray.start_read(Check::Automatic),
                WM_TIMER if wparam.0 == FINISH_TIMER => {
                    let _ = KillTimer(Some(hwnd), FINISH_TIMER);
                    tray.finish_read();
                }
                READ_FINISHED => tray.finish_read(),
                WM_SETTINGCHANGE | WM_DPICHANGED | WM_DISPLAYCHANGE => {
                    tray.refresh_icon();
                }
                WM_POWERBROADCAST if wparam.0 as u32 == PBT_APMRESUMEAUTOMATIC => {
                    tray.start_read(Check::Automatic);
                    return LRESULT(1);
                }
                TRAY_EVENT => match lparam.0 as u16 as u32 {
                    WM_CONTEXTMENU | NIN_SELECT => tray.show_menu(POINT {
                        x: wparam.0 as i16 as i32,
                        y: (wparam.0 >> 16) as i16 as i32,
                    }),
                    _ => (),
                },
                id if id == tray.explorer_restart => {
                    tray.icon = None;
                    tray.refresh_icon();
                }
                _ => return DefWindowProcW(hwnd, msg, wparam, lparam),
            }
            return LRESULT(0);
        }
        if msg == READ_FINISHED {
            SetTimer(Some(hwnd), FINISH_TIMER, 250, None);
            return LRESULT(0);
        }
        if msg == WM_TIMER && matches!(wparam.0, POLL_TIMER | FINISH_TIMER) {
            return LRESULT(0);
        }
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

fn run() -> Result<()> {
    unsafe {
        let mutex = CreateMutexW(None, false, w!("Local\\G435Battery.31E5F8DB"))?;
        let existing = GetLastError() == ERROR_ALREADY_EXISTS;
        let _mutex = OwnedHandle::from_raw_handle(mutex.0);
        if existing {
            return Ok(());
        }

        let _ = SetProcessDPIAware();
        let instance: HINSTANCE = GetModuleHandleW(None)?.into();
        let app_icon = LoadIconW(Some(instance), PCWSTR(1 as *const u16))?;
        let class = w!("G435BatteryTrayWindow");
        if RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(window_proc),
            hInstance: instance,
            hIcon: app_icon,
            lpszClassName: class,
            ..Default::default()
        }) == 0
        {
            return Err(Error::from_thread());
        }
        let window = CreateWindowExW(
            WS_EX_TOOLWINDOW,
            class,
            TITLE,
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(instance),
            None,
        )?;
        let state = Box::new(RefCell::new(Tray {
            window,
            explorer_restart: RegisterWindowMessageW(w!("TaskbarCreated")),
            icon: None,
            job: None,
            level: None,
            reading: None,
            waiting_for_idle: false,
            low_battery: LowBattery::default(),
        }));
        SetWindowLongPtrW(
            window,
            GWLP_USERDATA,
            (&*state as *const RefCell<Tray>) as isize,
        );
        state.borrow_mut().refresh_icon();
        state.borrow_mut().start_read(Check::Automatic);

        let mut message = MSG::default();
        while GetMessageW(&mut message, None, 0, 0).0 > 0 {
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
        SetWindowLongPtrW(window, GWLP_USERDATA, 0);
        let tray = state.into_inner();
        let _ = KillTimer(Some(window), POLL_TIMER);
        let _ = KillTimer(Some(window), FINISH_TIMER);
        let _ = Shell_NotifyIconW(NIM_DELETE, &tray.data());
        let _ = DestroyWindow(window);
        if let Some(job) = tray.job {
            let _ = job.thread.join();
        }
    }
    Ok(())
}

fn main() {
    if let Err(error) = run() {
        let text = wide(&format!("Не удалось запустить монитор заряда.\n{error}"));
        unsafe {
            MessageBoxW(None, PCWSTR(text.as_ptr()), TITLE, MB_ICONERROR);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn low_battery_alert_is_strict_and_rearms_after_recovery() {
        let mut battery = LowBattery::default();
        assert!(!battery.needs_alert(5));
        assert!(battery.needs_alert(4));
        battery.sent = true;
        assert!(!battery.needs_alert(0));
        assert!(!battery.needs_alert(7));
        assert!(!battery.needs_alert(4));
        assert!(!battery.needs_alert(8));
        assert!(battery.needs_alert(4));
    }
}

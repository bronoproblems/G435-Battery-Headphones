use crate::audio::{headset_in_use, CONTAINER_KEY};
use crate::debug_log::Trace;
use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::thread;
use std::time::{Duration, Instant};
use windows::core::{GUID, HRESULT, PCWSTR};
use windows::Win32::Devices::DeviceAndDriverInstallation::{
    CM_Get_Device_Interface_ListW, CM_Get_Device_Interface_List_SizeW,
    CM_Get_Device_Interface_PropertyW, CM_GET_DEVICE_INTERFACE_LIST_PRESENT, CR_BUFFER_SMALL,
    CR_SUCCESS,
};
use windows::Win32::Devices::HumanInterfaceDevice::{
    HidD_FlushQueue, HidD_FreePreparsedData, HidD_GetFeature, HidD_GetHidGuid,
    HidD_GetPreparsedData, HidP_GetCaps, HIDP_CAPS, HIDP_STATUS_SUCCESS, PHIDP_PREPARSED_DATA,
};
use windows::Win32::Devices::Properties::{DEVPROPTYPE, DEVPROP_TYPE_GUID};
use windows::Win32::Foundation::{
    DEVPROPKEY, ERROR_IO_PENDING, GENERIC_READ, GENERIC_WRITE, HANDLE,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, ReadFile, WriteFile, FILE_FLAG_OVERLAPPED, FILE_SHARE_READ, FILE_SHARE_WRITE,
    OPEN_EXISTING,
};
use windows::Win32::System::Threading::CreateEventW;
use windows::Win32::System::IO::{
    CancelIoEx, GetOverlappedResult, GetOverlappedResultEx, OVERLAPPED,
};

const OUTPUT_LEN: usize = 515;
const FEATURE_LEN: usize = 64;
const REPORT_ID: u8 = 6;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Check {
    Automatic,
    Requested,
    Forced,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reading {
    Voltage(u16),
    NoReceiver,
    HeadsetOff,
    AudioBusy,
    AudioUnknown,
    Failed,
}

struct Dongle<'a> {
    file: OwnedHandle,
    event: OwnedHandle,
    input: Vec<u8>,
    trace: &'a mut Trace,
}

impl<'a> Dongle<'a> {
    fn poll(force: bool, trace: &'a mut Trace) -> io::Result<Reading> {
        let Some(path) = receiver_path()? else {
            return Ok(Reading::NoReceiver);
        };
        trace.add(format_args!("receiver 046d:0acb found"));

        if !force {
            match device_container(&path).and_then(|id| headset_in_use(id).map_err(Into::into)) {
                Ok(false) => trace.add(format_args!("Core Audio: idle")),
                Ok(true) => return Ok(Reading::AudioBusy),
                Err(error) => {
                    trace.add(format_args!("Core Audio check: {error:?}"));
                    return Ok(Reading::AudioUnknown);
                }
            }
        }

        trace.add(format_args!("opening HID collection"));
        let file = open_device(&path, (GENERIC_READ | GENERIC_WRITE).0)?;
        let caps = hid_caps(HANDLE(file.as_raw_handle()))?;
        trace.add(format_args!(
            "HID caps: usage {:#06x}, input {}, output {}, feature {}",
            caps.UsagePage,
            caps.InputReportByteLength,
            caps.OutputReportByteLength,
            caps.FeatureReportByteLength,
        ));
        if caps.UsagePage != 0xffc0
            || caps.OutputReportByteLength as usize != OUTPUT_LEN
            || caps.FeatureReportByteLength as usize != FEATURE_LEN
            || caps.InputReportByteLength < 2
        {
            return Err(io::Error::other(format!(
                "unexpected HID caps: usage {:#06x}, input {}, output {}, feature {}",
                caps.UsagePage,
                caps.InputReportByteLength,
                caps.OutputReportByteLength,
                caps.FeatureReportByteLength,
            )));
        }

        let event = unsafe { CreateEventW(None, true, false, None)? };
        let mut device = Self {
            file,
            event: unsafe { OwnedHandle::from_raw_handle(event.0) },
            input: vec![0; caps.InputReportByteLength as usize],
            trace,
        };
        if !unsafe { HidD_FlushQueue(HANDLE(device.file.as_raw_handle())) } {
            return Err(io::Error::last_os_error());
        }
        let reading = device
            .bridge_packet(&[REPORT_ID, 1, 3], true)
            .and_then(|()| device.read_voltage());
        let leave = device.bridge_packet(&[REPORT_ID, 8, 3], false);
        if let Err(err) = leave {
            device.trace.add(format_args!("leave bridge: {err:?}"));
            if reading.is_ok() {
                return Err(err);
            }
        }
        reading
    }

    fn read_voltage(&mut self) -> io::Result<Reading> {
        self.send(&[0x50, 0x41, 0x0e, 1, 1, 0xe3])?;
        let connected = self.reply(&[2, 0, 0xe3], |bytes| bytes.first().copied())?;
        match connected {
            0 => return Ok(Reading::HeadsetOff),
            1 => (),
            _ => return Err(io::Error::other("invalid connection state")),
        }
        let initial = self.voltage(2)?;
        self.trace
            .add(format_args!("first battery reply: {initial} mV"));
        if (2500..=4600).contains(&initial) {
            return Ok(Reading::Voltage(initial));
        }

        self.send(&[0x50, 0x41, 0x0e, 3, 2, 0xe1, 1])?;
        self.reply(&[3, 0, 0x0e, 0x83], |bytes| {
            bytes.first().copied().filter(|&status| status == 0)
        })?;
        let voltage = self.voltage(4)?;
        if !(2500..=4600).contains(&voltage) {
            return Err(io::Error::other("invalid battery voltage"));
        }
        Ok(Reading::Voltage(voltage))
    }

    fn voltage(&mut self, seq: u8) -> io::Result<u16> {
        self.send(&[0x50, 0x41, 6, seq, 1, 0, 0x31])?;
        self.reply(&[7, 0, 6, seq | 0x80, 0], |bytes| {
            Some(u16::from_le_bytes(bytes.first_chunk::<2>().copied()?))
        })
    }

    fn send(&mut self, command: &[u8]) -> io::Result<()> {
        let mut packet = [0; 13];
        packet[..3].copy_from_slice(&[REPORT_ID, 4, 3]);
        packet[3..5].copy_from_slice(&(command.len() as u16).to_le_bytes());
        packet[5..5 + command.len()].copy_from_slice(command);
        self.bridge_packet(&packet[..5 + command.len()], false)
    }

    fn bridge_packet(&mut self, data: &[u8], entering: bool) -> io::Result<()> {
        self.trace.add(format_args!("HID OUT {data:02x?}"));
        let mut output = [0; OUTPUT_LEN];
        output[..data.len()].copy_from_slice(data);
        let file = HANDLE(self.file.as_raw_handle());
        let event = HANDLE(self.event.as_raw_handle());
        let written = overlapped(file, event, 300, |operation| unsafe {
            WriteFile(file, Some(&output), None, Some(operation))
        })
        .map_err(|error| io::Error::new(error.kind(), format!("HID WriteFile: {error:?}")))?;
        if written as usize != output.len() {
            return Err(io::Error::other("incomplete HID write"));
        }
        let count = overlapped(file, event, 300, |operation| unsafe {
            ReadFile(file, Some(&mut self.input), None, Some(operation))
        })
        .map_err(|error| io::Error::new(error.kind(), format!("HID input ACK: {error:?}")))?;
        self.trace.add(format_args!(
            "HID IN {:02x?}",
            &self.input[..count as usize]
        ));
        if count < 2
            || self.input[0] != REPORT_ID
            || (self.input[1] != 0x5a && !(entering && self.input[1] == 0xfe))
        {
            return Err(io::Error::other("invalid bridge ACK"));
        }
        Ok(())
    }

    fn reply<T>(&mut self, prefix: &[u8], decode: impl Fn(&[u8]) -> Option<T>) -> io::Result<T> {
        let deadline = Instant::now() + Duration::from_millis(300);
        loop {
            thread::sleep(Duration::from_millis(25));
            let mut feature = [0u8; FEATURE_LEN];
            feature[0] = REPORT_ID;
            if !unsafe {
                HidD_GetFeature(
                    HANDLE(self.file.as_raw_handle()),
                    feature.as_mut_ptr().cast(),
                    FEATURE_LEN as u32,
                )
            } {
                let error = io::Error::last_os_error();
                return Err(io::Error::new(
                    error.kind(),
                    format!("HID GetFeature: {error:?}"),
                ));
            }
            if feature[1] != 0xff {
                self.trace.add(format_args!("HID FEATURE {feature:02x?}"));
            }
            if let Some(value) = parse_reply(&feature, prefix, &decode) {
                return Ok(value);
            }
            if Instant::now() >= deadline {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    format!("headset reply {prefix:02x?}"),
                ));
            }
        }
    }
}

fn open_device(path: &[u16], access: u32) -> io::Result<OwnedHandle> {
    unsafe {
        let file = CreateFileW(
            PCWSTR(path.as_ptr()),
            access,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_OVERLAPPED,
            None,
        )?;
        Ok(OwnedHandle::from_raw_handle(file.0))
    }
}

fn parse_reply<T>(
    feature: &[u8; FEATURE_LEN],
    prefix: &[u8],
    decode: impl Fn(&[u8]) -> Option<T>,
) -> Option<T> {
    if feature[0] != REPORT_ID || feature[1] == 0xff {
        return None;
    }
    feature[1..FEATURE_LEN - 1]
        .windows(prefix.len())
        .enumerate()
        .find_map(|(start, bytes)| {
            (bytes == prefix)
                .then(|| decode(&feature[1 + start + prefix.len()..FEATURE_LEN - 1]))
                .flatten()
        })
}

fn overlapped(
    file: HANDLE,
    event: HANDLE,
    timeout_ms: u32,
    start: impl FnOnce(&mut OVERLAPPED) -> windows::core::Result<()>,
) -> io::Result<u32> {
    let mut operation = OVERLAPPED {
        hEvent: event,
        ..Default::default()
    };
    if let Err(error) = start(&mut operation) {
        if error.code() != HRESULT::from_win32(ERROR_IO_PENDING.0) {
            return Err(error.into());
        }
    }
    let mut count = 0;
    unsafe {
        if let Err(error) = GetOverlappedResultEx(file, &operation, &mut count, timeout_ms, false) {
            let _ = CancelIoEx(file, Some(&operation));
            let _ = GetOverlappedResult(file, &operation, &mut count, true);
            return Err(error.into());
        }
    }
    Ok(count)
}

fn hid_caps(file: HANDLE) -> io::Result<HIDP_CAPS> {
    let mut data = PHIDP_PREPARSED_DATA::default();
    unsafe {
        if !HidD_GetPreparsedData(file, &mut data) {
            return Err(io::Error::last_os_error());
        }
        let mut caps = HIDP_CAPS::default();
        let result = HidP_GetCaps(data, &mut caps);
        HidD_FreePreparsedData(data);
        if result != HIDP_STATUS_SUCCESS {
            return Err(io::Error::other("HidP_GetCaps failed"));
        }
        Ok(caps)
    }
}

fn receiver_path() -> io::Result<Option<Vec<u16>>> {
    let guid = unsafe { HidD_GetHidGuid() };
    for _ in 0..3 {
        let mut len = 0;
        let flags = CM_GET_DEVICE_INTERFACE_LIST_PRESENT;
        let result =
            unsafe { CM_Get_Device_Interface_List_SizeW(&mut len, &guid, PCWSTR::null(), flags) };
        if result != CR_SUCCESS {
            return Err(io::Error::other(format!(
                "HID list length: {:#x}",
                result.0
            )));
        }
        let mut list = vec![0; len as usize];
        let result =
            unsafe { CM_Get_Device_Interface_ListW(&guid, PCWSTR::null(), &mut list, flags) };
        if result == CR_BUFFER_SMALL {
            continue;
        }
        if result != CR_SUCCESS {
            return Err(io::Error::other(format!("HID list: {:#x}", result.0)));
        }
        return Ok(list.split(|&unit| unit == 0).find_map(|name| {
            let lower = String::from_utf16_lossy(name).to_ascii_lowercase();
            lower
                .contains("#vid_046d&pid_0acb&mi_03&col03#")
                .then(|| name.iter().copied().chain([0]).collect())
        }));
    }
    Err(io::Error::other("HID device list changed repeatedly"))
}

fn device_container(path: &[u16]) -> io::Result<GUID> {
    let key = DEVPROPKEY {
        fmtid: CONTAINER_KEY.fmtid,
        pid: CONTAINER_KEY.pid,
    };
    let mut kind = DEVPROPTYPE::default();
    let mut container = GUID::zeroed();
    let mut len = size_of::<GUID>() as u32;
    let result = unsafe {
        CM_Get_Device_Interface_PropertyW(
            PCWSTR(path.as_ptr()),
            &key,
            &mut kind,
            Some((&mut container as *mut GUID).cast()),
            &mut len,
            0,
        )
    };
    if result == CR_SUCCESS && kind == DEVPROP_TYPE_GUID && len as usize == size_of::<GUID>() {
        Ok(container)
    } else {
        Err(io::Error::other(format!(
            "HID container: {:#x}, type {:#x}, length {len}",
            result.0, kind.0
        )))
    }
}

pub fn read(check: Check) -> io::Result<Reading> {
    let mut trace = Trace::new(match check {
        Check::Automatic => "auto",
        Check::Requested => "requested",
        Check::Forced => "forced",
    });
    let result = Dongle::poll(check == Check::Forced, &mut trace);
    match &result {
        Ok(Reading::Voltage(mv)) => {
            trace.add(format_args!("result: {mv} mV, {}%", percentage(*mv)))
        }
        Ok(reading) => trace.add(format_args!("result: {reading:?}")),
        Err(error) => trace.add(format_args!("error: {error:?}")),
    }
    trace.finish();
    result
}

pub fn percentage(millivolts: u16) -> u8 {
    const CURVE: [(u16, u16); 16] = [
        (3400, 0),
        (3500, 5),
        (3550, 10),
        (3600, 15),
        (3650, 25),
        (3700, 35),
        (3750, 45),
        (3800, 55),
        (3850, 62),
        (3900, 70),
        (3950, 75),
        (4000, 80),
        (4050, 85),
        (4100, 90),
        (4150, 95),
        (4200, 100),
    ];
    let mv = millivolts.clamp(3400, 4200);
    for pair in CURVE.windows(2) {
        let [(low, start), (high, end)] = [pair[0], pair[1]];
        if mv <= high {
            return (start + (mv - low) * (end - start) / (high - low)) as u8;
        }
    }
    100
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires the USB receiver and access to Windows Core Audio"]
    fn checks_receiver_and_audio_guard() {
        let path = receiver_path().unwrap().expect("receiver path");
        let container = device_container(&path).expect("receiver container");
        let file = open_device(&path, 0).unwrap();
        let caps = hid_caps(HANDLE(file.as_raw_handle())).unwrap();
        println!(
            "HID caps: usage {:#06x}, input {}, output {}, feature {}",
            caps.UsagePage,
            caps.InputReportByteLength,
            caps.OutputReportByteLength,
            caps.FeatureReportByteLength
        );
        assert_eq!(caps.UsagePage, 0xffc0);
        assert_eq!(caps.OutputReportByteLength as usize, OUTPUT_LEN);
        assert_eq!(caps.FeatureReportByteLength as usize, FEATURE_LEN);
        let busy = headset_in_use(container).unwrap();
        println!("Headset in use: {busy}");
        if busy {
            assert_eq!(read(Check::Automatic).unwrap(), Reading::AudioBusy);
            assert_eq!(read(Check::Requested).unwrap(), Reading::AudioBusy);
        }
    }

    #[test]
    fn parses_captured_battery_report_with_the_matching_sequence() {
        let data = [
            6, 0x50, 0x49, 1, 0xc8, 0x75, 0x48, 0x0d, 0, 7, 0, 6, 0x82, 0, 0x32, 0x10,
        ];
        let mut feature = [0xff; 64];
        feature[..data.len()].copy_from_slice(&data);
        let decode = |value: &[u8]| value.first_chunk::<2>().copied().map(u16::from_le_bytes);
        assert_eq!(
            parse_reply(&feature, &[7, 0, 6, 0x82, 0], decode),
            Some(4146)
        );
        assert_eq!(parse_reply(&feature, &[7, 0, 6, 0x84, 0], decode), None);
    }

    #[test]
    fn percentage_is_monotonic_and_clamped() {
        assert_eq!(percentage(2500), 0);
        assert_eq!(percentage(3499), 4);
        assert_eq!(percentage(3500), 5);
        assert_eq!(percentage(4600), 100);
        assert!((2500..4600).all(|mv| percentage(mv) <= percentage(mv + 1)));
    }

    #[test]
    #[ignore = "requires the USB receiver and a powered-on headset with no active audio sessions"]
    fn reads_connected_headset() {
        let result = read(Check::Automatic).unwrap();
        println!("{result:?}");
        assert!(matches!(result, Reading::Voltage(_)));
    }

    #[test]
    #[ignore = "a manual measurement can briefly interrupt playing audio"]
    fn checks_percentage_manually() {
        let result = read(Check::Forced).unwrap();
        println!("{result:?}");
        assert!(matches!(result, Reading::Voltage(_)));
    }
}

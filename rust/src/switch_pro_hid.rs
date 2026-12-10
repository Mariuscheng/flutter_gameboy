// Windows Nintendo Switch Pro USB (VID 0x057E / PID 0x2009) HID 握手與 0x30 封包解碼器。
// 8BitDo Switch 模式或原廠 Switch Pro 透過 USB 接上 Windows 時，需送出 USB HID 握手與 0x30
// 輸入報告指令才會開始回傳按鍵狀態；macOS / Linux 核心驅動已原生處理此流程，故僅在 Windows 啟用。

pub(crate) const SWITCH_PRO_VENDOR_ID: u16 = 0x057E;
pub(crate) const SWITCH_PRO_PRODUCT_ID: u16 = 0x2009;

#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub(crate) struct SwitchProSnapshot {
    pub(crate) east: bool,
    pub(crate) south: bool,
    pub(crate) west: bool,
    pub(crate) north: bool,
    pub(crate) start: bool,
    pub(crate) select: bool,
    pub(crate) dpad_up: bool,
    pub(crate) dpad_down: bool,
    pub(crate) dpad_left: bool,
    pub(crate) dpad_right: bool,
    pub(crate) left_shoulder: bool,
    pub(crate) right_shoulder: bool,
    pub(crate) left_trigger: bool,
    pub(crate) right_trigger: bool,
    pub(crate) left_stick_x: f32,
    pub(crate) left_stick_y: f32,
}

impl SwitchProSnapshot {
    pub(crate) fn is_button_pressed(self, button_name: &str) -> bool {
        match button_name {
            "East" => self.east,
            "South" => self.south,
            "West" => self.west,
            "North" => self.north,
            "Start" => self.start,
            "Select" => self.select,
            "DPadUp" => self.dpad_up,
            "DPadDown" => self.dpad_down,
            "DPadLeft" => self.dpad_left,
            "DPadRight" => self.dpad_right,
            "LeftTrigger" => self.left_shoulder,
            "RightTrigger" => self.right_shoulder,
            "LeftTrigger2" => self.left_trigger,
            "RightTrigger2" => self.right_trigger,
            _ => false,
        }
    }

    pub(crate) fn axis_value(self, axis_name: &str) -> f32 {
        match axis_name {
            "LeftStickX" => self.left_stick_x,
            "LeftStickY" => self.left_stick_y,
            _ => 0.0,
        }
    }

    #[cfg(test)]
    pub(crate) fn to_default_mask(self) -> u8 {
        use crate::api::ButtonType;
        use crate::gamepad::{DEFAULT_ANALOG_DEADZONE, normalize_analog_axes};

        let mut mask = 0u8;
        if self.east {
            mask |= ButtonType::A.mask();
        }
        if self.south {
            mask |= ButtonType::B.mask();
        }
        if self.start {
            mask |= ButtonType::Start.mask();
        }
        if self.select {
            mask |= ButtonType::Select.mask();
        }
        if self.dpad_up {
            mask |= ButtonType::Up.mask();
        }
        if self.dpad_down {
            mask |= ButtonType::Down.mask();
        }
        if self.dpad_left {
            mask |= ButtonType::Left.mask();
        }
        if self.dpad_right {
            mask |= ButtonType::Right.mask();
        }
        mask | normalize_analog_axes(
            self.left_stick_x,
            self.left_stick_y,
            DEFAULT_ANALOG_DEADZONE,
        )
    }
}

pub(crate) fn is_switch_pro_usb(vendor_id: Option<u16>, product_id: Option<u16>) -> bool {
    vendor_id == Some(SWITCH_PRO_VENDOR_ID) && product_id == Some(SWITCH_PRO_PRODUCT_ID)
}

pub(crate) fn parse_switch_pro_report_30(report: &[u8]) -> Option<SwitchProSnapshot> {
    if report.len() < 9 || !matches!(report[0], 0x21 | 0x30..=0x33) {
        return None;
    }

    let right = report[3];
    let shared = report[4];
    let left = report[5];

    let raw_x = (report[6] as u16) | (((report[7] & 0x0F) as u16) << 8);
    let raw_y = ((report[7] >> 4) as u16) | ((report[8] as u16) << 4);
    let left_stick_x = ((raw_x as f32 - 2048.0) / 1400.0).clamp(-1.0, 1.0);
    let left_stick_y = ((raw_y as f32 - 2048.0) / 1400.0).clamp(-1.0, 1.0);

    Some(SwitchProSnapshot {
        west: (right & 0x01) != 0,
        north: (right & 0x02) != 0,
        south: (right & 0x04) != 0,
        east: (right & 0x08) != 0,
        right_shoulder: (right & 0x40) != 0,
        right_trigger: (right & 0x80) != 0,
        select: (shared & 0x01) != 0,
        start: (shared & 0x02) != 0,
        dpad_down: (left & 0x01) != 0,
        dpad_up: (left & 0x02) != 0,
        dpad_right: (left & 0x04) != 0,
        dpad_left: (left & 0x08) != 0,
        left_shoulder: (left & 0x40) != 0,
        left_trigger: (left & 0x80) != 0,
        left_stick_x,
        left_stick_y,
    })
}

#[cfg(target_os = "windows")]
pub(crate) use windows_hid::SwitchProHidReader;

#[cfg(not(target_os = "windows"))]
#[derive(Debug, Default)]
pub(crate) struct SwitchProHidReader;

#[cfg(not(target_os = "windows"))]
impl SwitchProHidReader {
    pub(crate) fn sync_device_presence(&mut self, _present: bool) {}

    pub(crate) fn current_snapshot(&self) -> Option<SwitchProSnapshot> {
        None
    }
}

#[cfg(target_os = "windows")]
mod windows_hid {
    use super::{
        SWITCH_PRO_PRODUCT_ID, SWITCH_PRO_VENDOR_ID, SwitchProSnapshot, parse_switch_pro_report_30,
    };
    use std::sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    };
    use std::thread::{self, JoinHandle};
    use std::time::Duration;
    use windows::Win32::Devices::DeviceAndDriverInstallation::{
        DIGCF_DEVICEINTERFACE, DIGCF_PRESENT, SP_DEVICE_INTERFACE_DATA,
        SP_DEVICE_INTERFACE_DETAIL_DATA_W, SetupDiDestroyDeviceInfoList,
        SetupDiEnumDeviceInterfaces, SetupDiGetClassDevsW, SetupDiGetDeviceInterfaceDetailW,
    };
    use windows::Win32::Devices::HumanInterfaceDevice::{
        HIDD_ATTRIBUTES, HidD_GetAttributes, HidD_GetHidGuid,
    };
    use windows::Win32::Foundation::{
        CloseHandle, ERROR_IO_PENDING, GENERIC_READ, GENERIC_WRITE, GetLastError, HANDLE,
        INVALID_HANDLE_VALUE, WAIT_OBJECT_0,
    };
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, FILE_FLAG_OVERLAPPED, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
        ReadFile, WriteFile,
    };
    use windows::Win32::System::IO::{CancelIo, GetOverlappedResult, OVERLAPPED};
    use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
    use windows::core::PCWSTR;

    const HID_PACKET_LEN: usize = 64;
    const IO_TIMEOUT_MS: u32 = 80;
    const NEUTRAL_RUMBLE: [u8; 8] = [0x00, 0x01, 0x40, 0x40, 0x00, 0x01, 0x40, 0x40];

    #[derive(Debug, Default)]
    pub(crate) struct SwitchProHidReader {
        active: Arc<AtomicBool>,
        stop: Arc<AtomicBool>,
        snapshot: Arc<Mutex<Option<SwitchProSnapshot>>>,
        join_handle: Option<JoinHandle<()>>,
    }

    impl SwitchProHidReader {
        pub(crate) fn sync_device_presence(&mut self, present: bool) {
            if !present {
                self.stop_reader();
                return;
            }

            if self.join_handle.is_some() && !self.active.load(Ordering::Acquire) {
                self.stop_reader();
            }

            if self.join_handle.is_none() {
                self.start_reader();
            }
        }

        pub(crate) fn current_snapshot(&self) -> Option<SwitchProSnapshot> {
            if !self.active.load(Ordering::Acquire) {
                return None;
            }
            self.snapshot.lock().ok().and_then(|guard| *guard)
        }

        fn clear_snapshot(&self) {
            if let Ok(mut guard) = self.snapshot.lock() {
                *guard = None;
            }
        }

        fn start_reader(&mut self) {
            self.stop.store(false, Ordering::Release);
            self.clear_snapshot();
            self.active.store(true, Ordering::Release);

            let active = Arc::clone(&self.active);
            let stop = Arc::clone(&self.stop);
            let snapshot = Arc::clone(&self.snapshot);

            let spawned = thread::Builder::new()
                .name("switch-pro-hid".to_owned())
                .spawn(move || {
                    run_hid_session(&stop, &snapshot);
                    if let Ok(mut guard) = snapshot.lock() {
                        *guard = None;
                    }
                    active.store(false, Ordering::Release);
                });

            match spawned {
                Ok(handle) => self.join_handle = Some(handle),
                Err(_) => self.active.store(false, Ordering::Release),
            }
        }

        fn stop_reader(&mut self) {
            self.stop.store(true, Ordering::Release);
            self.clear_snapshot();
            if let Some(handle) = self.join_handle.take() {
                let _ = handle.join();
            }
            self.active.store(false, Ordering::Release);
        }
    }

    impl Drop for SwitchProHidReader {
        fn drop(&mut self) {
            self.stop_reader();
        }
    }

    struct OwnedHandle(HANDLE);

    impl Drop for OwnedHandle {
        fn drop(&mut self) {
            // SAFETY: `self.0` 是有效且尚未關閉的 Win32 HANDLE。
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }

    fn run_hid_session(stop: &AtomicBool, snapshot: &Mutex<Option<SwitchProSnapshot>>) {
        let Some(wide_path) = find_switch_pro_hid_path() else {
            return;
        };
        let Some(handle) = open_hid_handle(&wide_path) else {
            return;
        };

        if !initialize_switch_pro_usb(handle.0) {
            return;
        }

        let mut buf = [0u8; HID_PACKET_LEN];
        while !stop.load(Ordering::Acquire) {
            match read_overlapped(handle.0, &mut buf, IO_TIMEOUT_MS) {
                Ok(len) => {
                    if let Some(next_snapshot) = parse_switch_pro_report_30(&buf[..len])
                        && let Ok(mut guard) = snapshot.lock()
                    {
                        *guard = Some(next_snapshot);
                    }
                }
                Err(IoOutcome::Timeout) => continue,
                Err(IoOutcome::Failed) => break,
            }
        }
    }

    fn find_switch_pro_hid_path() -> Option<Vec<u16>> {
        // SAFETY: 所有 Win32 SetupAPI 指標與結構體皆以正確大小與生命週期傳入並立即釋放。
        unsafe {
            let hid_guid = HidD_GetHidGuid();
            let dev_info = SetupDiGetClassDevsW(
                Some(&hid_guid),
                None,
                None,
                DIGCF_PRESENT | DIGCF_DEVICEINTERFACE,
            )
            .ok()?;

            let mut matched = None;
            let mut idx = 0u32;
            loop {
                let mut iface_data = SP_DEVICE_INTERFACE_DATA {
                    cbSize: std::mem::size_of::<SP_DEVICE_INTERFACE_DATA>() as u32,
                    ..Default::default()
                };
                if SetupDiEnumDeviceInterfaces(dev_info, None, &hid_guid, idx, &mut iface_data)
                    .is_err()
                {
                    break;
                }
                idx += 1;

                let Some(wide_path) = read_interface_device_path(dev_info, &iface_data) else {
                    continue;
                };
                if let Some(handle) = open_hid_handle(&wide_path)
                    && matches_switch_pro_attributes(handle.0)
                {
                    matched = Some(wide_path);
                    break;
                }
            }

            let _ = SetupDiDestroyDeviceInfoList(dev_info);
            matched
        }
    }

    unsafe fn read_interface_device_path(
        dev_info: windows::Win32::Devices::DeviceAndDriverInstallation::HDEVINFO,
        iface_data: &SP_DEVICE_INTERFACE_DATA,
    ) -> Option<Vec<u16>> {
        let mut required_size = 0u32;
        // SAFETY: 第一次呼叫以 0 緩衝區查詢所需位元組數。
        let _ = unsafe {
            SetupDiGetDeviceInterfaceDetailW(
                dev_info,
                iface_data,
                None,
                0,
                Some(&mut required_size),
                None,
            )
        };
        let header_size = std::mem::size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>();
        if (required_size as usize) < header_size {
            return None;
        }

        let mut buf = vec![0u8; required_size as usize];
        let detail = buf.as_mut_ptr() as *mut SP_DEVICE_INTERFACE_DETAIL_DATA_W;
        // SAFETY: `buf` 至少大於 `SP_DEVICE_INTERFACE_DETAIL_DATA_W`，且已按系統要求寫入 `cbSize`。
        unsafe {
            (*detail).cbSize = header_size as u32;
            SetupDiGetDeviceInterfaceDetailW(
                dev_info,
                iface_data,
                Some(detail),
                required_size,
                None,
                None,
            )
            .ok()?;

            let wide_ptr = (*detail).DevicePath.as_ptr();
            let max_wchars = (required_size as usize - offset_of_device_path(detail)) / 2;
            let raw_slice = std::slice::from_raw_parts(wide_ptr, max_wchars);
            let nul_pos = raw_slice.iter().position(|&ch| ch == 0)?;
            Some(raw_slice[..=nul_pos].to_vec())
        }
    }

    unsafe fn offset_of_device_path(detail: *const SP_DEVICE_INTERFACE_DETAIL_DATA_W) -> usize {
        // SAFETY: `detail` 指向有效配置的緩衝區，僅用於計算欄位偏移。
        unsafe { ((*detail).DevicePath.as_ptr() as usize) - (detail as usize) }
    }

    fn open_hid_handle(wide_path: &[u16]) -> Option<OwnedHandle> {
        if wide_path.last() != Some(&0) {
            return None;
        }
        // SAFETY: `wide_path` 保證以 NUL 結尾，並以共用讀寫與 OVERLAPPED 開啟 HID。
        let handle = unsafe {
            CreateFileW(
                PCWSTR(wide_path.as_ptr()),
                GENERIC_READ.0 | GENERIC_WRITE.0,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                None,
                OPEN_EXISTING,
                FILE_FLAG_OVERLAPPED,
                None,
            )
        }
        .ok()?;
        if handle == INVALID_HANDLE_VALUE {
            None
        } else {
            Some(OwnedHandle(handle))
        }
    }

    fn matches_switch_pro_attributes(handle: HANDLE) -> bool {
        let mut attrs = HIDD_ATTRIBUTES {
            Size: std::mem::size_of::<HIDD_ATTRIBUTES>() as u32,
            ..Default::default()
        };
        // SAFETY: `handle` 為有效開啟的 HID HANDLE，`attrs.Size` 已初始化。
        let ok = unsafe { HidD_GetAttributes(handle, &mut attrs) };
        ok && attrs.VendorID == SWITCH_PRO_VENDOR_ID && attrs.ProductID == SWITCH_PRO_PRODUCT_ID
    }

    fn initialize_switch_pro_usb(handle: HANDLE) -> bool {
        let mut scratch = [0u8; HID_PACKET_LEN];
        for step in [
            &[0x80u8, 0x01][..],
            &[0x80, 0x02][..],
            &[0x80, 0x03][..],
            &[0x80, 0x02][..],
            &[0x80, 0x04][..],
        ] {
            let mut pkt = [0u8; HID_PACKET_LEN];
            pkt[..step.len()].copy_from_slice(step);
            if !write_overlapped(handle, &pkt, IO_TIMEOUT_MS) {
                return false;
            }
            let _ = read_overlapped(handle, &mut scratch, IO_TIMEOUT_MS);
        }

        // 設定輸入報告模式為 0x30（完整即時按鍵與搖桿串流），並點亮 Player 1 指示燈。
        send_subcommand(handle, 0, 0x03, &[0x30]);
        thread::sleep(Duration::from_millis(10));
        send_subcommand(handle, 1, 0x30, &[0x01]);
        true
    }

    fn send_subcommand(handle: HANDLE, counter: u8, subcmd: u8, data: &[u8]) {
        let mut pkt = [0u8; HID_PACKET_LEN];
        pkt[0] = 0x01;
        pkt[1] = counter & 0x0F;
        pkt[2..10].copy_from_slice(&NEUTRAL_RUMBLE);
        pkt[10] = subcmd;
        let copy_len = data.len().min(HID_PACKET_LEN - 11);
        pkt[11..11 + copy_len].copy_from_slice(&data[..copy_len]);
        let _ = write_overlapped(handle, &pkt, IO_TIMEOUT_MS);
    }

    enum IoOutcome {
        Timeout,
        Failed,
    }

    fn write_overlapped(handle: HANDLE, data: &[u8], timeout_ms: u32) -> bool {
        // SAFETY: 建立手動重置事件並以 `OVERLAPPED` 同步等待或取消後才返回，確保緩衝區不會懸空。
        unsafe {
            let Ok(event) = CreateEventW(None, true, false, None) else {
                return false;
            };
            let _event_guard = OwnedHandle(event);
            let mut ov = OVERLAPPED {
                hEvent: event,
                ..Default::default()
            };
            let mut transferred = 0u32;
            let res = WriteFile(handle, Some(data), Some(&mut transferred), Some(&mut ov));
            if res.is_ok() {
                return true;
            }
            if GetLastError() != ERROR_IO_PENDING {
                return false;
            }
            if WaitForSingleObject(event, timeout_ms) != WAIT_OBJECT_0 {
                let _ = CancelIo(handle);
                let _ = GetOverlappedResult(handle, &ov, &mut transferred, true);
                return false;
            }
            GetOverlappedResult(handle, &ov, &mut transferred, false).is_ok()
        }
    }

    fn read_overlapped(
        handle: HANDLE,
        buf: &mut [u8],
        timeout_ms: u32,
    ) -> Result<usize, IoOutcome> {
        // SAFETY: `buf` 在整個 `OVERLAPPED` I/O 完成或 `CancelIo` 完成前保持有效且獨佔。
        unsafe {
            let event = CreateEventW(None, true, false, None).map_err(|_| IoOutcome::Failed)?;
            let _event_guard = OwnedHandle(event);
            let mut ov = OVERLAPPED {
                hEvent: event,
                ..Default::default()
            };
            let mut transferred = 0u32;
            let res = ReadFile(handle, Some(buf), Some(&mut transferred), Some(&mut ov));
            if res.is_ok() {
                return Ok(transferred as usize);
            }
            if GetLastError() != ERROR_IO_PENDING {
                return Err(IoOutcome::Failed);
            }
            if WaitForSingleObject(event, timeout_ms) != WAIT_OBJECT_0 {
                let _ = CancelIo(handle);
                let _ = GetOverlappedResult(handle, &ov, &mut transferred, true);
                return Err(IoOutcome::Timeout);
            }
            GetOverlappedResult(handle, &ov, &mut transferred, false)
                .map(|()| transferred as usize)
                .map_err(|_| IoOutcome::Failed)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{is_switch_pro_usb, parse_switch_pro_report_30};
    use crate::api::ButtonType;

    #[test]
    fn identifies_switch_pro_usb_vid_pid() {
        assert!(is_switch_pro_usb(Some(0x057E), Some(0x2009)));
        assert!(!is_switch_pro_usb(Some(0x045E), Some(0x028E)));
        assert!(!is_switch_pro_usb(None, Some(0x2009)));
    }

    #[test]
    fn parses_switch_pro_buttons_and_dpad_from_report_30() {
        let mut report = [0u8; 64];
        report[0] = 0x30;
        // 置中類比搖桿 (X=0x800, Y=0x7F0)
        report[6] = 0x00;
        report[7] = 0x08;
        report[8] = 0x7F;
        // A (0x08) + B (0x04) | Start (0x02) + Select (0x01) | Up (0x02) + Right (0x04)
        report[3] = 0x08 | 0x04;
        report[4] = 0x01 | 0x02;
        report[5] = 0x02 | 0x04;

        let snapshot = parse_switch_pro_report_30(&report).expect("valid 0x30 report");
        assert_eq!(
            snapshot.to_default_mask(),
            ButtonType::A.mask()
                | ButtonType::B.mask()
                | ButtonType::Start.mask()
                | ButtonType::Select.mask()
                | ButtonType::Up.mask()
                | ButtonType::Right.mask()
        );
    }

    #[test]
    fn parses_switch_pro_left_stick_with_deadzone() {
        let mut report = [0u8; 16];
        report[0] = 0x30;
        // 左下推到底：X=0x200 (512), Y=0x200 (512)
        report[6] = 0x00;
        report[7] = 0x02;
        report[8] = 0x20;
        assert_eq!(
            parse_switch_pro_report_30(&report).map(|s| s.to_default_mask()),
            Some(ButtonType::Left.mask() | ButtonType::Down.mask())
        );

        // 非按鍵輸入報告不該誤解碼
        report[0] = 0x81;
        assert!(parse_switch_pro_report_30(&report).is_none());
    }
}

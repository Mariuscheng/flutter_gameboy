// 桌面端 USB 手把支援模組（僅在 Windows / macOS / Linux 啟用 gilrs，行動端與 Web 退化為 no-op）

use crate::api::{ALL_BUTTONS, ButtonType};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

pub const DEFAULT_ANALOG_DEADZONE: f32 = 0.35;
const HAT_AXIS_THRESHOLD: f32 = 0.5;
const CAPTURE_AXIS_THRESHOLD: f32 = 0.65;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GamepadState {
    UnsupportedPlatform,
    Disconnected,
    Connected { device_name: String, mask: u8 },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GamepadDeviceInfo {
    pub id: u32,
    pub device_key: String,
    pub name: String,
    pub os_name: String,
    pub vendor_id: Option<u16>,
    pub product_id: Option<u16>,
    pub mapping_source: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GamepadButtonBindingInfo {
    pub button: ButtonType,
    pub binding_id: String,
    pub label: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GamepadProfileInfo {
    pub device_key: String,
    pub device_name: String,
    pub bindings: Vec<GamepadButtonBindingInfo>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GamepadCapturedInput {
    pub device_key: String,
    pub device_name: String,
    pub binding_id: String,
    pub label: String,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct InputMerger {
    ui_mask: u8,
    gamepad_mask: u8,
    last_input_revision: i32,
}

impl InputMerger {
    pub(crate) fn combined_mask(self) -> u8 {
        self.ui_mask | self.gamepad_mask
    }

    pub(crate) fn sync_ui_mask(&mut self, pressed_mask: u8, revision: i32) -> Option<u8> {
        if revision < self.last_input_revision {
            return None;
        }
        self.last_input_revision = revision;
        self.ui_mask = pressed_mask;
        Some(self.combined_mask())
    }

    pub(crate) fn set_ui_button(&mut self, button: ButtonType, pressed: bool) -> u8 {
        if pressed {
            self.ui_mask |= button.mask();
        } else {
            self.ui_mask &= !button.mask();
        }
        self.combined_mask()
    }

    pub(crate) fn set_gamepad_mask(&mut self, gamepad_mask: u8) -> u8 {
        self.gamepad_mask = gamepad_mask;
        self.combined_mask()
    }
}

#[derive(Debug, Default)]
pub(crate) struct DeviceMaskTracker {
    masks: BTreeMap<usize, u8>,
}

impl DeviceMaskTracker {
    pub(crate) fn remove_device(&mut self, id: usize) {
        self.masks.remove(&id);
    }

    pub(crate) fn replace_connected<I>(&mut self, devices: I) -> u8
    where
        I: IntoIterator<Item = (usize, u8)>,
    {
        self.masks.clear();
        let mut combined = 0u8;
        for (id, mask) in devices {
            self.masks.insert(id, mask);
            combined |= mask;
        }
        combined
    }

    #[cfg(test)]
    pub(crate) fn combined_mask(&self) -> u8 {
        self.masks.values().copied().fold(0u8, |acc, mask| acc | mask)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum GamepadInputBinding {
    ButtonName(String),
    RawButtonCode(u32),
    AxisDirection { axis_name: String, positive: bool },
}

impl GamepadInputBinding {
    pub(crate) fn parse_id(raw: &str) -> Option<Self> {
        if let Some(name) = raw.strip_prefix("btn:") {
            if name.trim().is_empty() {
                return None;
            }
            return Some(Self::ButtonName(name.to_owned()));
        }
        if let Some(code_str) = raw.strip_prefix("raw:") {
            let code = code_str.parse::<u32>().ok()?;
            return Some(Self::RawButtonCode(code));
        }
        if let Some(rest) = raw.strip_prefix("axis:") {
            let (axis_name, sign) = rest.rsplit_once(':')?;
            if axis_name.trim().is_empty() {
                return None;
            }
            let positive = match sign {
                "+" => true,
                "-" => false,
                _ => return None,
            };
            return Some(Self::AxisDirection {
                axis_name: axis_name.to_owned(),
                positive,
            });
        }
        None
    }

    pub(crate) fn to_id(&self) -> String {
        match self {
            Self::ButtonName(name) => format!("btn:{name}"),
            Self::RawButtonCode(code) => format!("raw:{code}"),
            Self::AxisDirection {
                axis_name,
                positive,
            } => {
                let sign = if *positive { "+" } else { "-" };
                format!("axis:{axis_name}:{sign}")
            }
        }
    }

    pub(crate) fn label(&self) -> String {
        match self {
            Self::ButtonName(name) => human_button_label(name),
            Self::RawButtonCode(code) => format!("原始按鍵 #{code}"),
            Self::AxisDirection {
                axis_name,
                positive,
            } => human_axis_label(axis_name, *positive),
        }
    }
}

fn human_button_label(name: &str) -> String {
    match name {
        "South" => "下方鍵 (South)".to_owned(),
        "East" => "右側鍵 (East)".to_owned(),
        "West" => "左側鍵 (West)".to_owned(),
        "North" => "上方鍵 (North)".to_owned(),
        "Start" => "Start".to_owned(),
        "Select" => "Select / Back".to_owned(),
        "Mode" => "Home / Mode".to_owned(),
        "LeftTrigger" => "L / LB".to_owned(),
        "RightTrigger" => "R / RB".to_owned(),
        "LeftTrigger2" => "ZL / LT".to_owned(),
        "RightTrigger2" => "ZR / RT".to_owned(),
        "LeftThumb" => "左搖桿下壓 (L3)".to_owned(),
        "RightThumb" => "右搖桿下壓 (R3)".to_owned(),
        "DPadUp" => "十字鍵 上".to_owned(),
        "DPadDown" => "十字鍵 下".to_owned(),
        "DPadLeft" => "十字鍵 左".to_owned(),
        "DPadRight" => "十字鍵 右".to_owned(),
        other => other.to_owned(),
    }
}

fn human_axis_label(axis_name: &str, positive: bool) -> String {
    match (axis_name, positive) {
        ("LeftStickX", false) => "左搖桿 左".to_owned(),
        ("LeftStickX", true) => "左搖桿 右".to_owned(),
        ("LeftStickY", true) => "左搖桿 上".to_owned(),
        ("LeftStickY", false) => "左搖桿 下".to_owned(),
        ("RightStickX", false) => "右搖桿 左".to_owned(),
        ("RightStickX", true) => "右搖桿 右".to_owned(),
        ("RightStickY", true) => "右搖桿 上".to_owned(),
        ("RightStickY", false) => "右搖桿 下".to_owned(),
        ("DPadX", false) => "HAT 左".to_owned(),
        ("DPadX", true) => "HAT 右".to_owned(),
        ("DPadY", true) => "HAT 上".to_owned(),
        ("DPadY", false) => "HAT 下".to_owned(),
        (other, true) => format!("{other} (+)"),
        (other, false) => format!("{other} (-)"),
    }
}

fn button_type_storage_key(button: ButtonType) -> &'static str {
    match button {
        ButtonType::A => "A",
        ButtonType::B => "B",
        ButtonType::Start => "Start",
        ButtonType::Select => "Select",
        ButtonType::Up => "Up",
        ButtonType::Down => "Down",
        ButtonType::Left => "Left",
        ButtonType::Right => "Right",
    }
}

fn default_binding_id(button: ButtonType) -> &'static str {
    match button {
        ButtonType::A => "btn:East",
        ButtonType::B => "btn:South",
        ButtonType::Start => "btn:Start",
        ButtonType::Select => "btn:Select",
        ButtonType::Up => "btn:DPadUp",
        ButtonType::Down => "btn:DPadDown",
        ButtonType::Left => "btn:DPadLeft",
        ButtonType::Right => "btn:DPadRight",
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct GamepadProfile {
    pub(crate) device_key: String,
    pub(crate) device_name: String,
    pub(crate) bindings: BTreeMap<String, String>,
}

impl GamepadProfile {
    pub(crate) fn default_for(device_key: &str, device_name: &str) -> Self {
        let mut bindings = BTreeMap::new();
        for button in ALL_BUTTONS {
            bindings.insert(
                button_type_storage_key(button).to_owned(),
                default_binding_id(button).to_owned(),
            );
        }
        Self {
            device_key: device_key.to_owned(),
            device_name: device_name.to_owned(),
            bindings,
        }
    }

    pub(crate) fn binding_id_for(&self, button: ButtonType) -> &str {
        self.bindings
            .get(button_type_storage_key(button))
            .map(String::as_str)
            .filter(|id| GamepadInputBinding::parse_id(id).is_some())
            .unwrap_or_else(|| default_binding_id(button))
    }

    pub(crate) fn binding_for(&self, button: ButtonType) -> GamepadInputBinding {
        GamepadInputBinding::parse_id(self.binding_id_for(button)).unwrap_or_else(|| {
            GamepadInputBinding::ButtonName(
                default_binding_id(button)
                    .trim_start_matches("btn:")
                    .to_owned(),
            )
        })
    }

    pub(crate) fn set_binding(
        &mut self,
        button: ButtonType,
        binding_id: &str,
    ) -> Result<(), String> {
        if GamepadInputBinding::parse_id(binding_id).is_none() {
            return Err(format!("無效的手把按鍵綁定代碼：{binding_id}"));
        }
        self.bindings
            .insert(button_type_storage_key(button).to_owned(), binding_id.to_owned());
        Ok(())
    }

    pub(crate) fn to_profile_info(&self) -> GamepadProfileInfo {
        let bindings = ALL_BUTTONS
            .into_iter()
            .map(|button| {
                let parsed = self.binding_for(button);
                GamepadButtonBindingInfo {
                    button,
                    binding_id: parsed.to_id(),
                    label: parsed.label(),
                }
            })
            .collect();
        GamepadProfileInfo {
            device_key: self.device_key.clone(),
            device_name: self.device_name.clone(),
            bindings,
        }
    }
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct GamepadProfileStore {
    profiles: BTreeMap<String, GamepadProfile>,
}

impl GamepadProfileStore {
    pub(crate) fn load_default() -> Self {
        let Some(path) = default_config_path() else {
            return Self::default();
        };
        Self::load_from_path(&path).unwrap_or_default()
    }

    pub(crate) fn save_default(&self) -> Result<(), String> {
        let Some(path) = default_config_path() else {
            return Ok(());
        };
        self.save_to_path(&path)
    }

    pub(crate) fn load_from_path(path: &Path) -> Result<Self, String> {
        let content = std::fs::read_to_string(path)
            .map_err(|e| format!("讀取手把設定檔失敗 '{}': {e}", path.display()))?;
        serde_json::from_str(&content)
            .map_err(|e| format!("解析手把設定檔失敗 '{}': {e}", path.display()))
    }

    pub(crate) fn save_to_path(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("建立手把設定資料夾失敗 '{}': {e}", parent.display()))?;
        }
        let json = serde_json::to_string_pretty(self)
            .map_err(|e| format!("序列化手把設定失敗: {e}"))?;
        std::fs::write(path, json)
            .map_err(|e| format!("寫入手把設定檔失敗 '{}': {e}", path.display()))
    }

    pub(crate) fn profile_for(&self, device_key: &str, device_name: &str) -> GamepadProfile {
        self.profiles
            .get(device_key)
            .cloned()
            .unwrap_or_else(|| GamepadProfile::default_for(device_key, device_name))
    }

    pub(crate) fn set_binding(
        &mut self,
        device_key: &str,
        device_name: &str,
        button: ButtonType,
        binding_id: &str,
    ) -> Result<GamepadProfile, String> {
        let mut profile = self.profile_for(device_key, device_name);
        profile.device_name = device_name.to_owned();
        profile.set_binding(button, binding_id)?;
        self.profiles.insert(device_key.to_owned(), profile.clone());
        Ok(profile)
    }

    pub(crate) fn reset_profile(&mut self, device_key: &str) {
        self.profiles.remove(device_key);
    }
}

pub(crate) fn device_key_for(
    vendor_id: Option<u16>,
    product_id: Option<u16>,
    name: &str,
) -> String {
    match (vendor_id, product_id) {
        (Some(vid), Some(pid)) => format!("usb:{vid:04x}:{pid:04x}"),
        _ => format!("name:{}", name.trim()),
    }
}

fn default_config_path() -> Option<PathBuf> {
    #[cfg(target_os = "windows")]
    {
        std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .map(|dir| dir.join("flutter_gameboy").join("gamepad_mappings.json"))
    }
    #[cfg(target_os = "macos")]
    {
        std::env::var_os("HOME").map(PathBuf::from).map(|dir| {
            dir.join("Library")
                .join("Application Support")
                .join("flutter_gameboy")
                .join("gamepad_mappings.json")
        })
    }
    #[cfg(target_os = "linux")]
    {
        std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
            .map(|dir| dir.join("flutter_gameboy").join("gamepad_mappings.json"))
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
    {
        None
    }
}

#[derive(Debug)]
pub(crate) struct GamepadManager {
    backend: platform::PlatformGamepadBackend,
    profiles: GamepadProfileStore,
    state: GamepadState,
    current_mask: u8,
}

impl Default for GamepadManager {
    fn default() -> Self {
        Self::new()
    }
}

impl GamepadManager {
    pub(crate) fn new() -> Self {
        Self::with_options(true, GamepadProfileStore::load_default())
    }

    pub(crate) fn with_options(enable_hid_bridge: bool, profiles: GamepadProfileStore) -> Self {
        let mut manager = Self {
            backend: platform::PlatformGamepadBackend::new(enable_hid_bridge),
            profiles,
            state: initial_gamepad_state(),
            current_mask: 0,
        };
        manager.poll();
        manager
    }

    pub(crate) fn poll(&mut self) -> u8 {
        let (state, mask) = self.backend.poll(&self.profiles);
        self.state = state;
        self.current_mask = mask;
        mask
    }

    pub(crate) fn state(&self) -> GamepadState {
        self.state.clone()
    }

    pub(crate) fn list_connected_devices(&self) -> Vec<GamepadDeviceInfo> {
        self.backend.list_connected_devices()
    }

    pub(crate) fn get_profile(&self, device_key: &str, device_name: &str) -> GamepadProfileInfo {
        self.profiles
            .profile_for(device_key, device_name)
            .to_profile_info()
    }

    pub(crate) fn set_button_binding(
        &mut self,
        device_key: &str,
        device_name: &str,
        button: ButtonType,
        binding_id: &str,
    ) -> Result<GamepadProfileInfo, String> {
        let profile = self
            .profiles
            .set_binding(device_key, device_name, button, binding_id)?;
        self.profiles.save_default()?;
        Ok(profile.to_profile_info())
    }

    pub(crate) fn reset_profile(
        &mut self,
        device_key: &str,
        device_name: &str,
    ) -> Result<GamepadProfileInfo, String> {
        self.profiles.reset_profile(device_key);
        self.profiles.save_default()?;
        Ok(self.get_profile(device_key, device_name))
    }

    pub(crate) fn begin_capture(&mut self) {
        self.backend.begin_capture();
    }

    pub(crate) fn poll_capture(&mut self) -> Option<GamepadCapturedInput> {
        self.backend.poll_capture()
    }
}

fn shared_manager() -> &'static Mutex<GamepadManager> {
    static MANAGER: OnceLock<Mutex<GamepadManager>> = OnceLock::new();
    MANAGER.get_or_init(|| Mutex::new(GamepadManager::new()))
}

pub(crate) fn poll_shared_gamepad() -> (GamepadState, u8) {
    let Ok(mut manager) = shared_manager().lock() else {
        return (initial_gamepad_state(), 0);
    };
    let mask = manager.poll();
    (manager.state(), mask)
}

pub(crate) fn shared_gamepad_state() -> GamepadState {
    let Ok(manager) = shared_manager().lock() else {
        return initial_gamepad_state();
    };
    manager.state()
}

pub(crate) fn list_shared_gamepads() -> Vec<GamepadDeviceInfo> {
    let Ok(manager) = shared_manager().lock() else {
        return Vec::new();
    };
    manager.list_connected_devices()
}

pub(crate) fn detect_connected_gamepads_once() -> Vec<GamepadDeviceInfo> {
    let Ok(mut manager) = shared_manager().lock() else {
        return Vec::new();
    };
    let _ = manager.poll();
    let mut devices = manager.list_connected_devices();

    // Windows WGI 在首次初始化後可能需要數十毫秒才會收到現有裝置的列舉事件。
    if devices.is_empty() && is_desktop_supported() {
        for _ in 0..8 {
            std::thread::sleep(std::time::Duration::from_millis(15));
            let _ = manager.poll();
            devices = manager.list_connected_devices();
            if !devices.is_empty() {
                break;
            }
        }
    }

    devices
}

pub(crate) fn get_shared_gamepad_profile(
    device_key: &str,
    device_name: &str,
) -> GamepadProfileInfo {
    let Ok(manager) = shared_manager().lock() else {
        return GamepadProfile::default_for(device_key, device_name).to_profile_info();
    };
    manager.get_profile(device_key, device_name)
}

pub(crate) fn set_shared_gamepad_binding(
    device_key: &str,
    device_name: &str,
    button: ButtonType,
    binding_id: &str,
) -> Result<GamepadProfileInfo, String> {
    let mut manager = shared_manager()
        .lock()
        .map_err(|_| "無法鎖定手把管理服務".to_owned())?;
    manager.set_button_binding(device_key, device_name, button, binding_id)
}

pub(crate) fn reset_shared_gamepad_profile(
    device_key: &str,
    device_name: &str,
) -> Result<GamepadProfileInfo, String> {
    let mut manager = shared_manager()
        .lock()
        .map_err(|_| "無法鎖定手把管理服務".to_owned())?;
    manager.reset_profile(device_key, device_name)
}

pub(crate) fn begin_shared_gamepad_capture() {
    if let Ok(mut manager) = shared_manager().lock() {
        manager.begin_capture();
    }
}

pub(crate) fn poll_shared_gamepad_capture() -> Option<GamepadCapturedInput> {
    let Ok(mut manager) = shared_manager().lock() else {
        return None;
    };
    manager.poll_capture()
}

pub(crate) fn is_desktop_supported() -> bool {
    cfg!(any(
        target_os = "windows",
        target_os = "macos",
        target_os = "linux"
    ))
}

pub(crate) fn normalize_analog_axes(x: f32, y: f32, deadzone: f32) -> u8 {
    let threshold = if deadzone.is_finite() {
        deadzone.clamp(0.05, 0.95)
    } else {
        DEFAULT_ANALOG_DEADZONE
    };

    let mut mask = 0u8;
    if x.is_finite() {
        if x <= -threshold {
            mask |= ButtonType::Left.mask();
        } else if x >= threshold {
            mask |= ButtonType::Right.mask();
        }
    }
    if y.is_finite() {
        if y >= threshold {
            mask |= ButtonType::Up.mask();
        } else if y <= -threshold {
            mask |= ButtonType::Down.mask();
        }
    }
    mask
}

pub(crate) fn normalize_hat_axes(x: f32, y: f32) -> u8 {
    let mut mask = 0u8;
    if x.is_finite() {
        if x <= -HAT_AXIS_THRESHOLD {
            mask |= ButtonType::Left.mask();
        } else if x >= HAT_AXIS_THRESHOLD {
            mask |= ButtonType::Right.mask();
        }
    }
    if y.is_finite() {
        if y >= HAT_AXIS_THRESHOLD {
            mask |= ButtonType::Up.mask();
        } else if y <= -HAT_AXIS_THRESHOLD {
            mask |= ButtonType::Down.mask();
        }
    }
    mask
}

#[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
fn initial_gamepad_state() -> GamepadState {
    GamepadState::Disconnected
}

#[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
fn initial_gamepad_state() -> GamepadState {
    GamepadState::UnsupportedPlatform
}

#[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
mod platform {
    use super::{
        CAPTURE_AXIS_THRESHOLD, DEFAULT_ANALOG_DEADZONE, DeviceMaskTracker, GamepadCapturedInput,
        GamepadDeviceInfo, GamepadInputBinding, GamepadProfile, GamepadProfileStore, GamepadState,
        device_key_for, normalize_analog_axes, normalize_hat_axes,
    };
    use crate::api::ALL_BUTTONS;
    use crate::switch_pro_hid::{SwitchProHidReader, SwitchProSnapshot, is_switch_pro_usb};
    use gilrs::{Axis, Button, EventType, Gamepad, Gilrs, MappingSource};

    const NAMED_BUTTONS: [(Button, &str); 19] = [
        (Button::South, "South"),
        (Button::East, "East"),
        (Button::North, "North"),
        (Button::West, "West"),
        (Button::C, "C"),
        (Button::Z, "Z"),
        (Button::LeftTrigger, "LeftTrigger"),
        (Button::LeftTrigger2, "LeftTrigger2"),
        (Button::RightTrigger, "RightTrigger"),
        (Button::RightTrigger2, "RightTrigger2"),
        (Button::Select, "Select"),
        (Button::Start, "Start"),
        (Button::Mode, "Mode"),
        (Button::LeftThumb, "LeftThumb"),
        (Button::RightThumb, "RightThumb"),
        (Button::DPadUp, "DPadUp"),
        (Button::DPadDown, "DPadDown"),
        (Button::DPadLeft, "DPadLeft"),
        (Button::DPadRight, "DPadRight"),
    ];

    const NAMED_AXES: [(Axis, &str); 8] = [
        (Axis::LeftStickX, "LeftStickX"),
        (Axis::LeftStickY, "LeftStickY"),
        (Axis::LeftZ, "LeftZ"),
        (Axis::RightStickX, "RightStickX"),
        (Axis::RightStickY, "RightStickY"),
        (Axis::RightZ, "RightZ"),
        (Axis::DPadX, "DPadX"),
        (Axis::DPadY, "DPadY"),
    ];

    fn button_to_name(button: Button) -> Option<&'static str> {
        NAMED_BUTTONS
            .iter()
            .find(|(candidate, _)| *candidate == button)
            .map(|(_, name)| *name)
    }

    fn name_to_button(name: &str) -> Option<Button> {
        NAMED_BUTTONS
            .iter()
            .find(|(_, candidate)| *candidate == name)
            .map(|(button, _)| *button)
    }

    fn name_to_axis(name: &str) -> Option<Axis> {
        NAMED_AXES
            .iter()
            .find(|(_, candidate)| *candidate == name)
            .map(|(axis, _)| *axis)
    }

    fn axis_to_name(axis: Axis) -> Option<&'static str> {
        NAMED_AXES
            .iter()
            .find(|(candidate, _)| *candidate == axis)
            .map(|(_, name)| *name)
    }

    #[derive(Debug)]
    pub(super) struct PlatformGamepadBackend {
        gilrs: Option<Gilrs>,
        tracker: DeviceMaskTracker,
        switch_pro_hid: SwitchProHidReader,
        enable_hid_bridge: bool,
        prev_switch_snapshot: Option<SwitchProSnapshot>,
    }

    impl PlatformGamepadBackend {
        pub(super) fn new(enable_hid_bridge: bool) -> Self {
            Self {
                gilrs: Gilrs::new().ok(),
                tracker: DeviceMaskTracker::default(),
                switch_pro_hid: SwitchProHidReader::default(),
                enable_hid_bridge,
                prev_switch_snapshot: None,
            }
        }

        pub(super) fn poll(&mut self, profiles: &GamepadProfileStore) -> (GamepadState, u8) {
            let Some(gilrs) = self.gilrs.as_mut() else {
                self.switch_pro_hid.sync_device_presence(false);
                self.tracker.replace_connected([]);
                return (GamepadState::Disconnected, 0);
            };

            while let Some(event) = gilrs.next_event() {
                if matches!(event.event, EventType::Disconnected) {
                    self.tracker.remove_device(event.id.into());
                }
            }

            let mut primary_name = None;
            let mut has_switch_pro = false;
            let mut connected_devices = Vec::new();
            for (id, gamepad) in gilrs.gamepads() {
                if !gamepad.is_connected() {
                    continue;
                }
                if primary_name.is_none() {
                    primary_name = Some(gamepad.name().to_owned());
                }
                let device_key =
                    device_key_for(gamepad.vendor_id(), gamepad.product_id(), gamepad.name());
                let profile = profiles.profile_for(&device_key, gamepad.name());
                let switch_pro = is_switch_pro_usb(gamepad.vendor_id(), gamepad.product_id());
                has_switch_pro |= switch_pro;
                connected_devices.push((
                    id.into(),
                    read_gamepad_mask(&gamepad, &profile),
                    switch_pro,
                    profile,
                ));
            }

            if self.enable_hid_bridge {
                self.switch_pro_hid.sync_device_presence(has_switch_pro);
            }
            let switch_snapshot = if self.enable_hid_bridge {
                self.switch_pro_hid.current_snapshot()
            } else {
                None
            };

            let connected_masks =
                connected_devices
                    .into_iter()
                    .map(|(id, mask, is_switch_pro, profile)| {
                        let effective = if is_switch_pro
                            && let Some(snapshot) = switch_snapshot
                        {
                            mask | read_switch_snapshot_mask(snapshot, &profile)
                        } else {
                            mask
                        };
                        (id, effective)
                    });

            let combined_mask = self.tracker.replace_connected(connected_masks);
            gilrs.inc();

            if let Some(device_name) = primary_name {
                (
                    GamepadState::Connected {
                        device_name,
                        mask: combined_mask,
                    },
                    combined_mask,
                )
            } else {
                (GamepadState::Disconnected, 0)
            }
        }

        pub(super) fn list_connected_devices(&self) -> Vec<GamepadDeviceInfo> {
            let Some(gilrs) = self.gilrs.as_ref() else {
                return Vec::new();
            };

            gilrs
                .gamepads()
                .filter(|(_, gamepad)| gamepad.is_connected())
                .map(|(id, gamepad)| {
                    let numeric_id: usize = id.into();
                    let name = gamepad.name().to_owned();
                    let vendor_id = gamepad.vendor_id();
                    let product_id = gamepad.product_id();
                    GamepadDeviceInfo {
                        id: numeric_id as u32,
                        device_key: device_key_for(vendor_id, product_id, &name),
                        name,
                        os_name: gamepad.os_name().to_owned(),
                        vendor_id,
                        product_id,
                        mapping_source: mapping_source_label(gamepad.mapping_source()).to_owned(),
                    }
                })
                .collect()
        }

        pub(super) fn begin_capture(&mut self) {
            if let Some(gilrs) = self.gilrs.as_mut() {
                while gilrs.next_event().is_some() {}
                gilrs.inc();
            }
            self.prev_switch_snapshot = if self.enable_hid_bridge {
                self.switch_pro_hid.current_snapshot()
            } else {
                None
            };
        }

        pub(super) fn poll_capture(&mut self) -> Option<GamepadCapturedInput> {
            let gilrs = self.gilrs.as_mut()?;

            while let Some(event) = gilrs.next_event() {
                let Some(gamepad) = gilrs.connected_gamepad(event.id) else {
                    continue;
                };
                let device_name = gamepad.name().to_owned();
                let device_key =
                    device_key_for(gamepad.vendor_id(), gamepad.product_id(), &device_name);

                let captured_binding = match event.event {
                    EventType::ButtonPressed(button, code) => {
                        if let Some(name) = button_to_name(button) {
                            Some(GamepadInputBinding::ButtonName(name.to_owned()))
                        } else {
                            Some(GamepadInputBinding::RawButtonCode(code.into_u32()))
                        }
                    }
                    EventType::AxisChanged(axis, value, _)
                        if (axis.is_stick() || matches!(axis, Axis::DPadX | Axis::DPadY))
                            && value.abs() >= CAPTURE_AXIS_THRESHOLD =>
                    {
                        axis_to_name(axis).map(|name| GamepadInputBinding::AxisDirection {
                            axis_name: name.to_owned(),
                            positive: value > 0.0,
                        })
                    }
                    _ => None,
                };

                if let Some(binding) = captured_binding {
                    gilrs.inc();
                    return Some(GamepadCapturedInput {
                        device_key,
                        device_name,
                        binding_id: binding.to_id(),
                        label: binding.label(),
                    });
                }
            }
            gilrs.inc();

            if self.enable_hid_bridge
                && let Some(current) = self.switch_pro_hid.current_snapshot()
            {
                let previous = self.prev_switch_snapshot.unwrap_or_default();
                self.prev_switch_snapshot = Some(current);
                if let Some(binding) = detect_switch_snapshot_capture(previous, current)
                    && let Some(device) = self
                        .list_connected_devices()
                        .into_iter()
                        .find(|d| is_switch_pro_usb(d.vendor_id, d.product_id))
                {
                    return Some(GamepadCapturedInput {
                        device_key: device.device_key,
                        device_name: device.name,
                        binding_id: binding.to_id(),
                        label: binding.label(),
                    });
                }
            }

            None
        }
    }

    fn detect_switch_snapshot_capture(
        previous: SwitchProSnapshot,
        current: SwitchProSnapshot,
    ) -> Option<GamepadInputBinding> {
        for (_, name) in NAMED_BUTTONS {
            if !previous.is_button_pressed(name) && current.is_button_pressed(name) {
                return Some(GamepadInputBinding::ButtonName(name.to_owned()));
            }
        }
        if previous.left_stick_x.abs() < CAPTURE_AXIS_THRESHOLD
            && current.left_stick_x.abs() >= CAPTURE_AXIS_THRESHOLD
        {
            return Some(GamepadInputBinding::AxisDirection {
                axis_name: "LeftStickX".to_owned(),
                positive: current.left_stick_x > 0.0,
            });
        }
        if previous.left_stick_y.abs() < CAPTURE_AXIS_THRESHOLD
            && current.left_stick_y.abs() >= CAPTURE_AXIS_THRESHOLD
        {
            return Some(GamepadInputBinding::AxisDirection {
                axis_name: "LeftStickY".to_owned(),
                positive: current.left_stick_y > 0.0,
            });
        }
        None
    }

    fn mapping_source_label(source: MappingSource) -> &'static str {
        match source {
            MappingSource::SdlMappings => "SdlMappings",
            MappingSource::Driver => "Driver",
            MappingSource::None => "None",
        }
    }

    fn is_gilrs_binding_pressed(gamepad: &Gamepad<'_>, binding: &GamepadInputBinding) -> bool {
        match binding {
            GamepadInputBinding::ButtonName(name) => {
                name_to_button(name).is_some_and(|btn| gamepad.is_pressed(btn))
            }
            GamepadInputBinding::RawButtonCode(raw) => gamepad
                .state()
                .buttons()
                .any(|(code, data)| code.into_u32() == *raw && data.is_pressed()),
            GamepadInputBinding::AxisDirection {
                axis_name,
                positive,
            } => name_to_axis(axis_name).is_some_and(|axis| {
                let value = gamepad.value(axis);
                if *positive {
                    value >= DEFAULT_ANALOG_DEADZONE
                } else {
                    value <= -DEFAULT_ANALOG_DEADZONE
                }
            }),
        }
    }

    fn read_gamepad_mask(gamepad: &Gamepad<'_>, profile: &GamepadProfile) -> u8 {
        let mut mask = 0u8;
        for target_button in ALL_BUTTONS {
            let binding = profile.binding_for(target_button);
            if is_gilrs_binding_pressed(gamepad, &binding) {
                mask |= target_button.mask();
            }
        }

        // 左類比搖桿與 HAT 軸持續作為方向鍵的輔助來源，確保隨插即用。
        mask |= normalize_hat_axes(gamepad.value(Axis::DPadX), gamepad.value(Axis::DPadY));
        mask |= normalize_analog_axes(
            gamepad.value(Axis::LeftStickX),
            gamepad.value(Axis::LeftStickY),
            DEFAULT_ANALOG_DEADZONE,
        );
        mask
    }

    fn read_switch_snapshot_mask(snapshot: SwitchProSnapshot, profile: &GamepadProfile) -> u8 {
        let mut mask = 0u8;
        for target_button in ALL_BUTTONS {
            let pressed = match profile.binding_for(target_button) {
                GamepadInputBinding::ButtonName(name) => snapshot.is_button_pressed(&name),
                GamepadInputBinding::AxisDirection {
                    axis_name,
                    positive,
                } => {
                    let value = snapshot.axis_value(&axis_name);
                    if positive {
                        value >= DEFAULT_ANALOG_DEADZONE
                    } else {
                        value <= -DEFAULT_ANALOG_DEADZONE
                    }
                }
                GamepadInputBinding::RawButtonCode(_) => false,
            };
            if pressed {
                mask |= target_button.mask();
            }
        }
        mask |= normalize_analog_axes(
            snapshot.left_stick_x,
            snapshot.left_stick_y,
            DEFAULT_ANALOG_DEADZONE,
        );
        mask
    }
}

#[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
mod platform {
    use super::{
        GamepadCapturedInput, GamepadDeviceInfo, GamepadProfileStore, GamepadState,
    };

    #[derive(Debug)]
    pub(super) struct PlatformGamepadBackend;

    impl PlatformGamepadBackend {
        pub(super) fn new(_enable_hid_bridge: bool) -> Self {
            Self
        }

        pub(super) fn poll(&mut self, _profiles: &GamepadProfileStore) -> (GamepadState, u8) {
            (GamepadState::UnsupportedPlatform, 0)
        }

        pub(super) fn list_connected_devices(&self) -> Vec<GamepadDeviceInfo> {
            Vec::new()
        }

        pub(super) fn begin_capture(&mut self) {}

        pub(super) fn poll_capture(&mut self) -> Option<GamepadCapturedInput> {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        DEFAULT_ANALOG_DEADZONE, DeviceMaskTracker, GamepadInputBinding, GamepadManager,
        GamepadProfileStore, GamepadState, InputMerger, detect_connected_gamepads_once,
        device_key_for, normalize_analog_axes, normalize_hat_axes,
    };
    use crate::api::ButtonType;

    #[test]
    fn input_merger_ors_ui_and_gamepad_without_overwriting() {
        let mut merger = InputMerger::default();

        assert_eq!(merger.set_gamepad_mask(ButtonType::A.mask()), 0x01);
        assert_eq!(
            merger.sync_ui_mask(ButtonType::Right.mask(), 1),
            Some(ButtonType::A.mask() | ButtonType::Right.mask())
        );

        assert_eq!(merger.sync_ui_mask(0, 2), Some(ButtonType::A.mask()));
        assert_eq!(merger.sync_ui_mask(ButtonType::Start.mask(), 1), None);
        assert_eq!(merger.combined_mask(), ButtonType::A.mask());

        assert_eq!(
            merger.set_ui_button(ButtonType::B, true),
            ButtonType::A.mask() | ButtonType::B.mask()
        );
        assert_eq!(
            merger.set_ui_button(ButtonType::B, false),
            ButtonType::A.mask()
        );

        assert_eq!(merger.sync_ui_mask(ButtonType::Up.mask(), 3), Some(0x11));
        assert_eq!(merger.set_gamepad_mask(0), ButtonType::Up.mask());
    }

    #[test]
    fn analog_stick_respects_deadzone_and_direction_signs() {
        assert_eq!(
            normalize_analog_axes(0.34, -0.34, DEFAULT_ANALOG_DEADZONE),
            0
        );
        assert_eq!(
            normalize_analog_axes(-0.1, 0.2, DEFAULT_ANALOG_DEADZONE),
            0
        );
        assert_eq!(
            normalize_analog_axes(f32::NAN, f32::INFINITY, DEFAULT_ANALOG_DEADZONE),
            0
        );

        assert_eq!(
            normalize_analog_axes(-0.35, 0.35, DEFAULT_ANALOG_DEADZONE),
            ButtonType::Left.mask() | ButtonType::Up.mask()
        );
        assert_eq!(
            normalize_analog_axes(0.8, -0.9, DEFAULT_ANALOG_DEADZONE),
            ButtonType::Right.mask() | ButtonType::Down.mask()
        );
    }

    #[test]
    fn hat_axes_convert_to_dpad_mask() {
        assert_eq!(normalize_hat_axes(0.0, 0.0), 0);
        assert_eq!(normalize_hat_axes(-1.0, 0.0), ButtonType::Left.mask());
        assert_eq!(normalize_hat_axes(1.0, 0.0), ButtonType::Right.mask());
        assert_eq!(normalize_hat_axes(0.0, 1.0), ButtonType::Up.mask());
        assert_eq!(normalize_hat_axes(0.0, -1.0), ButtonType::Down.mask());
    }

    #[test]
    fn device_mask_tracker_clears_disconnected_controller_bits() {
        let mut tracker = DeviceMaskTracker::default();

        assert_eq!(
            tracker.replace_connected([
                (0, ButtonType::Right.mask() | ButtonType::A.mask()),
                (1, ButtonType::B.mask()),
            ]),
            ButtonType::Right.mask() | ButtonType::A.mask() | ButtonType::B.mask()
        );

        tracker.remove_device(0);
        assert_eq!(tracker.combined_mask(), ButtonType::B.mask());
        assert_eq!(tracker.replace_connected([]), 0);
    }

    #[test]
    fn binding_id_roundtrips_and_profile_store_persists_json() {
        for raw in [
            "btn:East",
            "raw:1234",
            "axis:LeftStickX:-",
            "axis:LeftStickY:+",
        ] {
            let parsed = GamepadInputBinding::parse_id(raw).expect("valid binding id");
            assert_eq!(parsed.to_id(), raw);
        }
        assert!(GamepadInputBinding::parse_id("bad_format").is_none());

        let key = device_key_for(Some(0x045E), Some(0x028E), "Xbox Controller");
        assert_eq!(key, "usb:045e:028e");

        let mut store = GamepadProfileStore::default();
        store
            .set_binding(&key, "Xbox Controller", ButtonType::A, "btn:South")
            .expect("set A binding");
        store
            .set_binding(&key, "Xbox Controller", ButtonType::B, "btn:West")
            .expect("set B binding");

        let temp_dir = std::env::temp_dir().join("flutter_gameboy_gamepad_test");
        let temp_file = temp_dir.join("mappings.json");
        store.save_to_path(&temp_file).expect("save profile store");

        let loaded = GamepadProfileStore::load_from_path(&temp_file).expect("load profile store");
        let profile = loaded.profile_for(&key, "Xbox Controller");
        assert_eq!(profile.binding_id_for(ButtonType::A), "btn:South");
        assert_eq!(profile.binding_id_for(ButtonType::B), "btn:West");
        assert_eq!(profile.binding_id_for(ButtonType::Start), "btn:Start");

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn gamepad_manager_initializes_and_lists_devices_without_panicking() {
        let mut manager = GamepadManager::with_options(false, GamepadProfileStore::default());
        let _ = manager.poll();
        let devices = detect_connected_gamepads_once();
        let state = manager.state();

        if cfg!(any(
            target_os = "windows",
            target_os = "macos",
            target_os = "linux"
        )) {
            assert!(!matches!(state, GamepadState::UnsupportedPlatform));
        } else {
            assert_eq!(state, GamepadState::UnsupportedPlatform);
            assert!(devices.is_empty());
        }
    }
}

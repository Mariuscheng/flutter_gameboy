use crate::cpu::{CpuState, InterruptMasterState};
use crate::gameboy::GameBoy;
pub use crate::gamepad::{
    GamepadButtonBindingInfo, GamepadCapturedInput, GamepadDeviceInfo, GamepadProfileInfo,
};
use crate::gamepad::{
    GamepadState, InputMerger, begin_shared_gamepad_capture, detect_connected_gamepads_once,
    get_shared_gamepad_profile, list_shared_gamepads, poll_shared_gamepad,
    poll_shared_gamepad_capture, reset_shared_gamepad_profile, set_shared_gamepad_binding,
    shared_gamepad_state,
};
use crate::joypad::JoypadKey;
use crate::net_link::{NetLinkController, NetLinkState, RomIdentity, RomMatchPolicy};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
#[cfg(target_os = "android")]
use std::panic::{self, AssertUnwindSafe};
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
};

// 11 個參數就是一次按鍵同步的完整除錯快照；為了消 lint 而包成 struct
// 只會讓呼叫端多一層無意義的組裝，因此在這裡單點放行。
#[allow(clippy::too_many_arguments)]
#[cfg(debug_assertions)]
fn log_sync_buttons(
    pressed_mask: u8,
    revision: i32,
    joyp: u8,
    action_keys: u8,
    direction_keys: u8,
    select: u8,
    pc: u16,
    cpu_state: CpuState,
    ime: InterruptMasterState,
    ie: u8,
    iff: u8,
) {
    let _ = (
        pressed_mask,
        revision,
        joyp,
        action_keys,
        direction_keys,
        select,
        pc,
        cpu_state,
        ime,
        ie,
        iff,
    );
}

// 與 debug 版本同簽名，參數數量同理需要在這裡單點放行。
#[allow(clippy::too_many_arguments)]
#[cfg(not(debug_assertions))]
fn log_sync_buttons(
    _pressed_mask: u8,
    _revision: i32,
    _joyp: u8,
    _action_keys: u8,
    _direction_keys: u8,
    _select: u8,
    _pc: u16,
    _cpu_state: CpuState,
    _ime: InterruptMasterState,
    _ie: u8,
    _iff: u8,
) {
}

const EMULATOR_SAMPLE_RATE: u32 = 44_100;
const EMULATOR_FRAME_RATE: f32 = 59.7275;

#[cfg(target_os = "android")]
const AUDIO_LATENCY_SECONDS: f32 = 0.12;
#[cfg(not(target_os = "android"))]
const AUDIO_LATENCY_SECONDS: f32 = 0.05;

#[cfg(target_os = "android")]
const AUDIO_BUFFER_MULTIPLIER: usize = 8;
#[cfg(not(target_os = "android"))]
const AUDIO_BUFFER_MULTIPLIER: usize = 4;

#[cfg(target_os = "android")]
const AUDIO_QUEUE_SECONDS: f32 = 0.35;
#[cfg(not(target_os = "android"))]
const AUDIO_QUEUE_SECONDS: f32 = 0.18;

#[flutter_rust_bridge::frb(opaque)]
#[allow(missing_debug_implementations)]
pub struct GameBoyEmulator {
    core: Box<GameBoy>,
    _audio_player: Option<AudioPlayer>,
    audio_buffer: Option<SharedAudioBufferHandle>,
    input_merger: InputMerger,
    gamepad_enabled: bool,
    net_link: NetLinkController,
}

struct AudioPlayer {
    _stream: cpal::Stream,
}

type SharedAudioBufferHandle = Arc<Mutex<SharedAudioBuffer>>;

struct SharedAudioBuffer {
    samples: VecDeque<f32>,
    max_samples: usize,
}

impl SharedAudioBuffer {
    fn new(max_samples: usize) -> Self {
        Self {
            samples: VecDeque::with_capacity(max_samples),
            max_samples,
        }
    }

    fn len(&self) -> usize {
        self.samples.len()
    }

    fn pop_front(&mut self) -> Option<f32> {
        self.samples.pop_front()
    }

    fn push_samples(&mut self, samples: &[f32]) {
        if samples.is_empty() {
            return;
        }

        if samples.len() >= self.max_samples {
            self.samples.clear();
            self.samples.extend(
                samples[samples.len().saturating_sub(self.max_samples)..]
                    .iter()
                    .copied(),
            );
            return;
        }

        let overflow = self
            .samples
            .len()
            .saturating_add(samples.len())
            .saturating_sub(self.max_samples);
        if overflow > 0 {
            self.samples.drain(..overflow);
        }

        self.samples.extend(samples.iter().copied());
    }
}

struct AudioOutputState {
    shared_buffer: SharedAudioBufferHandle,
    source_rate: u32,
    output_rate: u32,
    channels: usize,
    min_buffer_samples: usize,
    phase: f32,
    current_sample: f32,
    next_sample: f32,
    primed: bool,
}

impl AudioOutputState {
    fn new(
        shared_buffer: SharedAudioBufferHandle,
        source_rate: u32,
        output_rate: u32,
        channels: usize,
    ) -> Self {
        Self {
            shared_buffer,
            source_rate,
            output_rate,
            channels,
            min_buffer_samples: ((source_rate as f32 / EMULATOR_FRAME_RATE) * 2.0) as usize,
            phase: 0.0,
            current_sample: 0.0,
            next_sample: 0.0,
            primed: false,
        }
    }

    fn fill_f32_buffer(&mut self, data: &mut [f32]) {
        let shared_buffer_handle = Arc::clone(&self.shared_buffer);
        let Ok(mut shared_buffer) = shared_buffer_handle.lock() else {
            data.fill(0.0);
            return;
        };
        for frame in data.chunks_mut(self.channels) {
            let sample = self.next_output_sample(&mut shared_buffer);
            for channel in frame.iter_mut() {
                *channel = sample;
            }
        }
    }

    fn fill_i16_buffer(&mut self, data: &mut [i16]) {
        let shared_buffer_handle = Arc::clone(&self.shared_buffer);
        let Ok(mut shared_buffer) = shared_buffer_handle.lock() else {
            data.fill(0);
            return;
        };
        for frame in data.chunks_mut(self.channels) {
            let sample = (self.next_output_sample(&mut shared_buffer) * i16::MAX as f32) as i16;
            for channel in frame.iter_mut() {
                *channel = sample;
            }
        }
    }

    fn fill_u16_buffer(&mut self, data: &mut [u16]) {
        let shared_buffer_handle = Arc::clone(&self.shared_buffer);
        let Ok(mut shared_buffer) = shared_buffer_handle.lock() else {
            data.fill(u16::MAX / 2);
            return;
        };
        for frame in data.chunks_mut(self.channels) {
            let normalized = (self.next_output_sample(&mut shared_buffer) * 0.5) + 0.5;
            let sample = (normalized.clamp(0.0, 1.0) * u16::MAX as f32) as u16;
            for channel in frame.iter_mut() {
                *channel = sample;
            }
        }
    }

    fn next_output_sample(&mut self, shared_buffer: &mut SharedAudioBuffer) -> f32 {
        if !self.primed {
            if shared_buffer.len() < self.min_buffer_samples {
                return 0.0;
            }
            self.current_sample = shared_buffer.pop_front().unwrap_or(0.0);
            self.next_sample = shared_buffer.pop_front().unwrap_or(self.current_sample);
            self.primed = true;
        }

        let sample = self.current_sample
            + ((self.next_sample - self.current_sample) * self.phase.clamp(0.0, 1.0));
        let step = self.source_rate as f32 / self.output_rate as f32;
        self.phase += step;

        while self.phase >= 1.0 {
            self.phase -= 1.0;
            self.current_sample = self.next_sample;
            self.next_sample = shared_buffer.pop_front().unwrap_or(self.current_sample);
        }

        sample.clamp(-1.0, 1.0)
    }
}

unsafe impl Send for GameBoyEmulator {}
unsafe impl Sync for GameBoyEmulator {}

impl GameBoyEmulator {
    pub fn new(rom_bytes: Vec<u8>) -> Result<Self, String> {
        let mut gb = GameBoy::new();
        gb.load_rom_from_bytes(rom_bytes)
            .map_err(|e| e.to_string())?;

        let (audio_player, audio_tx) = initialize_audio();

        Ok(Self {
            core: gb,
            _audio_player: audio_player,
            audio_buffer: audio_tx,
            input_merger: InputMerger::default(),
            gamepad_enabled: true,
            net_link: NetLinkController::new(),
        })
    }

    pub fn new_from_path(path: String) -> Result<Self, String> {
        let mut gb = GameBoy::new();
        gb.load_rom(&path).map_err(|e| e.to_string())?;

        let (audio_player, audio_tx) = initialize_audio();

        Ok(Self {
            core: gb,
            _audio_player: audio_player,
            audio_buffer: audio_tx,
            input_merger: InputMerger::default(),
            gamepad_enabled: true,
            net_link: NetLinkController::new(),
        })
    }

    pub fn step_frame(&mut self) {
        let _ = self.poll_gamepad();
        self.core.step_frame();

        // Output audio
        if let Some(buffer) = &self.audio_buffer {
            let samples = self.core.apu.drain_samples();
            if !samples.is_empty()
                && let Ok(mut shared_buffer) = buffer.lock()
            {
                shared_buffer.push_samples(&samples);
            }
        }
    }

    pub fn set_gamepad_enabled(&mut self, enabled: bool) {
        self.gamepad_enabled = enabled;
        if !enabled {
            let combined_mask = self.input_merger.set_gamepad_mask(0);
            self.apply_combined_mask(combined_mask);
        }
    }

    pub fn poll_gamepad(&mut self) -> GamepadStatus {
        let (state, raw_mask) = poll_shared_gamepad();
        let effective_mask = if self.gamepad_enabled { raw_mask } else { 0 };
        let combined_mask = self.input_merger.set_gamepad_mask(effective_mask);
        self.apply_combined_mask(combined_mask);
        state.into()
    }

    pub fn gamepad_state(&self) -> GamepadStatus {
        shared_gamepad_state().into()
    }

    pub fn list_connected_gamepads(&self) -> Vec<GamepadDeviceInfo> {
        list_shared_gamepads()
    }

    pub fn start_net_host(
        &mut self,
        bind_addr: String,
        room_code: String,
        strict_rom_match: bool,
    ) -> Result<String, String> {
        let rom_identity = RomIdentity::from_rom(&self.core.mmu.rom, self.core.console_mode);
        let policy = if strict_rom_match {
            RomMatchPolicy::Strict
        } else {
            RomMatchPolicy::PromptCrossVersion
        };
        let local_addr =
            self.net_link
                .start_host(&bind_addr, room_code, rom_identity, policy)?;
        self.core
            .set_serial_backend(Box::new(self.net_link.create_serial_bridge()));
        Ok(local_addr.to_string())
    }

    pub fn start_net_join(&mut self, target_addr: String, room_code: String) -> Result<(), String> {
        let rom_identity = RomIdentity::from_rom(&self.core.mmu.rom, self.core.console_mode);
        self.net_link
            .start_join(target_addr, room_code, rom_identity)?;
        self.core
            .set_serial_backend(Box::new(self.net_link.create_serial_bridge()));
        Ok(())
    }

    pub fn respond_net_peer_confirmation(&self, accept: bool) {
        self.net_link.respond_peer_confirmation(accept);
    }

    pub fn stop_net_link(&mut self) {
        self.net_link.disconnect();
        self.core.disconnect_serial();
    }

    pub fn net_link_status(&self) -> NetLinkStatus {
        self.net_link.state().into()
    }

    pub fn get_frame_buffer(&self) -> Vec<u8> {
        self.core.get_present_framebuffer().to_vec()
    }

    fn apply_combined_mask(&mut self, combined_mask: u8) {
        // Joypad internally records pending_interrupt on edge detection,
        // which GameBoy merges into MMU IF (0xFF0F) before stepping the CPU.
        for button in ALL_BUTTONS {
            self.core
                .joypad
                .set_key(button.into(), (combined_mask & button.mask()) != 0);
        }
    }

    pub fn press_button(&mut self, button: ButtonType) {
        let combined_mask = self.input_merger.set_ui_button(button, true);
        self.apply_combined_mask(combined_mask);
    }

    pub fn release_button(&mut self, button: ButtonType) {
        let combined_mask = self.input_merger.set_ui_button(button, false);
        self.apply_combined_mask(combined_mask);
    }

    pub fn sync_buttons(&mut self, pressed_mask: u8, revision: i32) {
        let Some(combined_mask) = self.input_merger.sync_ui_mask(pressed_mask, revision) else {
            return;
        };
        self.apply_combined_mask(combined_mask);

        log_sync_buttons(
            combined_mask,
            revision,
            self.core.joypad.read_register(),
            self.core.joypad.action_keys,
            self.core.joypad.direction_keys,
            self.core.joypad.select,
            self.core.cpu.pc,
            self.core.cpu.state,
            self.core.cpu.ime,
            self.core.mmu.ie,
            self.core.mmu.read_byte(0xFF0F),
        );
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GamepadStatusKind {
    UnsupportedPlatform,
    Disconnected,
    Connected,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GamepadStatus {
    pub kind: GamepadStatusKind,
    pub device_name: Option<String>,
    pub pressed_mask: u8,
}

impl From<GamepadState> for GamepadStatus {
    fn from(state: GamepadState) -> Self {
        match state {
            GamepadState::UnsupportedPlatform => Self {
                kind: GamepadStatusKind::UnsupportedPlatform,
                device_name: None,
                pressed_mask: 0,
            },
            GamepadState::Disconnected => Self {
                kind: GamepadStatusKind::Disconnected,
                device_name: None,
                pressed_mask: 0,
            },
            GamepadState::Connected { device_name, mask } => Self {
                kind: GamepadStatusKind::Connected,
                device_name: Some(device_name),
                pressed_mask: mask,
            },
        }
    }
}

pub fn detect_connected_gamepads() -> Vec<GamepadDeviceInfo> {
    detect_connected_gamepads_once()
}

pub fn poll_desktop_gamepad_status() -> GamepadStatus {
    let (state, _) = poll_shared_gamepad();
    state.into()
}

pub fn get_gamepad_profile(device_key: String, device_name: String) -> GamepadProfileInfo {
    get_shared_gamepad_profile(&device_key, &device_name)
}

pub fn set_gamepad_button_binding(
    device_key: String,
    device_name: String,
    button: ButtonType,
    binding_id: String,
) -> Result<GamepadProfileInfo, String> {
    set_shared_gamepad_binding(&device_key, &device_name, button, &binding_id)
}

pub fn reset_gamepad_profile(
    device_key: String,
    device_name: String,
) -> Result<GamepadProfileInfo, String> {
    reset_shared_gamepad_profile(&device_key, &device_name)
}

pub fn begin_gamepad_capture() {
    begin_shared_gamepad_capture();
}

pub fn poll_gamepad_capture() -> Option<GamepadCapturedInput> {
    poll_shared_gamepad_capture()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NetLinkStatusKind {
    Disconnected,
    Hosting,
    Connecting,
    AwaitingPeerConfirmation,
    Connected,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetLinkStatus {
    pub kind: NetLinkStatusKind,
    pub bind_addr: Option<String>,
    pub room_code: Option<String>,
    pub target_addr: Option<String>,
    pub peer_rom_title: Option<String>,
    pub peer_mode: Option<String>,
    pub rtt_ms: u32,
    pub error_message: Option<String>,
}

impl From<NetLinkState> for NetLinkStatus {
    fn from(state: NetLinkState) -> Self {
        match state {
            NetLinkState::Disconnected => Self {
                kind: NetLinkStatusKind::Disconnected,
                bind_addr: None,
                room_code: None,
                target_addr: None,
                peer_rom_title: None,
                peer_mode: None,
                rtt_ms: 0,
                error_message: None,
            },
            NetLinkState::Hosting {
                bind_addr,
                room_code,
            } => Self {
                kind: NetLinkStatusKind::Hosting,
                bind_addr: Some(bind_addr),
                room_code: Some(room_code),
                target_addr: None,
                peer_rom_title: None,
                peer_mode: None,
                rtt_ms: 0,
                error_message: None,
            },
            NetLinkState::Connecting { target_addr } => Self {
                kind: NetLinkStatusKind::Connecting,
                bind_addr: None,
                room_code: None,
                target_addr: Some(target_addr),
                peer_rom_title: None,
                peer_mode: None,
                rtt_ms: 0,
                error_message: None,
            },
            NetLinkState::AwaitingPeerConfirmation {
                peer_rom_title,
                peer_mode,
            } => Self {
                kind: NetLinkStatusKind::AwaitingPeerConfirmation,
                bind_addr: None,
                room_code: None,
                target_addr: None,
                peer_rom_title: Some(peer_rom_title),
                peer_mode: Some(peer_mode),
                rtt_ms: 0,
                error_message: None,
            },
            NetLinkState::Connected {
                peer_rom_title,
                peer_mode,
                rtt_ms,
            } => Self {
                kind: NetLinkStatusKind::Connected,
                bind_addr: None,
                room_code: None,
                target_addr: None,
                peer_rom_title: Some(peer_rom_title),
                peer_mode: Some(peer_mode),
                rtt_ms,
                error_message: None,
            },
            NetLinkState::Failed { reason } => Self {
                kind: NetLinkStatusKind::Failed,
                bind_addr: None,
                room_code: None,
                target_addr: None,
                peer_rom_title: None,
                peer_mode: None,
                rtt_ms: 0,
                error_message: Some(reason),
            },
        }
    }
}

#[cfg(target_os = "android")]
fn initialize_audio() -> (Option<AudioPlayer>, Option<SharedAudioBufferHandle>) {
    match panic::catch_unwind(AssertUnwindSafe(initialize_audio_impl)) {
        Ok(result) => result,
        Err(_) => {
            eprintln!("Android audio initialization panicked; continuing without audio output.");
            (None, None)
        }
    }
}

#[cfg(not(target_os = "android"))]
fn initialize_audio() -> (Option<AudioPlayer>, Option<SharedAudioBufferHandle>) {
    initialize_audio_impl()
}

fn initialize_audio_impl() -> (Option<AudioPlayer>, Option<SharedAudioBufferHandle>) {
    let host = cpal::default_host();
    let device = host.default_output_device();
    let _ = host.id();

    let mut audio_player = None;
    let mut audio_buffer = None;

    if let Some(dev) = device
        && let Ok(config) = dev.default_output_config()
    {
        let sample_format = config.sample_format();
        let sample_rate = config.sample_rate();
        let stream_config = config.config();
        let channels = stream_config.channels as usize;

        let latency_frames = (sample_rate as f32 * AUDIO_LATENCY_SECONDS) as usize;
        let max_samples = ((EMULATOR_SAMPLE_RATE as f32 * AUDIO_QUEUE_SECONDS) as usize)
            .max(latency_frames * AUDIO_BUFFER_MULTIPLIER);
        let shared_buffer = Arc::new(Mutex::new(SharedAudioBuffer::new(max_samples)));

        let err_fn = |err| eprintln!("an error occurred on stream: {}", err);

        let stream_res = match sample_format {
            cpal::SampleFormat::F32 => {
                let mut output = AudioOutputState::new(
                    Arc::clone(&shared_buffer),
                    EMULATOR_SAMPLE_RATE,
                    sample_rate,
                    channels,
                );
                dev.build_output_stream(
                    &stream_config,
                    move |data: &mut [f32], _: &cpal::OutputCallbackInfo| {
                        output.fill_f32_buffer(data);
                    },
                    err_fn,
                    None,
                )
            }
            cpal::SampleFormat::I16 => {
                let mut output = AudioOutputState::new(
                    Arc::clone(&shared_buffer),
                    EMULATOR_SAMPLE_RATE,
                    sample_rate,
                    channels,
                );
                dev.build_output_stream(
                    &stream_config,
                    move |data: &mut [i16], _: &cpal::OutputCallbackInfo| {
                        output.fill_i16_buffer(data);
                    },
                    err_fn,
                    None,
                )
            }
            cpal::SampleFormat::U16 => {
                let mut output = AudioOutputState::new(
                    Arc::clone(&shared_buffer),
                    EMULATOR_SAMPLE_RATE,
                    sample_rate,
                    channels,
                );
                dev.build_output_stream(
                    &stream_config,
                    move |data: &mut [u16], _: &cpal::OutputCallbackInfo| {
                        output.fill_u16_buffer(data);
                    },
                    err_fn,
                    None,
                )
            }
            _ => Err(cpal::BuildStreamError::StreamConfigNotSupported),
        };

        match stream_res {
            Ok(s) => {
                s.play().ok();
                audio_player = Some(AudioPlayer { _stream: s });
                audio_buffer = Some(shared_buffer);
            }
            Err(_e) => {}
        }
    }

    (audio_player, audio_buffer)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ButtonType {
    A,
    B,
    Start,
    Select,
    Up,
    Down,
    Left,
    Right,
}

pub(crate) const ALL_BUTTONS: [ButtonType; 8] = [
    ButtonType::A,
    ButtonType::B,
    ButtonType::Start,
    ButtonType::Select,
    ButtonType::Up,
    ButtonType::Down,
    ButtonType::Left,
    ButtonType::Right,
];

impl ButtonType {
    pub(crate) fn mask(self) -> u8 {
        match self {
            ButtonType::A => 1 << 0,
            ButtonType::B => 1 << 1,
            ButtonType::Start => 1 << 2,
            ButtonType::Select => 1 << 3,
            ButtonType::Up => 1 << 4,
            ButtonType::Down => 1 << 5,
            ButtonType::Left => 1 << 6,
            ButtonType::Right => 1 << 7,
        }
    }
}

impl From<ButtonType> for JoypadKey {
    fn from(btn: ButtonType) -> Self {
        match btn {
            ButtonType::A => JoypadKey::A,
            ButtonType::B => JoypadKey::B,
            ButtonType::Start => JoypadKey::Start,
            ButtonType::Select => JoypadKey::Select,
            ButtonType::Up => JoypadKey::Up,
            ButtonType::Down => JoypadKey::Down,
            ButtonType::Left => JoypadKey::Left,
            ButtonType::Right => JoypadKey::Right,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{AudioOutputState, SharedAudioBuffer, SharedAudioBufferHandle};
    use std::sync::{Arc, Mutex};

    fn shared_buffer_with_samples(samples: &[f32], max_samples: usize) -> SharedAudioBufferHandle {
        let buffer = Arc::new(Mutex::new(SharedAudioBuffer::new(max_samples)));
        buffer.lock().unwrap().push_samples(samples);
        buffer
    }

    #[test]
    fn duplicates_mono_sample_to_all_output_channels() {
        let shared_buffer = shared_buffer_with_samples(&[0.25, -0.5], 8);
        let mut output = AudioOutputState::new(shared_buffer, 44_100, 44_100, 2);
        output.min_buffer_samples = 0;
        let mut buffer = [0.0; 4];
        output.fill_f32_buffer(&mut buffer);

        assert_eq!(buffer, [0.25, 0.25, -0.5, -0.5]);
    }

    #[test]
    fn resamples_mono_source_to_higher_output_rate() {
        let shared_buffer = shared_buffer_with_samples(&[-1.0, 1.0, -1.0], 8);
        let mut output = AudioOutputState::new(shared_buffer, 44_100, 48_000, 1);
        output.min_buffer_samples = 0;
        let mut buffer = [0.0; 4];
        output.fill_f32_buffer(&mut buffer);

        assert!(buffer[0] <= -0.99);
        assert!(buffer[1] > 0.8);
        assert!(buffer[2] < 0.0);
        assert!(buffer[3].abs() <= 1.0);
        assert!(buffer.iter().all(|sample| (-1.0..=1.0).contains(sample)));
    }

    #[test]
    fn holds_last_sample_when_source_buffer_runs_dry() {
        let samples = vec![0.75; 2000];
        let shared_buffer = shared_buffer_with_samples(&samples, 4096);
        let mut output = AudioOutputState::new(shared_buffer, 44_100, 48_000, 1);
        output.min_buffer_samples = 0;
        let mut buffer = [0.0; 2500];
        output.fill_f32_buffer(&mut buffer);

        assert!(buffer.iter().all(|sample| (*sample - 0.75).abs() < 0.001));
    }

    #[test]
    fn poisoned_audio_mutex_outputs_silence_without_panicking() {
        let shared_buffer = Arc::new(Mutex::new(SharedAudioBuffer::new(8)));
        let poisoned_clone = Arc::clone(&shared_buffer);
        let _ = std::thread::spawn(move || {
            let _guard = poisoned_clone.lock().unwrap();
            panic!("poison mutex intentionally");
        })
        .join();

        let mut output = AudioOutputState::new(shared_buffer, 44_100, 44_100, 2);

        let mut f32_buf = [0.5f32; 4];
        output.fill_f32_buffer(&mut f32_buf);
        assert_eq!(f32_buf, [0.0; 4]);

        let mut i16_buf = [1234i16; 4];
        output.fill_i16_buffer(&mut i16_buf);
        assert_eq!(i16_buf, [0; 4]);

        let mut u16_buf = [0u16; 4];
        output.fill_u16_buffer(&mut u16_buf);
        assert_eq!(u16_buf, [u16::MAX / 2; 4]);
    }
}

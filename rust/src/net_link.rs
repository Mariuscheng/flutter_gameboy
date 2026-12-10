// 桌面／行動端 TCP 虛擬 Link Cable 與四層 Handshake 防線模組
// 透過 `SerialBackend` 橋接 `Mmu`，確保核心不直接相依於網路 I/O。

use crate::gameboy::ConsoleMode;
use crate::serial::SerialBackend;
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::io::{ErrorKind, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

pub const LINK_PROTOCOL_MAGIC: [u8; 4] = *b"FGBL";
pub const LINK_PROTOCOL_VERSION: u16 = 1;
pub const HARDWARE_FAMILY_GAMEBOY: &str = "GameBoy";
const MAX_FRAME_LEN: usize = 4096;
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(2);
const CONFIRMATION_TIMEOUT: Duration = Duration::from_secs(30);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const RUNTIME_READ_TIMEOUT: Duration = Duration::from_millis(80);
const MASTER_REPLY_TIMEOUT: Duration = Duration::from_millis(35);
const SLAVE_ARM_GRACE: Duration = Duration::from_millis(6);
const SLAVE_ACTIVE_WINDOW: Duration = Duration::from_millis(400);

const MSG_LINK_REQ: u8 = 0x01;
const MSG_LINK_RESP: u8 = 0x02;
const MSG_PING: u8 = 0x03;
const MSG_PONG: u8 = 0x04;
const MSG_BYE: u8 = 0xFF;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RomMatchPolicy {
    Strict,
    PromptCrossVersion,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RomIdentity {
    pub title: String,
    pub cgb_flag: u8,
    pub global_checksum: u16,
    pub rom_hash: u64,
    pub hardware_family: String,
    pub console_mode: String,
}

impl RomIdentity {
    pub fn from_rom(rom: &[u8], mode: ConsoleMode) -> Self {
        let title_bytes = rom.get(0x0134..=0x0142).unwrap_or(&[]);
        let title = title_bytes
            .iter()
            .take_while(|&&b| b != 0)
            .filter(|&&b| (0x20..0x7F).contains(&b))
            .map(|&b| b as char)
            .collect::<String>()
            .trim()
            .to_owned();
        let cgb_flag = rom.get(0x0143).copied().unwrap_or(0);
        let checksum_hi = u16::from(rom.get(0x014E).copied().unwrap_or(0));
        let checksum_lo = u16::from(rom.get(0x014F).copied().unwrap_or(0));
        let global_checksum = (checksum_hi << 8) | checksum_lo;

        // FNV-1a 64-bit hash 識別完整 ROM 內容，無需額外加密相依。
        let mut hash: u64 = 0xCBF2_9CE4_8422_2325;
        for &byte in rom {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x0100_0000_01B3);
        }

        let console_mode = if mode.is_cgb() { "Cgb" } else { "Dmg" }.to_owned();

        Self {
            title: if title.is_empty() {
                "UNTITLED".to_owned()
            } else {
                title
            },
            cgb_flag,
            global_checksum,
            rom_hash: hash,
            hardware_family: HARDWARE_FAMILY_GAMEBOY.to_owned(),
            console_mode,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NetLinkState {
    Disconnected,
    Hosting {
        bind_addr: String,
        room_code: String,
    },
    Connecting {
        target_addr: String,
    },
    AwaitingPeerConfirmation {
        peer_rom_title: String,
        peer_mode: String,
    },
    Connected {
        peer_rom_title: String,
        peer_mode: String,
        rtt_ms: u32,
    },
    Failed {
        reason: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct ClientHello {
    protocol_version: u16,
    hardware_family: String,
    console_mode: String,
    rom: RomIdentity,
    room_token: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
enum HostHandshakeReply {
    Accept { host_rom: RomIdentity },
    Reject { reason: String },
}

#[derive(Debug)]
enum RuntimeOutMsg {
    LinkReq { seq: u32, data: u8 },
    LinkResp { seq: u32, data: u8, armed: u8 },
    Ping { seq: u32 },
    Pong { seq: u32 },
    Bye,
}

impl RuntimeOutMsg {
    fn encode(&self) -> [u8; 6] {
        let mut out = [0u8; 6];
        match *self {
            Self::LinkReq { seq, data } => {
                out[0] = MSG_LINK_REQ;
                out[1..5].copy_from_slice(&seq.to_be_bytes());
                out[5] = data;
            }
            Self::LinkResp { seq, data, armed } => {
                out[0] = MSG_LINK_RESP;
                out[1..5].copy_from_slice(&seq.to_be_bytes());
                out[5] = if armed != 0 { data } else { 0xFF };
            }
            Self::Ping { seq } => {
                out[0] = MSG_PING;
                out[1..5].copy_from_slice(&seq.to_be_bytes());
            }
            Self::Pong { seq } => {
                out[0] = MSG_PONG;
                out[1..5].copy_from_slice(&seq.to_be_bytes());
            }
            Self::Bye => {
                out[0] = MSG_BYE;
            }
        }
        out
    }

    fn decode(payload: &[u8]) -> Option<Self> {
        if payload.len() != 6 {
            return None;
        }
        let seq = u32::from_be_bytes([payload[1], payload[2], payload[3], payload[4]]);
        let data = payload[5];
        match payload[0] {
            MSG_LINK_REQ => Some(Self::LinkReq { seq, data }),
            MSG_LINK_RESP => Some(Self::LinkResp {
                seq,
                data,
                armed: u8::from(data != 0xFF),
            }),
            MSG_PING => Some(Self::Ping { seq }),
            MSG_PONG => Some(Self::Pong { seq }),
            MSG_BYE => Some(Self::Bye),
            _ => None,
        }
    }
}

fn write_framed_packet(stream: &mut TcpStream, payload: &[u8]) -> Result<(), String> {
    if payload.len() > MAX_FRAME_LEN {
        return Err("封包長度超過上限".to_owned());
    }
    let len_bytes = (payload.len() as u16).to_be_bytes();
    let mut frame = Vec::with_capacity(6 + payload.len());
    frame.extend_from_slice(&LINK_PROTOCOL_MAGIC);
    frame.extend_from_slice(&len_bytes);
    frame.extend_from_slice(payload);
    stream
        .write_all(&frame)
        .map_err(|e| format!("寫入網路封包失敗：{e}"))
}

fn read_framed_packet(stream: &mut TcpStream) -> Result<Vec<u8>, std::io::Error> {
    let mut header = [0u8; 6];
    stream.read_exact(&mut header)?;
    if header[0..4] != LINK_PROTOCOL_MAGIC {
        return Err(std::io::Error::new(
            ErrorKind::InvalidData,
            "協議魔數不符（非 Game Boy Link 模擬器連線）",
        ));
    }
    let len = usize::from(u16::from_be_bytes([header[4], header[5]]));
    if len == 0 || len > MAX_FRAME_LEN {
        return Err(std::io::Error::new(
            ErrorKind::InvalidData,
            "封包長度無效",
        ));
    }
    let mut payload = vec![0u8; len];
    stream.read_exact(&mut payload)?;
    Ok(payload)
}

#[derive(Debug, Default)]
struct SlaveWaitState {
    armed_byte: Option<u8>,
    last_armed_at: Option<Instant>,
}

#[derive(Debug)]
struct NetLinkShared {
    state: Mutex<NetLinkState>,
    pending_confirm: Mutex<Option<bool>>,
    confirm_cv: Condvar,
    stop: AtomicBool,
    connected: AtomicBool,
    rtt_ms: AtomicU32,
    next_seq: AtomicU32,
    out_tx: Mutex<Option<Sender<RuntimeOutMsg>>>,
    slave_state: Mutex<SlaveWaitState>,
    slave_cv: Condvar,
    slave_incoming: Mutex<VecDeque<u8>>,
    has_slave_incoming: AtomicBool,
    master_reply: Mutex<Option<(u32, u8)>>,
    master_cv: Condvar,
}

impl Default for NetLinkShared {
    fn default() -> Self {
        Self {
            state: Mutex::new(NetLinkState::Disconnected),
            pending_confirm: Mutex::new(None),
            confirm_cv: Condvar::new(),
            stop: AtomicBool::new(false),
            connected: AtomicBool::new(false),
            rtt_ms: AtomicU32::new(0),
            next_seq: AtomicU32::new(1),
            out_tx: Mutex::new(None),
            slave_state: Mutex::new(SlaveWaitState::default()),
            slave_cv: Condvar::new(),
            slave_incoming: Mutex::new(VecDeque::new()),
            has_slave_incoming: AtomicBool::new(false),
            master_reply: Mutex::new(None),
            master_cv: Condvar::new(),
        }
    }
}

impl NetLinkShared {
    fn set_state(&self, next: NetLinkState) {
        if let Ok(mut guard) = self.state.lock() {
            *guard = next;
        }
    }

    fn state(&self) -> NetLinkState {
        self.state
            .lock()
            .map(|guard| guard.clone())
            .unwrap_or(NetLinkState::Disconnected)
    }

    fn clear_runtime_channels(&self) {
        self.connected.store(false, Ordering::Release);
        self.has_slave_incoming.store(false, Ordering::Release);
        if let Ok(mut guard) = self.out_tx.lock() {
            *guard = None;
        }
        if let Ok(mut guard) = self.slave_state.lock() {
            *guard = SlaveWaitState::default();
        }
        if let Ok(mut guard) = self.slave_incoming.lock() {
            guard.clear();
        }
        if let Ok(mut guard) = self.master_reply.lock() {
            *guard = None;
        }
        self.slave_cv.notify_all();
        self.master_cv.notify_all();
    }

    fn send_msg(&self, msg: RuntimeOutMsg) {
        if let Ok(guard) = self.out_tx.lock()
            && let Some(tx) = guard.as_ref()
        {
            let _ = tx.send(msg);
        }
    }

    fn pop_or_wait_slave_byte(&self) -> Option<u8> {
        let Ok(mut guard) = self.slave_state.lock() else {
            return None;
        };
        if let Some(byte) = guard.armed_byte.take() {
            return Some(byte);
        }

        let recently_active = guard
            .last_armed_at
            .is_some_and(|t| t.elapsed() <= SLAVE_ACTIVE_WINDOW);
        if !recently_active {
            return None;
        }

        let deadline = Instant::now() + SLAVE_ARM_GRACE;
        while guard.armed_byte.is_none() && !self.stop.load(Ordering::Acquire) {
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                break;
            };
            let Ok((next_guard, wait_res)) = self.slave_cv.wait_timeout(guard, remaining) else {
                return None;
            };
            guard = next_guard;
            if wait_res.timed_out() {
                break;
            }
        }
        guard.armed_byte.take()
    }
}

/// 交由 `Mmu` 持有的網路 Serial 橋接器；關閉或斷線時自動回退。
#[derive(Debug, Clone)]
pub struct NetSerialBridge {
    shared: Arc<NetLinkShared>,
    in_flight_seq: Option<u32>,
}

impl SerialBackend for NetSerialBridge {
    fn is_connected(&self) -> bool {
        self.shared.connected.load(Ordering::Acquire)
    }

    fn begin_master_transfer(&mut self, outgoing: u8) {
        if !self.is_connected() {
            self.in_flight_seq = None;
            return;
        }
        let seq = self.shared.next_seq.fetch_add(1, Ordering::Relaxed);
        if let Ok(mut guard) = self.shared.master_reply.lock() {
            *guard = None;
        }
        self.in_flight_seq = Some(seq);
        self.shared.send_msg(RuntimeOutMsg::LinkReq {
            seq,
            data: outgoing,
        });
    }

    fn finish_master_transfer(&mut self, _outgoing: u8) -> u8 {
        let Some(seq) = self.in_flight_seq.take() else {
            return 0xFF;
        };
        if !self.is_connected() {
            return 0xFF;
        }

        let Ok(mut guard) = self.shared.master_reply.lock() else {
            return 0xFF;
        };
        let deadline = Instant::now() + MASTER_REPLY_TIMEOUT;
        loop {
            if let Some((reply_seq, data)) = *guard
                && reply_seq == seq
            {
                *guard = None;
                return data;
            }
            if !self.shared.connected.load(Ordering::Acquire)
                || self.shared.stop.load(Ordering::Acquire)
            {
                return 0xFF;
            }
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                return 0xFF;
            };
            let Ok((next_guard, wait_res)) = self.shared.master_cv.wait_timeout(guard, remaining)
            else {
                return 0xFF;
            };
            guard = next_guard;
            if wait_res.timed_out() {
                return 0xFF;
            }
        }
    }

    fn arm_slave(&mut self, outgoing: u8) {
        if let Ok(mut guard) = self.shared.slave_state.lock() {
            guard.armed_byte = Some(outgoing);
            guard.last_armed_at = Some(Instant::now());
            self.shared.slave_cv.notify_all();
        }
    }

    fn disarm_slave(&mut self) {
        if let Ok(mut guard) = self.shared.slave_state.lock() {
            guard.armed_byte = None;
        }
    }

    fn poll_slave_incoming(&mut self) -> Option<u8> {
        if !self.shared.has_slave_incoming.load(Ordering::Acquire) {
            return None;
        }
        let Ok(mut guard) = self.shared.slave_incoming.lock() else {
            return None;
        };
        let next = guard.pop_front();
        if guard.is_empty() {
            self.shared.has_slave_incoming.store(false, Ordering::Release);
        }
        next
    }
}

/// 負責管理 Host / Join 生命週期、4 層 Handshake 與背景 TCP 執行緒的控制器。
#[derive(Debug)]
pub struct NetLinkController {
    shared: Arc<NetLinkShared>,
    session_thread: Option<JoinHandle<()>>,
    bound_addr: Option<SocketAddr>,
}

impl Default for NetLinkController {
    fn default() -> Self {
        Self::new()
    }
}

impl NetLinkController {
    pub fn new() -> Self {
        Self {
            shared: Arc::new(NetLinkShared::default()),
            session_thread: None,
            bound_addr: None,
        }
    }

    pub fn state(&self) -> NetLinkState {
        let mut current = self.shared.state();
        if let NetLinkState::Connected {
            peer_rom_title,
            peer_mode,
            ..
        } = current
        {
            current = NetLinkState::Connected {
                peer_rom_title,
                peer_mode,
                rtt_ms: self.shared.rtt_ms.load(Ordering::Relaxed),
            };
        }
        current
    }

    pub fn bound_addr(&self) -> Option<SocketAddr> {
        self.bound_addr
    }

    pub fn create_serial_bridge(&self) -> NetSerialBridge {
        NetSerialBridge {
            shared: Arc::clone(&self.shared),
            in_flight_seq: None,
        }
    }

    pub fn start_host(
        &mut self,
        bind_addr: &str,
        room_code: String,
        host_rom: RomIdentity,
        policy: RomMatchPolicy,
    ) -> Result<SocketAddr, String> {
        self.disconnect();

        let listener = TcpListener::bind(bind_addr)
            .map_err(|e| format!("無法監聽 '{bind_addr}'：{e}"))?;
        listener
            .set_nonblocking(true)
            .map_err(|e| format!("設定 nonblocking 失敗：{e}"))?;
        let local_addr = listener
            .local_addr()
            .map_err(|e| format!("讀取監聽位址失敗：{e}"))?;

        self.shared.stop.store(false, Ordering::Release);
        self.shared.clear_runtime_channels();
        if let Ok(mut guard) = self.shared.pending_confirm.lock() {
            *guard = None;
        }
        self.shared.set_state(NetLinkState::Hosting {
            bind_addr: local_addr.to_string(),
            room_code: room_code.clone(),
        });
        self.bound_addr = Some(local_addr);

        let shared = Arc::clone(&self.shared);
        let handle = thread::Builder::new()
            .name("fgbl-host".to_owned())
            .spawn(move || run_host_loop(listener, room_code, host_rom, policy, shared))
            .map_err(|e| format!("啟動 Host 執行緒失敗：{e}"))?;
        self.session_thread = Some(handle);

        Ok(local_addr)
    }

    pub fn start_join(
        &mut self,
        target_addr: String,
        room_code: String,
        client_rom: RomIdentity,
    ) -> Result<(), String> {
        self.disconnect();

        self.shared.stop.store(false, Ordering::Release);
        self.shared.clear_runtime_channels();
        self.shared.set_state(NetLinkState::Connecting {
            target_addr: target_addr.clone(),
        });
        self.bound_addr = None;

        let shared = Arc::clone(&self.shared);
        let handle = thread::Builder::new()
            .name("fgbl-join".to_owned())
            .spawn(move || run_join_loop(target_addr, room_code, client_rom, shared))
            .map_err(|e| format!("啟動連線執行緒失敗：{e}"))?;
        self.session_thread = Some(handle);

        Ok(())
    }

    pub fn respond_peer_confirmation(&self, accept: bool) {
        if let Ok(mut guard) = self.shared.pending_confirm.lock() {
            *guard = Some(accept);
            self.shared.confirm_cv.notify_all();
        }
    }

    pub fn disconnect(&mut self) {
        self.shared.stop.store(true, Ordering::Release);
        self.shared.send_msg(RuntimeOutMsg::Bye);
        self.respond_peer_confirmation(false);
        self.shared.clear_runtime_channels();
        if let Some(handle) = self.session_thread.take() {
            let _ = handle.join();
        }
        self.bound_addr = None;
        self.shared.set_state(NetLinkState::Disconnected);
    }
}

impl Drop for NetLinkController {
    fn drop(&mut self) {
        self.disconnect();
    }
}

fn run_host_loop(
    listener: TcpListener,
    room_code: String,
    host_rom: RomIdentity,
    policy: RomMatchPolicy,
    shared: Arc<NetLinkShared>,
) {
    let stream = loop {
        if shared.stop.load(Ordering::Acquire) {
            return;
        }
        match listener.accept() {
            Ok((stream, _addr)) => break stream,
            Err(err) if err.kind() == ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(25));
            }
            Err(err) => {
                shared.set_state(NetLinkState::Failed {
                    reason: format!("接受連線失敗：{err}"),
                });
                return;
            }
        }
    };

    if let Err(err) = handle_host_client(stream, &room_code, &host_rom, policy, &shared)
        && !shared.stop.load(Ordering::Acquire)
    {
        shared.set_state(NetLinkState::Failed { reason: err });
    }
}

fn handle_host_client(
    mut stream: TcpStream,
    expected_token: &str,
    host_rom: &RomIdentity,
    policy: RomMatchPolicy,
    shared: &Arc<NetLinkShared>,
) -> Result<(), String> {
    let _ = stream.set_nodelay(true);
    let _ = stream.set_read_timeout(Some(HANDSHAKE_TIMEOUT));
    let _ = stream.set_write_timeout(Some(HANDSHAKE_TIMEOUT));

    let payload = read_framed_packet(&mut stream).map_err(|e| format!("交握讀取失敗或逾時：{e}"))?;
    let hello: ClientHello =
        serde_json::from_slice(&payload).map_err(|_| "交握封包格式無效（已攔截非相容連線）".to_owned())?;

    if let Some(reason) = validate_hello(&hello, expected_token, host_rom, policy) {
        let _ = write_reply(&mut stream, HostHandshakeReply::Reject { reason: reason.clone() });
        return Err(reason);
    }

    if hello.rom.rom_hash != host_rom.rom_hash {
        shared.set_state(NetLinkState::AwaitingPeerConfirmation {
            peer_rom_title: hello.rom.title.clone(),
            peer_mode: hello.rom.console_mode.clone(),
        });

        let accepted = wait_for_host_confirmation(shared);
        if !accepted {
            let reason = format!(
                "主機已拒絕跨版本連線（對方遊戲：{}）",
                hello.rom.title
            );
            let _ = write_reply(&mut stream, HostHandshakeReply::Reject { reason: reason.clone() });
            return Err(reason);
        }
    }

    write_reply(
        &mut stream,
        HostHandshakeReply::Accept {
            host_rom: host_rom.clone(),
        },
    )?;

    run_connected_stream(stream, hello.rom, shared)
}

fn validate_hello(
    hello: &ClientHello,
    expected_token: &str,
    host_rom: &RomIdentity,
    policy: RomMatchPolicy,
) -> Option<String> {
    if hello.protocol_version != LINK_PROTOCOL_VERSION {
        return Some(format!(
            "通訊協定版本不符（本機 v{LINK_PROTOCOL_VERSION}，對方 v{}）",
            hello.protocol_version
        ));
    }
    if hello.hardware_family != HARDWARE_FAMILY_GAMEBOY {
        return Some(format!(
            "硬體類型不相容（僅支援 {HARDWARE_FAMILY_GAMEBOY}，對方為 {}）",
            hello.hardware_family
        ));
    }
    if hello.room_token != expected_token {
        return Some("房間配對碼不正確".to_owned());
    }
    if hello.rom.rom_hash != host_rom.rom_hash && policy == RomMatchPolicy::Strict {
        return Some(format!(
            "遊戲 ROM 不一致（本機：{}，對方：{}）",
            host_rom.title, hello.rom.title
        ));
    }
    None
}

fn wait_for_host_confirmation(shared: &NetLinkShared) -> bool {
    let Ok(mut guard) = shared.pending_confirm.lock() else {
        return false;
    };
    let deadline = Instant::now() + CONFIRMATION_TIMEOUT;
    while guard.is_none() && !shared.stop.load(Ordering::Acquire) {
        let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
            return false;
        };
        let Ok((next_guard, wait_res)) = shared.confirm_cv.wait_timeout(guard, remaining) else {
            return false;
        };
        guard = next_guard;
        if wait_res.timed_out() {
            return false;
        }
    }
    guard.take().unwrap_or(false)
}

fn write_reply(stream: &mut TcpStream, reply: HostHandshakeReply) -> Result<(), String> {
    let bytes = serde_json::to_vec(&reply).map_err(|e| format!("編碼交握回應失敗：{e}"))?;
    write_framed_packet(stream, &bytes)
}

fn run_join_loop(
    target_addr: String,
    room_code: String,
    client_rom: RomIdentity,
    shared: Arc<NetLinkShared>,
) {
    let result = connect_and_handshake(&target_addr, &room_code, &client_rom, &shared);
    if let Err(reason) = result
        && !shared.stop.load(Ordering::Acquire)
    {
        shared.set_state(NetLinkState::Failed { reason });
    }
}

fn connect_and_handshake(
    target_addr: &str,
    room_code: &str,
    client_rom: &RomIdentity,
    shared: &Arc<NetLinkShared>,
) -> Result<(), String> {
    let addr = target_addr
        .to_socket_addrs()
        .map_err(|e| format!("無法解析連線位址 '{target_addr}'：{e}"))?
        .next()
        .ok_or_else(|| format!("找不到可用的連線位址：{target_addr}"))?;

    let mut stream = TcpStream::connect_timeout(&addr, CONNECT_TIMEOUT)
        .map_err(|e| format!("連線至 {addr} 失敗：{e}"))?;
    let _ = stream.set_nodelay(true);
    let _ = stream.set_read_timeout(Some(CONFIRMATION_TIMEOUT + HANDSHAKE_TIMEOUT));
    let _ = stream.set_write_timeout(Some(HANDSHAKE_TIMEOUT));

    let hello = ClientHello {
        protocol_version: LINK_PROTOCOL_VERSION,
        hardware_family: HARDWARE_FAMILY_GAMEBOY.to_owned(),
        console_mode: client_rom.console_mode.clone(),
        rom: client_rom.clone(),
        room_token: room_code.to_owned(),
    };
    let hello_bytes = serde_json::to_vec(&hello).map_err(|e| format!("編碼 Hello 失敗：{e}"))?;
    write_framed_packet(&mut stream, &hello_bytes)?;

    let reply_bytes =
        read_framed_packet(&mut stream).map_err(|e| format!("等待主機交握回應失敗：{e}"))?;
    let reply: HostHandshakeReply =
        serde_json::from_slice(&reply_bytes).map_err(|_| "主機回應格式無效".to_owned())?;

    match reply {
        HostHandshakeReply::Reject { reason } => Err(reason),
        HostHandshakeReply::Accept { host_rom } => run_connected_stream(stream, host_rom, shared),
    }
}

fn run_connected_stream(
    mut stream: TcpStream,
    peer_rom: RomIdentity,
    shared: &Arc<NetLinkShared>,
) -> Result<(), String> {
    let _ = stream.set_nodelay(true);
    let _ = stream.set_read_timeout(Some(RUNTIME_READ_TIMEOUT));
    let _ = stream.set_write_timeout(Some(HANDSHAKE_TIMEOUT));

    let mut writer_stream = stream
        .try_clone()
        .map_err(|e| format!("建立雙工寫入通道失敗：{e}"))?;

    let (out_tx, out_rx) = mpsc::channel::<RuntimeOutMsg>();
    if let Ok(mut guard) = shared.out_tx.lock() {
        *guard = Some(out_tx.clone());
    }

    shared.connected.store(true, Ordering::Release);
    shared.rtt_ms.store(0, Ordering::Relaxed);
    shared.set_state(NetLinkState::Connected {
        peer_rom_title: peer_rom.title.clone(),
        peer_mode: peer_rom.console_mode.clone(),
        rtt_ms: 0,
    });

    let writer_shared = Arc::clone(shared);
    let writer_handle = thread::Builder::new()
        .name("fgbl-writer".to_owned())
        .spawn(move || {
            let mut last_ping_sent: Option<(u32, Instant)> = None;
            let mut ping_seq: u32 = 1;
            let mut last_keepalive = Instant::now();

            loop {
                match out_rx.recv_timeout(Duration::from_millis(500)) {
                    Ok(msg) => {
                        let is_bye = matches!(msg, RuntimeOutMsg::Bye);
                        if write_framed_packet(&mut writer_stream, &msg.encode()).is_err() || is_bye
                        {
                            break;
                        }
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        if writer_shared.stop.load(Ordering::Acquire) {
                            break;
                        }
                        if last_keepalive.elapsed() >= Duration::from_secs(1) {
                            last_keepalive = Instant::now();
                            let seq = ping_seq;
                            ping_seq = ping_seq.wrapping_add(1);
                            last_ping_sent = Some((seq, Instant::now()));
                            if write_framed_packet(
                                &mut writer_stream,
                                &RuntimeOutMsg::Ping { seq }.encode(),
                            )
                            .is_err()
                            {
                                break;
                            }
                        }
                    }
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                }
                let _ = last_ping_sent;
            }
        });

    let mut last_ping_time = Instant::now();
    let mut ping_seq: u32 = 1;
    let mut pending_ping: Option<(u32, Instant)> = None;

    while !shared.stop.load(Ordering::Acquire) {
        if last_ping_time.elapsed() >= Duration::from_secs(1) {
            last_ping_time = Instant::now();
            let seq = ping_seq;
            ping_seq = ping_seq.wrapping_add(1);
            pending_ping = Some((seq, Instant::now()));
            let _ = out_tx.send(RuntimeOutMsg::Ping { seq });
        }

        match read_framed_packet(&mut stream) {
            Ok(payload) => match RuntimeOutMsg::decode(&payload) {
                Some(RuntimeOutMsg::LinkReq { seq, data }) => {
                    if let Some(local_slave) = shared.pop_or_wait_slave_byte() {
                        if let Ok(mut guard) = shared.slave_incoming.lock() {
                            guard.push_back(data);
                            shared.has_slave_incoming.store(true, Ordering::Release);
                        }
                        let _ = out_tx.send(RuntimeOutMsg::LinkResp {
                            seq,
                            data: local_slave,
                            armed: 1,
                        });
                    } else {
                        let _ = out_tx.send(RuntimeOutMsg::LinkResp {
                            seq,
                            data: 0xFF,
                            armed: 0,
                        });
                    }
                }
                Some(RuntimeOutMsg::LinkResp { seq, data, .. }) => {
                    if let Ok(mut guard) = shared.master_reply.lock() {
                        *guard = Some((seq, data));
                        shared.master_cv.notify_all();
                    }
                }
                Some(RuntimeOutMsg::Ping { seq }) => {
                    let _ = out_tx.send(RuntimeOutMsg::Pong { seq });
                }
                Some(RuntimeOutMsg::Pong { seq }) => {
                    if let Some((sent_seq, started)) = pending_ping
                        && sent_seq == seq
                    {
                        let rtt = started.elapsed().as_millis().min(u128::from(u32::MAX)) as u32;
                        shared.rtt_ms.store(rtt, Ordering::Relaxed);
                        pending_ping = None;
                    }
                }
                Some(RuntimeOutMsg::Bye) | None => {
                    shared.clear_runtime_channels();
                    let _ = out_tx.send(RuntimeOutMsg::Bye);
                    if let Ok(handle) = writer_handle {
                        let _ = handle.join();
                    }
                    return Err("對方已中斷連線".to_owned());
                }
            },
            Err(err)
                if matches!(err.kind(), ErrorKind::TimedOut | ErrorKind::WouldBlock) =>
            {
                continue;
            }
            Err(err) => {
                shared.clear_runtime_channels();
                let _ = out_tx.send(RuntimeOutMsg::Bye);
                if let Ok(handle) = writer_handle {
                    let _ = handle.join();
                }
                return Err(format!("連線已中斷：{err}"));
            }
        }
    }

    shared.clear_runtime_channels();
    let _ = out_tx.send(RuntimeOutMsg::Bye);
    if let Ok(handle) = writer_handle {
        let _ = handle.join();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{
        HARDWARE_FAMILY_GAMEBOY, LINK_PROTOCOL_VERSION, NetLinkController, NetLinkState,
        RomIdentity, RomMatchPolicy, write_framed_packet,
    };
    use crate::gameboy::{ConsoleMode, GameBoy};
    use crate::serial::NORMAL_SERIAL_TRANSFER_CYCLES;
    use std::io::Write;
    use std::net::TcpStream;
    use std::thread;
    use std::time::{Duration, Instant};

    fn make_test_rom(title: &str, cgb_flag: u8, tag: u8) -> Vec<u8> {
        let mut rom = vec![tag; 0x8000];
        let bytes = title.as_bytes();
        let copy_len = bytes.len().min(15);
        rom[0x0134..0x0134 + copy_len].copy_from_slice(&bytes[..copy_len]);
        if copy_len < 15 {
            rom[0x0134 + copy_len..=0x0142].fill(0);
        }
        rom[0x0143] = cgb_flag;
        rom
    }

    fn wait_until<F>(timeout: Duration, mut predicate: F) -> bool
    where
        F: FnMut() -> bool,
    {
        let start = Instant::now();
        while start.elapsed() < timeout {
            if predicate() {
                return true;
            }
            thread::sleep(Duration::from_millis(10));
        }
        false
    }

    #[test]
    fn rom_identity_extracts_title_mode_and_hash() {
        let rom_a = make_test_rom("DR.MARIO", 0x00, 0x11);
        let rom_b = make_test_rom("POKEMON RED", 0x80, 0x22);

        let id_a = RomIdentity::from_rom(&rom_a, ConsoleMode::Dmg);
        let id_b = RomIdentity::from_rom(&rom_b, ConsoleMode::Cgb { dmg_compat: false });

        assert_eq!(id_a.title, "DR.MARIO");
        assert_eq!(id_a.console_mode, "Dmg");
        assert_eq!(id_a.hardware_family, HARDWARE_FAMILY_GAMEBOY);
        assert_eq!(id_b.title, "POKEMON RED");
        assert_eq!(id_b.console_mode, "Cgb");
        assert_ne!(id_a.rom_hash, id_b.rom_hash);
    }

    #[test]
    fn host_rejects_foreign_emulator_and_invalid_token_over_tcp() {
        let host_rom = RomIdentity::from_rom(&make_test_rom("DR.MARIO", 0x00, 0x10), ConsoleMode::Dmg);
        let mut host = NetLinkController::new();
        let addr = host
            .start_host(
                "127.0.0.1:0",
                "1234".to_owned(),
                host_rom.clone(),
                RomMatchPolicy::Strict,
            )
            .expect("host binds loopback port");

        // 1. 模擬 HTTP / 異質 SNES 模擬器送出非 FGBL 魔數資料
        {
            let mut foreign = TcpStream::connect(addr).expect("connect foreign client");
            foreign
                .write_all(b"SNES_NETPLAY_HELLO_V1")
                .expect("write foreign header");
        }
        assert!(wait_until(Duration::from_secs(2), || {
            matches!(host.state(), NetLinkState::Failed { .. })
        }));

        // 2. 重開 Host，驗證錯誤 room_token 被拒絕
        let addr2 = host
            .start_host(
                "127.0.0.1:0",
                "SECRET".to_owned(),
                host_rom.clone(),
                RomMatchPolicy::Strict,
            )
            .expect("restart host");
        let mut client = NetLinkController::new();
        client
            .start_join(addr2.to_string(), "WRONG".to_owned(), host_rom)
            .expect("start join");

        assert!(wait_until(Duration::from_secs(2), || {
            matches!(client.state(), NetLinkState::Failed { .. })
                && matches!(host.state(), NetLinkState::Failed { .. })
        }));
    }

    #[test]
    fn host_rejects_other_hardware_family_and_prompts_cross_version_rom() {
        let host_rom = RomIdentity::from_rom(&make_test_rom("POKEMON RED", 0x00, 0x01), ConsoleMode::Dmg);
        let mut host = NetLinkController::new();
        let addr = host
            .start_host(
                "127.0.0.1:0",
                "9999".to_owned(),
                host_rom.clone(),
                RomMatchPolicy::PromptCrossVersion,
            )
            .expect("start host");

        // 模擬另一套架構 (如 SNES) 送出正確 FGBL 外殼但 hardware_family 不同
        {
            let mut snes_client = TcpStream::connect(addr).expect("connect snes client");
            let fake_hello = serde_json::json!({
                "protocol_version": LINK_PROTOCOL_VERSION,
                "hardware_family": "SNES",
                "console_mode": "SuperFamicom",
                "rom": host_rom,
                "room_token": "9999"
            });
            let bytes = serde_json::to_vec(&fake_hello).unwrap();
            write_framed_packet(&mut snes_client, &bytes).unwrap();
        }
        assert!(wait_until(Duration::from_secs(2), || {
            matches!(host.state(), NetLinkState::Failed { .. })
        }));

        // 再測跨版本遊戲：等待 Host UI 確認後才連線成功
        let addr2 = host
            .start_host(
                "127.0.0.1:0",
                "9999".to_owned(),
                host_rom,
                RomMatchPolicy::PromptCrossVersion,
            )
            .expect("restart host");
        let peer_rom = RomIdentity::from_rom(&make_test_rom("POKEMON BLUE", 0x00, 0x02), ConsoleMode::Dmg);
        let mut client = NetLinkController::new();
        client
            .start_join(addr2.to_string(), "9999".to_owned(), peer_rom)
            .expect("join cross version");

        assert!(wait_until(Duration::from_secs(2), || {
            matches!(
                host.state(),
                NetLinkState::AwaitingPeerConfirmation { ref peer_rom_title, .. }
                if peer_rom_title == "POKEMON BLUE"
            )
        }));

        host.respond_peer_confirmation(true);
        assert!(wait_until(Duration::from_secs(2), || {
            matches!(host.state(), NetLinkState::Connected { .. })
                && matches!(client.state(), NetLinkState::Connected { .. })
        }));
    }

    #[test]
    fn two_gameboy_instances_exchange_serial_bytes_over_tcp_loopback() {
        let mut master_rom = make_test_rom("DR.MARIO", 0x00, 0x00);
        // 0x0100: LD A, 0xA5; LDH (0x01), A; LD A, 0x81; LDH (0x02), A; JR -2
        master_rom[0x0100..0x010A]
            .copy_from_slice(&[0x3E, 0xA5, 0xE0, 0x01, 0x3E, 0x81, 0xE0, 0x02, 0x18, 0xFE]);

        let mut slave_rom = make_test_rom("DR.MARIO", 0x00, 0x00);
        // 0x0100: LD A, 0x5A; LDH (0x01), A; LD A, 0x80; LDH (0x02), A; JR -2
        slave_rom[0x0100..0x010A]
            .copy_from_slice(&[0x3E, 0x5A, 0xE0, 0x01, 0x3E, 0x80, 0xE0, 0x02, 0x18, 0xFE]);

        let rom_id = RomIdentity::from_rom(&master_rom, ConsoleMode::Dmg);
        let mut host = NetLinkController::new();
        let addr = host
            .start_host(
                "127.0.0.1:0",
                "4242".to_owned(),
                rom_id.clone(),
                RomMatchPolicy::Strict,
            )
            .expect("host start");

        let mut join = NetLinkController::new();
        join.start_join(addr.to_string(), "4242".to_owned(), rom_id)
            .expect("join start");

        assert!(wait_until(Duration::from_secs(2), || {
            matches!(host.state(), NetLinkState::Connected { .. })
                && matches!(join.state(), NetLinkState::Connected { .. })
        }));

        let mut master_gb = GameBoy::new();
        let mut slave_gb = GameBoy::new();
        master_gb.load_rom_from_bytes(master_rom).unwrap();
        slave_gb.load_rom_from_bytes(slave_rom).unwrap();
        master_gb.set_serial_backend(Box::new(host.create_serial_bridge()));
        slave_gb.set_serial_backend(Box::new(join.create_serial_bridge()));

        // Slave 先待機 0x80，再讓 Master 啟動並完成 4,096 T-cycles 交換
        slave_gb.run_instructions(10);
        master_gb.run_instructions(4);
        assert_eq!(master_gb.mmu.read_byte(0xFF02) & 0x80, 0x80);

        while master_gb.cycles < u64::from(NORMAL_SERIAL_TRANSFER_CYCLES) + 200 {
            master_gb.run_instructions(1);
            slave_gb.run_instructions(1);
        }

        // 等待 Slave 收到對端回應（TCP 回環通常在數毫秒內完成）
        assert!(wait_until(Duration::from_secs(2), || {
            slave_gb.run_instructions(1);
            (slave_gb.mmu.read_byte(0xFF02) & 0x80) == 0x00
        }));

        assert_eq!(master_gb.mmu.read_byte(0xFF01), 0x5A);
        assert_eq!(slave_gb.mmu.read_byte(0xFF01), 0xA5);
        assert_eq!(master_gb.mmu.read_byte(0xFF0F) & 0x08, 0x08);
        assert_eq!(slave_gb.mmu.read_byte(0xFF0F) & 0x08, 0x08);
    }
}

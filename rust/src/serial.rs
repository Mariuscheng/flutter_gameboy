// Game Boy Serial Link Cable 抽象層（0xFF01 SB / 0xFF02 SC）
// 核心只依賴純介面 `SerialBackend`，不直接碰觸網路 socket。

use std::collections::VecDeque;
use std::fmt::Debug;
use std::sync::{Arc, Mutex};

/// 標準 DMG / 普通模式 Serial (8,192 Hz) 完成 8-bit 交換所需基準 T-cycles。
pub const NORMAL_SERIAL_TRANSFER_CYCLES: u16 = 4_096;
/// CGB 快速模式 Serial (262,144 Hz, SC bit 1 = 1) 所需基準 T-cycles。
pub const FAST_SERIAL_TRANSFER_CYCLES: u16 = 128;

pub trait SerialBackend: Send + Debug {
    /// 是否已接上真實或虛擬連線線（false 時維持 Blargg 單機即時完成語意）。
    fn is_connected(&self) -> bool;

    /// Master (SC = 0x81/0x83) 啟動傳送當下通知（可提前送出封包降低延遲）。
    fn begin_master_transfer(&mut self, outgoing: u8);

    /// Master 經過傳輸週期後取得對端回傳的 1 byte（未連線或超時回傳 0xFF）。
    fn finish_master_transfer(&mut self, outgoing: u8) -> u8;

    /// Slave (SC = 0x80) 備妥待交換資料。
    fn arm_slave(&mut self, outgoing: u8);

    /// 取消未完成的 Slave 待機（例如遊戲改寫 SC bit 7 = 0）。
    fn disarm_slave(&mut self);

    /// 輪詢是否有對端 Master 送來的 byte；若有則傳回並完成本次 Slave 接收。
    fn poll_slave_incoming(&mut self) -> Option<u8>;
}

/// 單機無接線模式：不阻斷任何 CPU 週期，保留 Blargg `serial_output` 與 `0xFF` 行為。
#[derive(Debug, Default)]
pub struct DisconnectedSerial {}

impl SerialBackend for DisconnectedSerial {
    fn is_connected(&self) -> bool {
        false
    }

    fn begin_master_transfer(&mut self, _outgoing: u8) {}

    fn finish_master_transfer(&mut self, _outgoing: u8) -> u8 {
        0xFF
    }

    fn arm_slave(&mut self, _outgoing: u8) {}

    fn disarm_slave(&mut self) {}

    fn poll_slave_incoming(&mut self) -> Option<u8> {
        None
    }
}

#[derive(Debug, Default)]
struct DualLinkSlot {
    armed_outgoing: Option<u8>,
    incoming_queue: VecDeque<u8>,
}

#[derive(Debug, Default)]
struct DualLinkShared {
    slots: [DualLinkSlot; 2],
}

/// 本機記憶體雙實例虛擬 Link Cable（供無網路單元測試與雙機硬體時序驗證）。
#[derive(Debug)]
pub struct LocalDualLink {
    shared: Arc<Mutex<DualLinkShared>>,
    self_index: usize,
}

impl LocalDualLink {
    pub fn pair() -> (Self, Self) {
        let shared = Arc::new(Mutex::new(DualLinkShared::default()));
        (
            Self {
                shared: Arc::clone(&shared),
                self_index: 0,
            },
            Self {
                shared,
                self_index: 1,
            },
        )
    }

    fn peer_index(&self) -> usize {
        1 - self.self_index
    }
}

impl SerialBackend for LocalDualLink {
    fn is_connected(&self) -> bool {
        true
    }

    fn begin_master_transfer(&mut self, _outgoing: u8) {}

    fn finish_master_transfer(&mut self, outgoing: u8) -> u8 {
        let Ok(mut guard) = self.shared.lock() else {
            return 0xFF;
        };
        let peer_idx = self.peer_index();
        let Some(peer_outgoing) = guard.slots[peer_idx].armed_outgoing.take() else {
            return 0xFF;
        };
        guard.slots[peer_idx].incoming_queue.push_back(outgoing);
        peer_outgoing
    }

    fn arm_slave(&mut self, outgoing: u8) {
        if let Ok(mut guard) = self.shared.lock() {
            guard.slots[self.self_index].armed_outgoing = Some(outgoing);
        }
    }

    fn disarm_slave(&mut self) {
        if let Ok(mut guard) = self.shared.lock() {
            guard.slots[self.self_index].armed_outgoing = None;
        }
    }

    fn poll_slave_incoming(&mut self) -> Option<u8> {
        let Ok(mut guard) = self.shared.lock() else {
            return None;
        };
        guard.slots[self.self_index].incoming_queue.pop_front()
    }
}

#[cfg(test)]
mod tests {
    use super::{DisconnectedSerial, LocalDualLink, SerialBackend};

    #[test]
    fn disconnected_serial_reports_offline_and_returns_ff() {
        let mut serial = DisconnectedSerial {};
        assert!(!serial.is_connected());
        serial.begin_master_transfer(0x42);
        assert_eq!(serial.finish_master_transfer(0x42), 0xFF);
        serial.arm_slave(0x11);
        assert_eq!(serial.poll_slave_incoming(), None);
    }

    #[test]
    fn local_dual_link_exchanges_bytes_symmetrically() {
        let (mut host, mut client) = LocalDualLink::pair();
        assert!(host.is_connected());
        assert!(client.is_connected());

        // Client (Slave) 準備好 0x99，Host (Master) 送出 0x42
        client.arm_slave(0x99);
        host.begin_master_transfer(0x42);
        assert_eq!(host.finish_master_transfer(0x42), 0x99);
        assert_eq!(client.poll_slave_incoming(), Some(0x42));
        assert_eq!(client.poll_slave_incoming(), None);

        // Slave 未待機時 Master 安全回傳 0xFF
        host.begin_master_transfer(0x55);
        assert_eq!(host.finish_master_transfer(0x55), 0xFF);
    }
}

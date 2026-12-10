// 記憶體管理單元 (MMU) - 負責 CPU 與記憶體/I/O 的通訊
// 整合操作碼資料和記憶體映射

use crate::gameboy::ConsoleMode;
use crate::ppu::{LcdMode, Ppu};
use crate::serial::{
    DisconnectedSerial, FAST_SERIAL_TRANSFER_CYCLES, NORMAL_SERIAL_TRANSFER_CYCLES, SerialBackend,
};

pub trait IoHandler {
    fn read_io(&self, address: u16) -> u8;
    fn write_io(&mut self, address: u16, value: u8, interrupt_flags: &mut u8);
}

/// 功能啟用狀態
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EnableState {
    Enabled,
    Disabled,
}

/// MBC1 分頁模式（0 = ROM banking，1 = RAM banking）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BankingMode {
    #[default]
    Rom,
    Ram,
}

/// CGB CPU 時脈倍率（Normal = 4.194 MHz，Double = 8.388 MHz）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SpeedMode {
    #[default]
    Normal,
    Double,
}

/// 卡帶記憶體控制器（MBC）狀態模型，以列舉隔離各 Mapper 的專屬欄位。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum CartridgeMapper {
    #[default]
    RomOnly,
    Mbc1 {
        rom_bank: u16,
        ram_bank: u8,
        ram_state: EnableState,
        banking_mode: BankingMode,
    },
    Mbc2 {
        rom_bank: u8,
        ram_state: EnableState,
    },
    Mbc3 {
        rom_bank: u8,
        ram_bank: u8,
        ram_state: EnableState,
        rtc_register: Option<u8>,
    },
    Mbc5 {
        rom_bank: u16,
        ram_bank: u8,
        ram_state: EnableState,
    },
}

impl CartridgeMapper {
    pub fn from_cartridge_type(cartridge_type: u8) -> Self {
        match cartridge_type {
            0x01..=0x03 => Self::Mbc1 {
                rom_bank: 1,
                ram_bank: 0,
                ram_state: EnableState::Disabled,
                banking_mode: BankingMode::Rom,
            },
            0x05..=0x06 => Self::Mbc2 {
                rom_bank: 1,
                ram_state: EnableState::Disabled,
            },
            0x0F..=0x13 => Self::Mbc3 {
                rom_bank: 1,
                ram_bank: 0,
                ram_state: EnableState::Disabled,
                rtc_register: None,
            },
            0x19..=0x1E => Self::Mbc5 {
                rom_bank: 1,
                ram_bank: 0,
                ram_state: EnableState::Disabled,
            },
            _ => Self::RomOnly,
        }
    }

    fn rom_bank(&self) -> usize {
        match *self {
            Self::RomOnly => 1,
            Self::Mbc1 { rom_bank, .. } | Self::Mbc5 { rom_bank, .. } => rom_bank as usize,
            Self::Mbc2 { rom_bank, .. } | Self::Mbc3 { rom_bank, .. } => rom_bank as usize,
        }
    }

    fn ram_state(&self) -> EnableState {
        match *self {
            Self::RomOnly => EnableState::Disabled,
            Self::Mbc1 { ram_state, .. }
            | Self::Mbc2 { ram_state, .. }
            | Self::Mbc3 { ram_state, .. }
            | Self::Mbc5 { ram_state, .. } => ram_state,
        }
    }

    fn effective_ram_bank(&self) -> Option<usize> {
        match *self {
            Self::RomOnly | Self::Mbc2 { .. } => None,
            Self::Mbc1 {
                ram_bank,
                banking_mode,
                ..
            } => Some(if banking_mode == BankingMode::Rom {
                0
            } else {
                ram_bank as usize
            }),
            Self::Mbc3 {
                ram_bank,
                rtc_register,
                ..
            } => {
                if rtc_register.is_some() {
                    None
                } else {
                    Some(ram_bank as usize)
                }
            }
            Self::Mbc5 { ram_bank, .. } => Some(ram_bank as usize),
        }
    }

    fn write_control(&mut self, address: u16, value: u8) {
        let enable_from = |val: u8| {
            if (val & 0x0F) == 0x0A {
                EnableState::Enabled
            } else {
                EnableState::Disabled
            }
        };

        match self {
            Self::RomOnly => {}
            Self::Mbc1 {
                rom_bank,
                ram_bank,
                ram_state,
                banking_mode,
            } => match address {
                0x0000..=0x1FFF => *ram_state = enable_from(value),
                0x2000..=0x3FFF => {
                    let low = u16::from(value & 0x1F).max(1);
                    *rom_bank = (*rom_bank & 0x60) | low;
                }
                0x4000..=0x5FFF => match banking_mode {
                    BankingMode::Rom => {
                        *rom_bank = (*rom_bank & 0x1F) | (u16::from(value & 0x03) << 5);
                    }
                    BankingMode::Ram => *ram_bank = value & 0x03,
                },
                0x6000..=0x7FFF => {
                    *banking_mode = if (value & 0x01) == 0 {
                        BankingMode::Rom
                    } else {
                        BankingMode::Ram
                    };
                }
                _ => {}
            },
            Self::Mbc2 {
                rom_bank,
                ram_state,
            } => {
                if address <= 0x3FFF {
                    if (address & 0x0100) == 0 {
                        *ram_state = enable_from(value);
                    } else {
                        *rom_bank = (value & 0x0F).max(1);
                    }
                }
            }
            Self::Mbc3 {
                rom_bank,
                ram_bank,
                ram_state,
                rtc_register,
            } => match address {
                0x0000..=0x1FFF => *ram_state = enable_from(value),
                0x2000..=0x3FFF => *rom_bank = (value & 0x7F).max(1),
                0x4000..=0x5FFF => match value {
                    0x00..=0x03 => {
                        *ram_bank = value;
                        *rtc_register = None;
                    }
                    0x08..=0x0C => *rtc_register = Some(value),
                    _ => {}
                },
                0x6000..=0x7FFF => {}
                _ => {}
            },
            Self::Mbc5 {
                rom_bank,
                ram_bank,
                ram_state,
            } => match address {
                0x0000..=0x1FFF => *ram_state = enable_from(value),
                0x2000..=0x2FFF => *rom_bank = (*rom_bank & 0x0100) | u16::from(value),
                0x3000..=0x3FFF => {
                    *rom_bank = (*rom_bank & 0x00FF) | (u16::from(value & 0x01) << 8);
                }
                0x4000..=0x5FFF => *ram_bank = value & 0x0F,
                _ => {}
            },
        }
    }
}

pub struct Mmu {
    pub rom: Vec<u8>,          // ROM 數據 (包含所有銀行)
    pub wram: Vec<u8>,         // WRAM - CGB 32KB (8 × 4KB banks)；DMG 使用前 8KB
    pub ext_ram: Vec<u8>,      // 外部卡帶 RAM (根據 MBC 分頁)
    pub vram: Vec<u8>,         // VRAM - CGB 16KB (2 × 8KB banks)；DMG 使用 Bank 0
    pub oam: Vec<u8>,          // OAM - 160 位元組物件屬性記憶體
    pub hram: [u8; 127],       // HRAM - 127 位元組高位 RAM
    pub ie: u8,                // 中斷啟用寄存器
    pub if_reg: u8,            // 中斷標誌寄存器 (0xFF0F)
    pub serial_data: u8,       // 專用的串口數據寄存器 (SB)
    pub serial_control: u8,    // 專用的串口控制寄存器 (SC)
    pub serial_output: String, // 串口輸出緩衝區 (用於測試 ROM)
    serial_backend: Box<dyn SerialBackend>,
    serial_cycles_remaining: u16,

    // CGB Banking 與 HDMA 狀態
    pub console_mode: ConsoleMode,
    pub speed_mode: SpeedMode,
    pub speed_switch_armed: bool,
    pub vram_bank: u8,
    pub svbk: u8,
    hdma_src: u16,
    hdma_dst: u16,
    hdma_blocks_remaining: u8,
    hdma_active: bool,

    // MBC (Memory Bank Controller) 相關狀態
    pub mapper: CartridgeMapper,

    io_handler: Option<Box<dyn IoHandler>>,

    // 供 CPU-side VRAM/OAM 存取限制使用（PPU 內部讀取不受限）
    ppu: Option<*mut Ppu>,

    // 讀-改-寫指令的寫入會延後到硬體正確的 cycle 才真正套用
    pub capture_writes: bool,
    pub captured_writes: Vec<(u16, u8)>,
}

impl std::fmt::Debug for Mmu {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // 大型緩衝區只輸出長度，避免 Debug 輸出被幾十 KB 的內容淹沒；
        // `io_handler` 是 trait object，沒有 Debug 可比。
        f.debug_struct("Mmu")
            .field("rom_len", &self.rom.len())
            .field("wram_len", &self.wram.len())
            .field("ext_ram_len", &self.ext_ram.len())
            .field("vram_len", &self.vram.len())
            .field("oam_len", &self.oam.len())
            .field("hram_len", &self.hram.len())
            .field("ie", &self.ie)
            .field("if_reg", &self.if_reg)
            .field("serial_data", &self.serial_data)
            .field("serial_control", &self.serial_control)
            .field("serial_output", &self.serial_output)
            .field("console_mode", &self.console_mode)
            .field("speed_mode", &self.speed_mode)
            .field("vram_bank", &self.vram_bank)
            .field("svbk", &self.svbk)
            .field("mapper", &self.mapper)
            .finish_non_exhaustive()
    }
}

impl Mmu {
    pub fn new() -> Self {
        Mmu {
            rom: vec![0; 0x8000],
            wram: vec![0; 0x8000], // 32KB WRAM (8 × 4KB banks)
            ext_ram: Vec::new(),
            vram: vec![0; 0x4000], // 16KB VRAM (2 × 8KB banks)
            oam: vec![0; 0xA0],    // 160 位元組 OAM
            hram: [0; 127],
            ie: 0,
            if_reg: 0xE0,
            serial_data: 0,
            serial_control: 0x7E, // SC 預設值
            serial_output: String::new(),
            serial_backend: Box::new(DisconnectedSerial {}),
            serial_cycles_remaining: 0,

            console_mode: ConsoleMode::Dmg,
            speed_mode: SpeedMode::Normal,
            speed_switch_armed: false,
            vram_bank: 0,
            svbk: 1,
            hdma_src: 0,
            hdma_dst: 0x8000,
            hdma_blocks_remaining: 0,
            hdma_active: false,

            mapper: CartridgeMapper::RomOnly,

            io_handler: None,
            ppu: None,
            capture_writes: false,
            captured_writes: Vec::new(),
        }
    }

    // 設置 I/O 處理器
    pub fn set_io_handler(&mut self, handler: Box<dyn IoHandler>) {
        self.io_handler = Some(handler);
    }

    pub fn set_ppu(&mut self, ppu: *mut Ppu) {
        self.ppu = Some(ppu);
    }

    pub fn set_serial_backend(&mut self, backend: Box<dyn SerialBackend>) {
        self.serial_cycles_remaining = 0;
        self.serial_backend = backend;
    }

    pub fn is_serial_connected(&self) -> bool {
        self.serial_backend.is_connected()
    }

    pub fn tick_serial(&mut self, if_reg: &mut u8) {
        if !self.serial_backend.is_connected() {
            return;
        }

        if (self.serial_control & 0x81) == 0x81 {
            if self.serial_cycles_remaining > 1 {
                self.serial_cycles_remaining -= 1;
            } else {
                self.serial_cycles_remaining = 0;
                let incoming = self.serial_backend.finish_master_transfer(self.serial_data);
                self.serial_data = incoming;
                self.serial_control &= 0x7F;
                *if_reg |= 0x08;
            }
        } else if (self.serial_control & 0x81) == 0x80
            && let Some(incoming) = self.serial_backend.poll_slave_incoming()
        {
            self.serial_data = incoming;
            self.serial_control &= 0x7F;
            *if_reg |= 0x08;
        }
    }

    pub fn set_console_mode(&mut self, mode: ConsoleMode) {
        self.console_mode = mode;
        self.speed_mode = SpeedMode::Normal;
        self.speed_switch_armed = false;
        if !mode.is_cgb() {
            self.vram_bank = 0;
            self.svbk = 1;
            self.hdma_active = false;
            self.hdma_blocks_remaining = 0;
        }
    }

    /// 供 `STOP` 指令在 CGB `KEY1` bit 0 已武裝時切換雙倍速模式，回傳是否發生切換。
    pub fn try_speed_switch(&mut self) -> bool {
        if !self.console_mode.is_cgb() || !self.speed_switch_armed {
            return false;
        }
        self.speed_mode = match self.speed_mode {
            SpeedMode::Normal => SpeedMode::Double,
            SpeedMode::Double => SpeedMode::Normal,
        };
        self.speed_switch_armed = false;
        true
    }

    /// 供 PPU 依指定 VRAM bank（0 或 1）讀取 0x8000..=0x9FFF，不受 CPU `VBK` 切換影響。
    pub fn read_vram_bank(&self, bank: u8, address: u16) -> u8 {
        if !(0x8000..=0x9FFF).contains(&address) {
            return 0xFF;
        }
        let bank_idx = if self.console_mode.is_cgb() {
            usize::from(bank & 0x01)
        } else {
            0
        };
        self.vram[(bank_idx * 0x2000) + usize::from(address - 0x8000)]
    }

    fn wram_index(&self, address: u16) -> usize {
        let offset = match address {
            0xC000..=0xDFFF => address - 0xC000,
            0xE000..=0xFDFF => address - 0xE000,
            _ => return 0,
        };
        if offset < 0x1000 {
            usize::from(offset)
        } else {
            let bank = if self.console_mode.is_cgb() {
                usize::from((self.svbk & 0x07).max(1))
            } else {
                1
            };
            (bank * 0x1000) + usize::from(offset - 0x1000)
        }
    }

    fn current_vram_index(&self, address: u16) -> usize {
        let bank = if self.console_mode.is_cgb() {
            usize::from(self.vram_bank & 0x01)
        } else {
            0
        };
        (bank * 0x2000) + usize::from(address - 0x8000)
    }

    fn hdma_copy_block(&mut self) {
        let src = self.hdma_src & 0xFFF0;
        let dst = 0x8000 | (self.hdma_dst & 0x1FF0);
        let bank = if self.console_mode.is_cgb() {
            usize::from(self.vram_bank & 0x01)
        } else {
            0
        };
        let vram_offset = (bank * 0x2000) + usize::from(dst - 0x8000);
        for i in 0..16u16 {
            let byte = self.read_byte_ppu(src.wrapping_add(i));
            self.vram[vram_offset + usize::from(i)] = byte;
        }
        self.hdma_src = src.wrapping_add(16);
        self.hdma_dst = 0x8000 | (dst.wrapping_add(16) & 0x1FF0);
    }

    /// 若 HBlank DMA 啟用，搬移一個 16-byte 區塊；HBlank 期間每次呼叫最多搬移一次。
    pub fn step_hblank_dma(&mut self) {
        if !self.console_mode.is_cgb() || !self.hdma_active || self.hdma_blocks_remaining == 0 {
            return;
        }
        self.hdma_copy_block();
        self.hdma_blocks_remaining -= 1;
        if self.hdma_blocks_remaining == 0 {
            self.hdma_active = false;
        }
    }
}

impl Mmu {
    // 給 PPU/DMA 內部使用：不受 CPU-side VRAM/OAM 存取限制影響
    pub fn read_byte_ppu(&self, address: u16) -> u8 {
        match address {
            0x0000..=0x3FFF => self.rom.get(address as usize).copied().unwrap_or(0xFF), // ROM Bank 0
            0x4000..=0x7FFF => {
                // ROM Bank N
                if self.rom.is_empty() {
                    return 0xFF;
                }
                let bank = self.mapper.rom_bank();
                let addr = (bank * 0x4000) + (address as usize - 0x4000);
                self.rom[addr % self.rom.len()]
            }
            0x8000..=0x9FFF => self.vram[self.current_vram_index(address)], // VRAM
            0xA000..=0xBFFF => {
                // 外部 RAM
                if self.mapper.ram_state() != EnableState::Enabled || self.ext_ram.is_empty() {
                    return 0xFF;
                }
                match self.mapper {
                    CartridgeMapper::Mbc2 { .. } => {
                        let offset = (address as usize) & 0x01FF;
                        0xF0 | (self.ext_ram[offset % self.ext_ram.len()] & 0x0F)
                    }
                    CartridgeMapper::Mbc3 {
                        rtc_register: Some(_),
                        ..
                    } => 0x00,
                    _ => {
                        let Some(bank) = self.mapper.effective_ram_bank() else {
                            return 0xFF;
                        };
                        let addr = (bank * 0x2000) + (address as usize - 0xA000);
                        self.ext_ram[addr % self.ext_ram.len()]
                    }
                }
            }
            0xC000..=0xFDFF => self.wram[self.wram_index(address)], // WRAM + Echo RAM
            0xFE00..=0xFE9F => self.oam[(address - 0xFE00) as usize], // OAM
            0xFEA0..=0xFEFF => 0xFF,                                // 未使用區域
            0xFF00..=0xFF7F => {
                match address {
                    0xFF01 => self.serial_data,
                    0xFF02 => self.serial_control | 0x7E,
                    0xFF0F => self.if_reg | 0xE0, // 高 3 位始終為 1
                    0xFF4D => {
                        if self.console_mode.is_cgb() {
                            let speed_bit = if self.speed_mode == SpeedMode::Double {
                                0x80
                            } else {
                                0x00
                            };
                            let armed_bit = u8::from(self.speed_switch_armed);
                            speed_bit | 0x7E | armed_bit
                        } else {
                            0xFF
                        }
                    }
                    0xFF4F => {
                        if self.console_mode.is_cgb() {
                            0xFE | (self.vram_bank & 0x01)
                        } else {
                            0xFF
                        }
                    }
                    0xFF51..=0xFF54 => 0xFF,
                    0xFF55 => {
                        if !self.console_mode.is_cgb() {
                            0xFF
                        } else if self.hdma_active {
                            self.hdma_blocks_remaining.saturating_sub(1) & 0x7F
                        } else if self.hdma_blocks_remaining == 0 {
                            0xFF
                        } else {
                            0x80 | (self.hdma_blocks_remaining.saturating_sub(1) & 0x7F)
                        }
                    }
                    0xFF70 => {
                        if self.console_mode.is_cgb() {
                            0xF8 | (self.svbk & 0x07)
                        } else {
                            0xFF
                        }
                    }
                    _ => {
                        if let Some(ref handler) = self.io_handler {
                            handler.as_ref().read_io(address)
                        } else {
                            0
                        }
                    }
                }
            } // I/O 寄存器
            0xFF80..=0xFFFE => self.hram[(address - 0xFF80) as usize], // HRAM
            0xFFFF => self.ie,                                      // IE
        }
    }

    pub fn read_byte(&self, address: u16) -> u8 {
        // CPU-side VRAM/OAM 存取限制：
        // - Mode 3 (PixelTransfer) 時，CPU 不能存取 VRAM
        // - Mode 2/3 時，CPU 不能存取 OAM
        if let Some(ppu_ptr) = self.ppu {
            unsafe {
                let lcd_enabled = ((*ppu_ptr).lcdc & 0x80) != 0;
                if lcd_enabled {
                    match address {
                        0x8000..=0x9FFF => {
                            if (*ppu_ptr).mode == LcdMode::PixelTransfer {
                                return 0xFF;
                            }
                        }
                        0xFE00..=0xFE9F => {
                            if matches!(
                                (*ppu_ptr).mode,
                                LcdMode::OamSearch | LcdMode::PixelTransfer
                            ) {
                                return 0xFF;
                            }
                        }
                        _ => {}
                    }
                }
            }
        }

        self.read_byte_ppu(address)
    }

    pub fn write_byte(&mut self, address: u16, value: u8) {
        // 讀-改-寫指令：寫入先記錄下來，等 CPU 走到硬體正確的 cycle 再套用
        if self.capture_writes {
            self.captured_writes.push((address, value));
            return;
        }

        // CPU-side VRAM/OAM 存取限制（同 read_byte 的規則）
        if let Some(ppu_ptr) = self.ppu {
            unsafe {
                let lcd_enabled = ((*ppu_ptr).lcdc & 0x80) != 0;
                if lcd_enabled {
                    match address {
                        0x8000..=0x9FFF => {
                            if (*ppu_ptr).mode == LcdMode::PixelTransfer {
                                return;
                            }
                        }
                        0xFE00..=0xFE9F => {
                            if matches!(
                                (*ppu_ptr).mode,
                                LcdMode::OamSearch | LcdMode::PixelTransfer
                            ) {
                                return;
                            }
                        }
                        _ => {}
                    }
                }
            }
        }

        match address {
            0x0000..=0x7FFF => self.mapper.write_control(address, value),
            0x8000..=0x9FFF => {
                let idx = self.current_vram_index(address);
                self.vram[idx] = value;
            } // VRAM
            0xA000..=0xBFFF => {
                // 外部 RAM
                if self.mapper.ram_state() == EnableState::Enabled && !self.ext_ram.is_empty() {
                    match self.mapper {
                        CartridgeMapper::Mbc2 { .. } => {
                            let len = self.ext_ram.len();
                            self.ext_ram[(address as usize & 0x01FF) % len] = value & 0x0F;
                        }
                        CartridgeMapper::Mbc3 {
                            rtc_register: Some(_),
                            ..
                        } => {}
                        _ => {
                            if let Some(bank) = self.mapper.effective_ram_bank() {
                                let addr = (bank * 0x2000) + (address as usize - 0xA000);
                                let len = self.ext_ram.len();
                                self.ext_ram[addr % len] = value;
                            }
                        }
                    }
                }
            }
            0xC000..=0xFDFF => {
                let idx = self.wram_index(address);
                self.wram[idx] = value;
            } // WRAM + Echo RAM
            0xFE00..=0xFE9F => self.oam[(address - 0xFE00) as usize] = value, // OAM
            0xFEA0..=0xFEFF => {}                                             // 未使用
            0xFF00..=0xFF7F => {
                if address == 0xFF0F {
                    self.if_reg = value | 0xE0;
                } else if address == 0xFF01 {
                    // Serial Data (SB)
                    self.serial_data = value;
                } else if address == 0xFF02 {
                    // Serial Control (SC)
                    self.serial_control = value;
                    if (value & 0x80) == 0 {
                        self.serial_cycles_remaining = 0;
                        self.serial_backend.disarm_slave();
                    } else if (value & 0x81) == 0x81 {
                        if !self.serial_backend.is_connected() {
                            // 單機無接線時維持 Blargg 測試 ROM 串口輸出與即時完成行為
                            let char_byte = self.serial_data;
                            if (0x20..0x7F).contains(&char_byte) {
                                self.serial_output.push(char_byte as char);
                            } else if char_byte == 0x0A {
                                self.serial_output.push('\n');
                            }
                            self.serial_control &= 0x7F;
                            self.if_reg |= 0x08;
                            self.serial_data = 0xFF;
                        } else {
                            let fast_cgb = self.console_mode.is_cgb() && (value & 0x02) != 0;
                            self.serial_cycles_remaining = if fast_cgb {
                                FAST_SERIAL_TRANSFER_CYCLES
                            } else {
                                NORMAL_SERIAL_TRANSFER_CYCLES
                            };
                            self.serial_backend.disarm_slave();
                            self.serial_backend.begin_master_transfer(self.serial_data);
                        }
                    } else {
                        // External Clock (bit 0 = 0, bit 7 = 1)：等待對端 Master 發起交換
                        self.serial_cycles_remaining = 0;
                        if self.serial_backend.is_connected() {
                            self.serial_backend.arm_slave(self.serial_data);
                        }
                    }
                } else if address == 0xFF4D {
                    if self.console_mode.is_cgb() {
                        self.speed_switch_armed = (value & 0x01) != 0;
                    }
                } else if address == 0xFF4F {
                    if self.console_mode.is_cgb() {
                        self.vram_bank = value & 0x01;
                    }
                } else if (0xFF51..=0xFF55).contains(&address) {
                    if self.console_mode.is_cgb() {
                        match address {
                            0xFF51 => {
                                self.hdma_src = (self.hdma_src & 0x00FF) | (u16::from(value) << 8);
                            }
                            0xFF52 => {
                                self.hdma_src = (self.hdma_src & 0xFF00) | u16::from(value & 0xF0);
                            }
                            0xFF53 => {
                                self.hdma_dst = 0x8000
                                    | (self.hdma_dst & 0x00FF)
                                    | (u16::from(value & 0x1F) << 8);
                            }
                            0xFF54 => {
                                self.hdma_dst =
                                    0x8000 | (self.hdma_dst & 0x1F00) | u16::from(value & 0xF0);
                            }
                            0xFF55 => {
                                if self.hdma_active && (value & 0x80) == 0 {
                                    self.hdma_active = false;
                                } else if (value & 0x80) == 0 {
                                    let blocks = usize::from(value & 0x7F) + 1;
                                    for _ in 0..blocks {
                                        self.hdma_copy_block();
                                    }
                                    self.hdma_active = false;
                                    self.hdma_blocks_remaining = 0;
                                } else {
                                    self.hdma_active = true;
                                    self.hdma_blocks_remaining = (value & 0x7F) + 1;
                                }
                            }
                            _ => {}
                        }
                    }
                } else if address == 0xFF70 {
                    if self.console_mode.is_cgb() {
                        self.svbk = value & 0x07;
                    }
                } else if address == 0xFF46 {
                    // 執行 OAM DMA 傳輸
                    self.perform_dma(value);
                    // 同時更新 PPU 的暫存器
                    if let Some(ref mut handler) = self.io_handler {
                        let mut if_reg = self.if_reg;
                        handler.as_mut().write_io(address, value, &mut if_reg);
                        self.if_reg = if_reg;
                    }
                } else if let Some(ref mut handler) = self.io_handler {
                    let mut if_reg = self.if_reg;
                    handler.as_mut().write_io(address, value, &mut if_reg);
                    self.if_reg = if_reg;
                }
            } // I/O 寄存器
            0xFF80..=0xFFFE => self.hram[(address - 0xFF80) as usize] = value, // HRAM
            0xFFFF => self.ie = value,                                        // IE
        }
    }

    // 讀取字組 (little-endian)
    pub fn read_word(&self, address: u16) -> u16 {
        let low = self.read_byte(address);
        let high = self.read_byte(address + 1);
        ((high as u16) << 8) | (low as u16)
    }

    /// DMG OAM corruption bug 的 write corruption。
    ///
    /// `row` 是 PPU 目前在 mode 2 讀取的 OAM row（byte offset，8 的倍數）。
    /// 會把該 row 的第一個 word 換成 `((a ^ c) & (b ^ c)) ^ c`，並把前一個
    /// row 的後三個 word 複製過來（objects 0/1 那一 row 不受影響）。
    pub fn oam_write_corruption(&mut self, row: u16) {
        let row = row as usize;
        if !(8..=152).contains(&row) {
            return;
        }

        let word = |offset: usize| u16::from_le_bytes([self.oam[offset], self.oam[offset + 1]]);
        let a = word(row);
        let b = word(row - 8);
        let c = word(row - 4);
        let glitched = ((a ^ c) & (b ^ c)) ^ c;

        self.oam[row..row + 2].copy_from_slice(&glitched.to_le_bytes());
        for offset in 2..8 {
            self.oam[row + offset] = self.oam[row - 8 + offset];
        }
    }

    // 寫入字組 (little-endian)
    pub fn write_word(&mut self, address: u16, value: u16) {
        let low = (value & 0xFF) as u8;
        let high = ((value >> 8) & 0xFF) as u8;
        self.write_byte(address, low);
        self.write_byte(address + 1, high);
    }

    /// DMG OAM corruption bug 的 read corruption。
    ///
    /// 讀取 `$FE00-$FEFF` 時位址匯流排與 PPU 的 OAM 掃描衝突，會依 PPU
    /// 目前的 OAM row（`row & $18`）套用不同的位元運算，並把前一 row 的
    /// 內容複製過來。公式與 SameBoy 的 DMG 模型一致。
    pub fn oam_read_corruption(&mut self, row: u16) {
        let row = row as usize;
        if !(8..=152).contains(&row) {
            return;
        }

        let mut oam = self.oam.clone();
        let word = |offset: usize| u16::from_le_bytes([oam[offset], oam[offset + 1]]);
        let write_word = |oam: &mut [u8], offset: usize, value: u16| {
            oam[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
        };

        match row & 0x18 {
            // row 0x10/0x30/...：secondary 版本
            0x10 => {
                let value = (word(row - 8) & (word(row - 16) | word(row) | word(row - 4)))
                    | (word(row - 16) & word(row) & word(row - 4));
                write_word(&mut oam, row - 8, value);
                for offset in 0..8 {
                    oam[row - 16 + offset] = oam[row - 8 + offset];
                }
            }
            // row 0x00/0x20/...：tertiary/quaternary 版本
            0x00 => {
                let value = if row == 0x40 {
                    // quaternary（DMG 會輸出 0 的那一版，第一個參數不影響結果）
                    let b = word(row);
                    let c = word(row - 4);
                    let d = word(row - 6);
                    let e = word(row - 8);
                    let f = word(row - 14);
                    let g = word(row - 16);
                    let h = word(row - 32);
                    (e & (h | g | (!d & f) | c | b)) | (c & g & h)
                } else if row == 0x20 {
                    // tertiary 2
                    let a = word(row);
                    let b = word(row - 4);
                    let c = word(row - 8);
                    let d = word(row - 16);
                    let e = word(row - 32);
                    (c & (a | b | d | e)) | (a & b & d & e)
                } else if row == 0x60 {
                    // tertiary 3
                    let a = word(row);
                    let b = word(row - 4);
                    let c = word(row - 8);
                    let d = word(row - 16);
                    let e = word(row - 32);
                    (c & (a | b | d | e)) | (b & d & e)
                } else {
                    // tertiary 1
                    let a = word(row);
                    let b = word(row - 4);
                    let c = word(row - 8);
                    let d = word(row - 16);
                    let e = word(row - 32);
                    c | (a & b & d & e)
                };
                write_word(&mut oam, row - 8, value);
                for offset in 0..8 {
                    let source = oam[row - 8 + offset];
                    oam[row - 16 + offset] = source;
                    oam[row - 32 + offset] = source;
                }
            }
            // row 0x08/0x28/...：簡單版本
            _ => {
                let value = word(row - 8) | (word(row) & word(row - 4));
                write_word(&mut oam, row - 8, value);
                write_word(&mut oam, row, value);
            }
        }

        for offset in 0..8 {
            oam[row + offset] = oam[row - 8 + offset];
        }
        if row == 0x80 {
            for offset in 0..8 {
                oam[offset] = oam[0x80 + offset];
            }
        }

        self.oam = oam;
    }

    // 載入 ROM 資料
    pub fn load_rom_from_bytes(
        &mut self,
        rom_data: Vec<u8>,
    ) -> Result<(), Box<dyn std::error::Error>> {
        const MIN_ROM_SIZE: usize = 0x8000;
        if rom_data.len() < MIN_ROM_SIZE {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!(
                    "ROM too small: {} bytes (minimum {} bytes required)",
                    rom_data.len(),
                    MIN_ROM_SIZE
                ),
            )
            .into());
        }

        // 重新分配 self.rom 以處理不同大小的 ROM (MBC)，並重置分頁與外部 RAM 狀態
        self.rom = rom_data;
        self.mapper = CartridgeMapper::from_cartridge_type(self.rom[0x147]);
        self.ext_ram.clear();

        let ram_size = if matches!(self.mapper, CartridgeMapper::Mbc2 { .. }) {
            512
        } else {
            match self.rom[0x149] {
                0x01 => 2 * 1024,
                0x02 => 8 * 1024,
                0x03 => 32 * 1024,
                0x04 => 128 * 1024,
                0x05 => 64 * 1024,
                _ => 0,
            }
        };

        if ram_size > 0 {
            self.ext_ram = vec![0; ram_size];
        }

        Ok(())
    }

    pub fn load_save_file(&mut self, path: &std::path::Path) -> std::io::Result<()> {
        if self.ext_ram.is_empty() {
            return Ok(());
        }
        let data = std::fs::read(path)?;
        let len = data.len().min(self.ext_ram.len());
        self.ext_ram[..len].copy_from_slice(&data[..len]);
        Ok(())
    }

    pub fn save_external_ram(&self, path: &std::path::Path) -> std::io::Result<()> {
        if self.ext_ram.is_empty() {
            return Ok(());
        }
        std::fs::write(path, &self.ext_ram)
    }

    // 執行 OAM DMA 傳輸 (0xFF46)
    fn perform_dma(&mut self, value: u8) {
        let source_base = (value as u16) << 8;
        for i in 0..0xA0 {
            let byte = self.read_byte_ppu(source_base + i);
            self.oam[i as usize] = byte;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Mmu;

    #[test]
    fn external_clock_serial_transfer_does_not_raise_interrupt() {
        let mut mmu = Mmu::new();

        mmu.write_byte(0xFF01, b'A');
        mmu.write_byte(0xFF02, 0x80);

        assert_eq!(mmu.if_reg & 0x08, 0x00);
        assert_eq!(mmu.serial_control & 0x80, 0x80);
        assert!(mmu.serial_output.is_empty());
    }

    #[test]
    fn internal_clock_serial_transfer_raises_interrupt() {
        let mut mmu = Mmu::new();

        mmu.write_byte(0xFF01, b'A');
        mmu.write_byte(0xFF02, 0x81);

        assert_eq!(mmu.if_reg & 0x08, 0x08);
        assert_eq!(mmu.serial_control & 0x80, 0x00);
        assert_eq!(mmu.serial_output, "A");
    }

    #[test]
    fn load_rom_rejects_empty_or_too_small_rom() {
        let mut mmu = Mmu::new();

        assert!(mmu.load_rom_from_bytes(Vec::new()).is_err());
        assert!(mmu.load_rom_from_bytes(vec![0; 0x100]).is_err());
        // 載入失敗後不得破壞既有 ROM 緩衝區
        assert_eq!(mmu.rom.len(), 0x8000);
    }

    #[test]
    fn read_byte_ppu_does_not_panic_on_empty_or_short_rom() {
        let mut mmu = Mmu::new();
        mmu.rom.clear();

        assert_eq!(mmu.read_byte_ppu(0x0000), 0xFF);
        assert_eq!(mmu.read_byte_ppu(0x4000), 0xFF);

        mmu.rom = vec![0xAA; 16];
        assert_eq!(mmu.read_byte_ppu(0x0000), 0xAA);
        assert_eq!(mmu.read_byte_ppu(0x0100), 0xFF);
    }

    #[test]
    fn save_and_load_external_ram_uses_explicit_path() {
        let mut mmu = Mmu::new();
        let mut rom = vec![0u8; 0x8000];
        rom[0x147] = 0x03; // MBC1 + RAM + BATTERY
        rom[0x149] = 0x02; // 8KB RAM
        mmu.load_rom_from_bytes(rom.clone()).unwrap();
        mmu.ext_ram[0] = 0x42;
        mmu.ext_ram[1] = 0x99;

        let path = std::env::temp_dir().join(format!(
            "flutter_gameboy_mmu_save_test_{}.sav",
            std::process::id()
        ));
        mmu.save_external_ram(&path).unwrap();

        let mut loaded = Mmu::new();
        loaded.load_rom_from_bytes(rom).unwrap();
        // 載入 ROM 本身不應自動讀入任何外部存檔
        assert_eq!(loaded.ext_ram[0], 0x00);

        loaded.load_save_file(&path).unwrap();
        assert_eq!(loaded.ext_ram[0], 0x42);
        assert_eq!(loaded.ext_ram[1], 0x99);

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn mbc5_supports_9bit_rom_bank_zero_bank_and_ram_banks() {
        let mut mmu = Mmu::new();
        // 300 個 ROM bank（驗證 9-bit bank >= 256）與 32KB RAM（4 個 8KB bank）
        let mut rom = vec![0u8; 300 * 0x4000];
        rom[0x147] = 0x1B; // MBC5 + RAM + BATTERY
        rom[0x149] = 0x03; // 32KB RAM
        rom[0x0000] = 0xA0; // bank 0
        rom[0x4000] = 0xA1; // bank 1
        rom[260 * 0x4000] = 0xF4; // bank 260 (0x104)

        mmu.load_rom_from_bytes(rom).unwrap();

        // MBC5 允許在 0x4000..=0x7FFF 選取 bank 0
        mmu.write_byte(0x2000, 0x00);
        assert_eq!(mmu.read_byte(0x4000), 0xA0);

        // 切換到 bank 260 (low=0x04, high=0x01)
        mmu.write_byte(0x2000, 0x04);
        mmu.write_byte(0x3000, 0x01);
        assert_eq!(mmu.read_byte(0x4000), 0xF4);

        // 啟用並切換 RAM bank 2
        mmu.write_byte(0x0000, 0x0A);
        mmu.write_byte(0x4000, 0x02);
        mmu.write_byte(0xA000, 0x5C);
        mmu.write_byte(0x4000, 0x00);
        assert_eq!(mmu.read_byte(0xA000), 0x00);
        mmu.write_byte(0x4000, 0x02);
        assert_eq!(mmu.read_byte(0xA000), 0x5C);
    }

    #[test]
    fn mbc3_switches_rom_ram_banks_and_isolates_rtc_selection() {
        let mut mmu = Mmu::new();
        let mut rom = vec![0u8; 4 * 0x4000];
        rom[0x147] = 0x13; // MBC3 + RAM + BATTERY
        rom[0x149] = 0x03; // 32KB RAM
        rom[0x4000] = 0x11;
        rom[3 * 0x4000] = 0x33;

        mmu.load_rom_from_bytes(rom).unwrap();

        // 寫 0 視為 bank 1
        mmu.write_byte(0x2000, 0x00);
        assert_eq!(mmu.read_byte(0x4000), 0x11);

        mmu.write_byte(0x2000, 0x03);
        assert_eq!(mmu.read_byte(0x4000), 0x33);

        mmu.write_byte(0x0000, 0x0A);
        mmu.write_byte(0x4000, 0x01);
        mmu.write_byte(0xA000, 0x77);
        assert_eq!(mmu.read_byte(0xA000), 0x77);

        // 切至 RTC 暫存器時不得覆寫或讀取一般外部 RAM
        mmu.write_byte(0x4000, 0x08);
        mmu.write_byte(0xA000, 0x99);
        assert_eq!(mmu.read_byte(0xA000), 0x00);

        mmu.write_byte(0x4000, 0x01);
        assert_eq!(mmu.read_byte(0xA000), 0x77);
    }

    #[test]
    fn mbc2_masks_internal_ram_nibbles_and_uses_bit8_for_control() {
        let mut mmu = Mmu::new();
        let mut rom = vec![0u8; 4 * 0x4000];
        rom[0x147] = 0x06; // MBC2 + BATTERY
        rom[2 * 0x4000] = 0x22;

        mmu.load_rom_from_bytes(rom).unwrap();

        mmu.write_byte(0x0000, 0x0A); // bit 8 == 0 -> RAM enable
        mmu.write_byte(0x2100, 0x02); // bit 8 == 1 -> ROM bank 2
        assert_eq!(mmu.read_byte(0x4000), 0x22);

        mmu.write_byte(0xA005, 0xFF);
        assert_eq!(mmu.read_byte(0xA005), 0xFF);
        mmu.write_byte(0xA005, 0x3A);
        assert_eq!(mmu.read_byte(0xA005), 0xFA);
    }

    #[test]
    fn cgb_vram_and_wram_banking_switches_banks_independently() {
        let mut mmu = Mmu::new();
        mmu.set_console_mode(super::ConsoleMode::Cgb { dmg_compat: false });

        // VRAM bank 0 vs bank 1 (VBK 0xFF4F)
        mmu.write_byte(0xFF4F, 0x00);
        mmu.write_byte(0x8000, 0x11);
        mmu.write_byte(0xFF4F, 0x01);
        mmu.write_byte(0x8000, 0x22);

        assert_eq!(mmu.read_vram_bank(0, 0x8000), 0x11);
        assert_eq!(mmu.read_vram_bank(1, 0x8000), 0x22);
        assert_eq!(mmu.read_byte(0xFF4F), 0xFF);
        mmu.write_byte(0xFF4F, 0x00);
        assert_eq!(mmu.read_byte(0xFF4F), 0xFE);
        assert_eq!(mmu.read_byte(0x8000), 0x11);

        // WRAM bank 1..=7 (SVBK 0xFF70)，寫 0 視同 bank 1
        mmu.write_byte(0xC000, 0xAA); // bank 0 fixed
        mmu.write_byte(0xFF70, 0x00);
        mmu.write_byte(0xD000, 0x11);
        mmu.write_byte(0xFF70, 0x03);
        mmu.write_byte(0xD000, 0x33);

        assert_eq!(mmu.read_byte(0xC000), 0xAA);
        assert_eq!(mmu.read_byte(0xD000), 0x33);
        assert_eq!(mmu.read_byte(0xF000), 0x33); // Echo RAM mirrors D000 bank 3
        mmu.write_byte(0xFF70, 0x01);
        assert_eq!(mmu.read_byte(0xD000), 0x11);
    }

    #[test]
    fn cgb_gdma_and_hblank_dma_transfer_and_abort() {
        let mut mmu = Mmu::new();
        mmu.set_console_mode(super::ConsoleMode::Cgb { dmg_compat: false });

        // 來源 WRAM 0xC100..0xC120 (2 blocks = 32 bytes)
        for i in 0..32u8 {
            mmu.write_byte(0xC100 + u16::from(i), 0x50 + i);
        }

        // GDMA 至 VRAM bank 1 0x8200
        mmu.write_byte(0xFF4F, 0x01);
        mmu.write_byte(0xFF51, 0xC1);
        mmu.write_byte(0xFF52, 0x00);
        mmu.write_byte(0xFF53, 0x02);
        mmu.write_byte(0xFF54, 0x00);
        mmu.write_byte(0xFF55, 0x01); // 2 blocks GDMA

        assert_eq!(mmu.read_byte(0xFF55), 0xFF);
        assert_eq!(mmu.read_vram_bank(1, 0x8200), 0x50);
        assert_eq!(mmu.read_vram_bank(1, 0x821F), 0x6F);

        // HBlank DMA 2 blocks 後中止
        mmu.write_byte(0xFF51, 0xC1);
        mmu.write_byte(0xFF52, 0x00);
        mmu.write_byte(0xFF53, 0x03);
        mmu.write_byte(0xFF54, 0x00);
        mmu.write_byte(0xFF55, 0x81); // bit 7=1, 2 blocks HBlank DMA

        assert_eq!(mmu.read_byte(0xFF55), 0x01);
        mmu.step_hblank_dma();
        assert_eq!(mmu.read_vram_bank(1, 0x830F), 0x5F);
        assert_eq!(mmu.read_byte(0xFF55), 0x00);

        // 寫 bit 7=0 中止剩餘 1 block
        mmu.write_byte(0xFF55, 0x00);
        assert_eq!(mmu.read_byte(0xFF55), 0x80);
        mmu.step_hblank_dma();
        assert_eq!(mmu.read_vram_bank(1, 0x8310), 0x00);
    }
}

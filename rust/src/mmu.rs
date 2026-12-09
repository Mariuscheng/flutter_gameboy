// 記憶體管理單元 (MMU) - 負責 CPU 與記憶體/I/O 的通訊
// 整合操作碼資料和記憶體映射

use crate::ppu::{LcdMode, Ppu};

pub trait IoHandler {
    fn read_io(&self, address: u16) -> u8;
    fn write_io(&mut self, address: u16, value: u8, interrupt_flags: &mut u8);
}

/// 功能啟用狀態
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum EnableState {
    Enabled,
    Disabled,
}

pub struct Mmu {
    pub rom: Vec<u8>,          // ROM 數據 (包含所有銀行)
    pub wram: [u8; 8192],      // WRAM - 8KB 內部工作 RAM
    pub ext_ram: Vec<u8>,      // 外部卡帶 RAM (根據 MBC 分頁)
    pub vram: Vec<u8>,         // VRAM - 8KB 視訊 RAM
    pub oam: Vec<u8>,          // OAM - 160 位元組物件屬性記憶體
    pub hram: [u8; 127],       // HRAM - 127 位元組高位 RAM
    pub ie: u8,                // 中斷啟用寄存器
    pub if_reg: u8,            // 中斷標誌寄存器 (0xFF0F)
    pub serial_data: u8,       // 專用的串口數據寄存器 (SB)
    pub serial_control: u8,    // 專用的串口控制寄存器 (SC)
    pub serial_output: String, // 串口輸出緩衝區 (用於測試 ROM)

    // MBC (Memory Bank Controller) 相關狀態
    pub mbc_type: u8,
    pub rom_bank: u16,
    pub ram_bank: u8,
    pub ram_state: EnableState,
    pub banking_mode: u8, // 0 = ROM banking, 1 = RAM banking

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
            .field("mbc_type", &self.mbc_type)
            .field("rom_bank", &self.rom_bank)
            .field("ram_bank", &self.ram_bank)
            .field("ram_state", &self.ram_state)
            .field("banking_mode", &self.banking_mode)
            .finish_non_exhaustive()
    }
}

impl Mmu {
    pub fn new() -> Self {
        Mmu {
            rom: vec![0; 0x8000],
            wram: [0; 0x2000],
            ext_ram: Vec::new(),
            vram: vec![0; 0x2000], // 8KB VRAM
            oam: vec![0; 0xA0],    // 160 位元組 OAM
            hram: [0; 127],
            ie: 0,
            if_reg: 0xE0,
            serial_data: 0,
            serial_control: 0x7E, // SC 預設值
            serial_output: String::new(),

            mbc_type: 0,
            rom_bank: 1,
            ram_bank: 0,
            ram_state: EnableState::Disabled,
            banking_mode: 0,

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
}

impl Mmu {
    // 給 PPU/DMA 內部使用：不受 CPU-side VRAM/OAM 存取限制影響
    pub fn read_byte_ppu(&self, address: u16) -> u8 {
        match address {
            0x0000..=0x3FFF => self.rom.get(address as usize).copied().unwrap_or(0xFF), // ROM Bank 0
            0x4000..=0x7FFF => {
                // ROM Bank 1-N (MBC1)
                if self.rom.is_empty() {
                    return 0xFF;
                }
                let bank = if self.mbc_type == 0 { 1 } else { self.rom_bank };
                let addr = (bank as usize * 0x4000) + (address as usize - 0x4000);
                self.rom[addr % self.rom.len()]
            }
            0x8000..=0x9FFF => self.vram[(address - 0x8000) as usize], // VRAM
            0xA000..=0xBFFF => {
                // 外部 RAM
                if self.ram_state == EnableState::Enabled && !self.ext_ram.is_empty() {
                    let addr = (self.ram_bank as usize * 0x2000) + (address as usize - 0xA000);
                    self.ext_ram[addr % self.ext_ram.len()]
                } else {
                    0xFF // 或者 0xFF，取決於硬體行為，通常未連接時回傳 0xFF
                }
            }
            0xC000..=0xDFFF => self.wram[(address - 0xC000) as usize], // WRAM
            0xE000..=0xFDFF => self.wram[(address - 0xE000) as usize], // Echo RAM
            0xFE00..=0xFE9F => self.oam[(address - 0xFE00) as usize],  // OAM
            0xFEA0..=0xFEFF => 0xFF,                                   // 未使用區域
            0xFF00..=0xFF7F => {
                match address {
                    0xFF01 => self.serial_data,
                    0xFF02 => self.serial_control | 0x7E,
                    0xFF0F => self.if_reg | 0xE0, // 高 3 位始終為 1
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
            0xFFFF => self.ie,                                         // IE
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
            0x0000..=0x1FFF => {
                // MBC1: RAM Enable
                if self.mbc_type == 1 {
                    self.ram_state = if (value & 0x0F) == 0x0A {
                        EnableState::Enabled
                    } else {
                        EnableState::Disabled
                    };
                }
            }
            0x2000..=0x3FFF => {
                // MBC1: ROM Bank Number
                if self.mbc_type == 1 {
                    let mut bank = (value & 0x1F) as u16;
                    if bank == 0 {
                        bank = 1;
                    }
                    self.rom_bank = (self.rom_bank & 0x60) | bank;
                }
            }
            0x4000..=0x5FFF => {
                // MBC1: RAM Bank Number / Upper ROM Bank Bits
                if self.mbc_type == 1 {
                    if self.banking_mode == 0 {
                        self.rom_bank = (self.rom_bank & 0x1F) | ((value as u16 & 0x03) << 5);
                    } else {
                        self.ram_bank = value & 0x03;
                    }
                }
            }
            0x6000..=0x7FFF => {
                // MBC1: Banking Mode Select
                if self.mbc_type == 1 {
                    self.banking_mode = value & 0x01;
                }
            }
            0x8000..=0x9FFF => {
                self.vram[(address - 0x8000) as usize] = value;
            } // VRAM
            0xA000..=0xBFFF => {
                // 外部 RAM
                if self.ram_state == EnableState::Enabled && !self.ext_ram.is_empty() {
                    let addr = (self.ram_bank as usize * 0x2000) + (address as usize - 0xA000);
                    let len = self.ext_ram.len();
                    self.ext_ram[addr % len] = value;
                }
            }
            0xC000..=0xDFFF => self.wram[(address - 0xC000) as usize] = value, // WRAM
            0xE000..=0xFDFF => self.wram[(address - 0xE000) as usize] = value, // Echo RAM
            0xFE00..=0xFE9F => self.oam[(address - 0xFE00) as usize] = value,  // OAM
            0xFEA0..=0xFEFF => {}                                              // 未使用
            0xFF00..=0xFF7F => {
                if address == 0xFF0F {
                    self.if_reg = value | 0xE0;
                } else if address == 0xFF01 {
                    // Serial Data (SB)
                    self.serial_data = value;
                } else if address == 0xFF02 {
                    // Serial Control (SC)
                    self.serial_control = value;
                    // DMG 只有在 internal clock (bit 0) 且 start (bit 7) 同時為 1 時，
                    // 才會在本機上完成傳輸並觸發 Serial interrupt。
                    if (value & 0x81) == 0x81 {
                        // 捕獲串口輸出 (用於測試 ROM)
                        let char_byte = self.serial_data;
                        if (0x20..0x7F).contains(&char_byte) {
                            self.serial_output.push(char_byte as char);
                        } else if char_byte == 0x0A {
                            self.serial_output.push('\n');
                        }
                        // 模擬傳輸完成：清除 Bit 7 並觸發 Serial 中斷 (Bit 3)
                        self.serial_control &= 0x7F;
                        self.if_reg |= 0x08;
                        // 模擬沒連接設備時，讀取回來的數據會是 0xFF
                        self.serial_data = 0xFF;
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
            0xFFFF => self.ie = value,                                         // IE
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
        self.mbc_type = 0;
        self.rom_bank = 1;
        self.ram_bank = 0;
        self.ram_state = EnableState::Disabled;
        self.banking_mode = 0;
        self.ext_ram.clear();

        // 檢查 MBC 與 RAM 大小
        match self.rom[0x147] {
            1..=3 => self.mbc_type = 1,       // MBC1
            5..=6 => self.mbc_type = 2,       // MBC2
            0x0F..=0x13 => self.mbc_type = 3, // MBC3
            _ => self.mbc_type = 0,
        }

        let ram_size = match self.rom[0x149] {
            0x01 => 2 * 1024,
            0x02 => 8 * 1024,
            0x03 => 32 * 1024,
            0x04 => 128 * 1024,
            0x05 => 64 * 1024,
            _ => 0,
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
}

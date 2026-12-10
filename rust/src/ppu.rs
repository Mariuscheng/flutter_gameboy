// PPU (Picture Processing Unit) - Game Boy 圖形處理器

use crate::gameboy::ConsoleMode;
use crate::mmu::{EnableState, Mmu};

pub const SCREEN_WIDTH: usize = 160;
pub const SCREEN_HEIGHT: usize = 144;
pub const FRAMEBUFFER_RGBA_LEN: usize = SCREEN_WIDTH * SCREEN_HEIGHT * 4;

pub const DMG_PALETTE_RGBA: [[u8; 4]; 4] = [
    [155, 188, 15, 255], // Lightest
    [139, 172, 15, 255], // Light gray
    [48, 98, 48, 255],   // Dark gray
    [15, 56, 15, 255],   // Darkest
];

fn fill_rgba_buffer(buffer: &mut [u8], rgba: [u8; 4]) {
    for pixel in buffer.as_chunks_mut::<4>().0 {
        *pixel = rgba;
    }
}

/// 精靈大小
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SpriteSize {
    /// 8x8 像素
    Size8x8,
    /// 8x16 像素
    Size8x16,
}

#[derive(Debug, Clone, Copy)]
pub struct Sprite {
    pub y_pos: u8,      // Y 位置 (實際位置 = y_pos - 16)
    pub x_pos: u8,      // X 位置 (實際位置 = x_pos - 8)
    pub tile_index: u8, // 圖塊索引
    pub attributes: u8, // 屬性字節
}

impl Sprite {
    fn new(y_pos: u8, x_pos: u8, tile_index: u8, attributes: u8) -> Self {
        Sprite {
            y_pos,
            x_pos,
            tile_index,
            attributes,
        }
    }

    // 獲取精靈的實際 Y 位置
    fn actual_y(&self) -> i16 {
        self.y_pos as i16 - 16
    }
}

#[derive(Debug)]
pub struct Ppu {
    // LCD 控制寄存器
    pub lcdc: u8, // 0xFF40 - LCD 控制
    pub stat: u8, // 0xFF41 - LCD 狀態
    pub scy: u8,  // 0xFF42 - 背景滾動 Y
    pub scx: u8,  // 0xFF43 - 背景滾動 X
    pub ly: u8,   // 0xFF44 - 當前掃描線
    pub lyc: u8,  // 0xFF45 - LY 比較
    pub dma: u8,  // 0xFF46 - DMA 傳輸
    pub bgp: u8,  // 0xFF47 - 背景調色板
    pub obp0: u8, // 0xFF48 - 精靈調色板 0
    pub obp1: u8, // 0xFF49 - 精靈調色板 1
    pub wy: u8,   // 0xFF4A - 視窗 Y 位置
    pub wx: u8,   // 0xFF4B - 視窗 X 位置

    // 內部狀態
    pub mode: LcdMode, // 當前 LCD 模式
    pub dots: u16,     // 點計數器

    // OAM 搜索結果 - 當前掃描線的可見精靈 (最多 10 個)
    pub oam_sprites: Vec<(usize, Sprite)>, // (OAM索引, 精靈)

    // 畫面緩衝區 - 160x144 像素，RGBA8888（每像素 4 bytes）
    pub framebuffer: Vec<u8>,

    // 用於呈現的穩定幀緩衝（在進入 VBlank 時快照，RGBA8888）
    present_buffer: Vec<u8>,

    // 內部狀態追蹤 - 用於 STAT 中斷升緣觸發檢測
    pub prev_stat_irq: Option<()>,

    // 視窗內部行計數器 - 追蹤已渲染的視窗行數
    pub window_line_counter: u8,
    // 視窗是否在當前幀被觸發過
    pub window_triggered: bool,

    // 幀完成旗標：在進入 VBlank 時置位，供外部同步顯示
    frame_ready: bool,

    // 目前掃描線的長度（dot）。LCD 剛開啟的第一條線較短（452），之後恢復 456。
    line_length: u16,

    // mode 2 期間，PPU 目前正在讀取的 OAM row（位元組位移，OAM 每 row 8 bytes）。
    // 不在 mode 2 時為 None；OAM corruption bug 會用到。
    pub oam_row: Option<u16>,

    // CGB 色彩模式與調色盤 RAM (BCPS/BCPD, OCPS/OCPD, OPRI)
    pub console_mode: ConsoleMode,
    pub bg_palette_index: u8,
    pub bg_cram: [u8; 64],
    pub obj_palette_index: u8,
    pub obj_cram: [u8; 64],
    pub opri: u8,
    entered_hblank: bool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum LcdMode {
    HBlank = 0,        // 水平空白期
    VBlank = 1,        // 垂直空白期
    OamSearch = 2,     // OAM 搜索
    PixelTransfer = 3, // 像素傳輸
}

impl Default for Ppu {
    fn default() -> Self {
        Self::new()
    }
}

impl Ppu {
    pub fn new() -> Self {
        let mut framebuffer = vec![0; FRAMEBUFFER_RGBA_LEN];
        fill_rgba_buffer(&mut framebuffer, DMG_PALETTE_RGBA[0]);
        let present_buffer = framebuffer.clone();

        Ppu {
            lcdc: 0x91, // 預設值
            stat: 0x85, // 預設值
            scy: 0,
            scx: 0,
            ly: 0,
            lyc: 0,
            dma: 0,
            bgp: 0xE4,  // 預設背景調色板 (0xE4 是標準 DMG 啟動值)
            obp0: 0xFF, // 預設精靈調色板 0
            obp1: 0xFF, // 預設精靈調色板 1
            wy: 0,
            wx: 0,
            mode: LcdMode::OamSearch,
            dots: 0,
            oam_sprites: Vec::new(),
            framebuffer,
            present_buffer,
            prev_stat_irq: None,
            window_line_counter: 0,
            window_triggered: false,
            frame_ready: false,
            line_length: 456,
            oam_row: None,
            console_mode: ConsoleMode::Dmg,
            bg_palette_index: 0,
            bg_cram: [0xFF; 64],
            obj_palette_index: 0,
            obj_cram: [0xFF; 64],
            opri: 0,
            entered_hblank: false,
        }
    }

    pub fn set_console_mode(&mut self, mode: ConsoleMode) {
        self.console_mode = mode;
        self.bg_palette_index = 0;
        self.obj_palette_index = 0;
        self.bg_cram = [0xFF; 64];
        self.obj_cram = [0xFF; 64];
        self.opri = if matches!(mode, ConsoleMode::Cgb { dmg_compat: false }) {
            0
        } else {
            1
        };
    }

    pub fn take_entered_hblank(&mut self) -> bool {
        let entered = self.entered_hblank;
        self.entered_hblank = false;
        entered
    }

    // 讀取並清除幀完成旗標
    pub fn take_frame_ready(&mut self) -> bool {
        let ready = self.frame_ready;
        self.frame_ready = false;
        ready
    }

    pub fn get_present_framebuffer(&self) -> &[u8] {
        &self.present_buffer
    }

    fn cram_rgba(cram: &[u8; 64], palette: u8, color_idx: u8) -> [u8; 4] {
        let offset = usize::from(palette & 0x07) * 8 + usize::from(color_idx & 0x03) * 2;
        let rgb555 = u16::from_le_bytes([cram[offset], cram[offset + 1]]);
        let r5 = (rgb555 & 0x1F) as u8;
        let g5 = ((rgb555 >> 5) & 0x1F) as u8;
        let b5 = ((rgb555 >> 10) & 0x1F) as u8;
        [
            (r5 << 3) | (r5 >> 2),
            (g5 << 3) | (g5 >> 2),
            (b5 << 3) | (b5 >> 2),
            255,
        ]
    }

    fn read_cram_byte(&self, cram: &[u8; 64], index_reg: u8) -> u8 {
        if !self.console_mode.is_cgb() {
            return 0xFF;
        }
        if (self.lcdc & 0x80) != 0 && self.mode == LcdMode::PixelTransfer {
            return 0xFF;
        }
        cram[usize::from(index_reg & 0x3F)]
    }

    fn write_cram_byte(
        lcd_enabled_mode3: bool,
        cram: &mut [u8; 64],
        index_reg: &mut u8,
        value: u8,
    ) {
        let idx = usize::from(*index_reg & 0x3F);
        if !lcd_enabled_mode3 {
            cram[idx] = value;
        }
        if (*index_reg & 0x80) != 0 {
            *index_reg = (*index_reg & 0x80) | ((*index_reg + 1) & 0x3F);
        }
    }

    // 讀取 LCD 寄存器
    pub fn read_register(&self, addr: u16) -> u8 {
        match addr {
            0xFF40 => self.lcdc,
            0xFF41 => self.stat | (self.mode as u8),
            0xFF42 => self.scy,
            0xFF43 => self.scx,
            0xFF44 => self.ly,
            0xFF45 => self.lyc,
            0xFF46 => self.dma,
            0xFF47 => self.bgp,
            0xFF48 => self.obp0,
            0xFF49 => self.obp1,
            0xFF4A => self.wy,
            0xFF4B => self.wx,
            0xFF68 => {
                if self.console_mode.is_cgb() {
                    self.bg_palette_index | 0x40
                } else {
                    0xFF
                }
            }
            0xFF69 => self.read_cram_byte(&self.bg_cram, self.bg_palette_index),
            0xFF6A => {
                if self.console_mode.is_cgb() {
                    self.obj_palette_index | 0x40
                } else {
                    0xFF
                }
            }
            0xFF6B => self.read_cram_byte(&self.obj_cram, self.obj_palette_index),
            0xFF6C if self.console_mode.is_cgb() => 0xFE | (self.opri & 0x01),
            _ => 0xFF,
        }
    }

    // 寫入 LCD 寄存器
    pub fn write_register(&mut self, addr: u16, value: u8, interrupt_flags: &mut u8) {
        let lcd_enabled_mode3 = (self.lcdc & 0x80) != 0 && self.mode == LcdMode::PixelTransfer;
        match addr {
            0xFF40 => {
                let old_lcdc = self.lcdc;
                self.lcdc = value;
                match ((old_lcdc & 0x80) != 0, (value & 0x80) != 0) {
                    (true, false) => {
                        self.ly = 0;
                        self.dots = 0;
                        self.mode = LcdMode::HBlank;
                        self.stat = (self.stat & 0xFC) | (LcdMode::HBlank as u8);
                        let clear_rgba = if self.console_mode.is_cgb() {
                            [255, 255, 255, 255]
                        } else {
                            DMG_PALETTE_RGBA[0]
                        };
                        fill_rgba_buffer(&mut self.framebuffer, clear_rgba);
                        self.oam_row = None;
                        self.line_length = 456;
                        self.entered_hblank = false;
                    }
                    (false, true) => {
                        self.ly = 0;
                        self.dots = 0;
                        // 剛開啟 LCD 的第一條掃描線比正常短 4 個 dot
                        self.line_length = 452;
                        self.mode = LcdMode::OamSearch;
                        self.stat = (self.stat & 0xFC) | (LcdMode::OamSearch as u8);
                        self.oam_row = None;
                        self.entered_hblank = false;
                    }
                    _ => {}
                }
            }
            0xFF41 => {
                // 位 0-2 只讀，位 7 始終為 1
                self.stat = (self.stat & 0x07) | (value & 0x78) | 0x80;
                self.update_stat(interrupt_flags);
            }
            0xFF42 => self.scy = value,
            0xFF43 => self.scx = value,
            0xFF44 => {} // LY 是只讀的
            0xFF45 => {
                self.lyc = value;
                self.update_stat(interrupt_flags);
            }
            0xFF46 => self.dma = value,
            0xFF47 => self.bgp = value,
            0xFF48 => self.obp0 = value,
            0xFF49 => self.obp1 = value,
            0xFF4A => self.wy = value,
            0xFF4B => self.wx = value,
            0xFF68 => {
                if self.console_mode.is_cgb() {
                    self.bg_palette_index = value & 0xBF;
                }
            }
            0xFF69 => {
                if self.console_mode.is_cgb() {
                    Self::write_cram_byte(
                        lcd_enabled_mode3,
                        &mut self.bg_cram,
                        &mut self.bg_palette_index,
                        value,
                    );
                }
            }
            0xFF6A => {
                if self.console_mode.is_cgb() {
                    self.obj_palette_index = value & 0xBF;
                }
            }
            0xFF6B => {
                if self.console_mode.is_cgb() {
                    Self::write_cram_byte(
                        lcd_enabled_mode3,
                        &mut self.obj_cram,
                        &mut self.obj_palette_index,
                        value,
                    );
                }
            }
            0xFF6C if self.console_mode.is_cgb() => self.opri = value & 0x01,
            _ => {}
        }
    }

    fn update_stat(&mut self, interrupt_flags: &mut u8) {
        // 更新 LYC == LY 標誌 (Bit 2)
        if self.ly == self.lyc {
            self.stat |= 0x04;
        } else {
            self.stat &= !0x04;
        }

        // 檢查 STAT 中斷條件 - 使用 Option 代替 bool
        let mut irq: Option<()> = None;

        // LYC == LY 中斷 (Bit 6)
        if (self.stat & 0x40) != 0 && (self.stat & 0x04) != 0 {
            irq = Some(());
        }

        // Mode 中斷
        match self.mode {
            LcdMode::HBlank if (self.stat & 0x08) != 0 => irq = Some(()),
            LcdMode::VBlank if (self.stat & 0x10) != 0 => irq = Some(()),
            LcdMode::OamSearch if (self.stat & 0x20) != 0 => irq = Some(()),
            _ => {}
        }

        // 升緣觸發中斷 - 只在從無中斷變為有中斷時觸發
        if irq.is_some() && self.prev_stat_irq.is_none() {
            *interrupt_flags |= 0x02; // LCD STAT 中斷 (Bit 1)
        }
        self.prev_stat_irq = irq;
    }

    fn change_mode(&mut self, mode: LcdMode, interrupt_flags: &mut u8) {
        self.mode = mode;
        self.stat = (self.stat & 0xFC) | (mode as u8);

        if mode == LcdMode::OamSearch {
            self.oam_sprites.clear();
        } else if mode == LcdMode::HBlank {
            self.entered_hblank = true;
        }

        self.update_stat(interrupt_flags);
    }

    // 從 OAM 讀取精靈資料
    fn read_sprite_data(&self, mmu: &crate::mmu::Mmu, sprite_index: usize) -> (u8, u8, u8, u8) {
        let base_addr = 0xFE00 + (sprite_index * 4) as u16;
        let y_pos = mmu.read_byte_ppu(base_addr);
        let x_pos = mmu.read_byte_ppu(base_addr + 1);
        let tile_index = mmu.read_byte_ppu(base_addr + 2);
        let attributes = mmu.read_byte_ppu(base_addr + 3);

        (y_pos, x_pos, tile_index, attributes)
    }

    // 檢查精靈在當前掃描線上的可見性
    fn check_sprite_visibility(&mut self, mmu: &crate::mmu::Mmu, sprite_index: usize) {
        if self.oam_sprites.len() >= 10 {
            return; // 每條掃描線最多 10 個精靈
        }

        let (y_pos, x_pos, tile_index, attributes) = self.read_sprite_data(mmu, sprite_index);
        let sprite = Sprite::new(y_pos, x_pos, tile_index, attributes);

        let sprite_height = match self.get_sprite_size() {
            SpriteSize::Size8x8 => 8,
            SpriteSize::Size8x16 => 16,
        };
        let sprite_y = sprite.actual_y();

        // OAM 搜索只根據 Y 座標判斷，x_pos 不影響搜索
        // x_pos = 0 的精靈仍計入 10 個精靈限制
        if self.ly as i16 >= sprite_y && (self.ly as i16) < sprite_y + sprite_height as i16 {
            self.oam_sprites.push((sprite_index, sprite));
        }
    }

    // 在 OAM 搜索結束後對精靈進行排序
    fn sort_sprites(&mut self) {
        if self.console_mode.is_cgb() && (self.opri & 0x01) == 0 {
            // CGB 模式依 OAM 索引順序決定優先權
            self.oam_sprites.sort_by_key(|(oam_idx, _)| *oam_idx);
            return;
        }

        // DMG 優先級規則：
        // 1. X 座標較小的精靈優先（在前面）
        // 2. X 座標相同時，OAM 索引較小的優先
        self.oam_sprites.sort_by(|a, b| {
            let x_cmp = a.1.x_pos.cmp(&b.1.x_pos);
            if x_cmp == std::cmp::Ordering::Equal {
                a.0.cmp(&b.0) // OAM 索引
            } else {
                x_cmp
            }
        });
    }

    // 檢查 LCD 是否啟用
    fn lcd_state(&self) -> EnableState {
        if (self.lcdc & 0x80) != 0 {
            EnableState::Enabled
        } else {
            EnableState::Disabled
        }
    }

    // 獲取精靈大小
    pub fn get_sprite_size(&self) -> SpriteSize {
        match self.lcdc & 0x04 {
            0 => SpriteSize::Size8x8,
            _ => SpriteSize::Size8x16,
        }
    }

    // PPU 主時鐘滴答 - 每個 T-狀態調用一次
    pub fn tick(&mut self, mmu: &crate::mmu::Mmu, interrupt_flags: &mut u8) {
        if self.lcd_state() == EnableState::Disabled {
            self.oam_row = None;
            return;
        }

        self.dots = self.dots.wrapping_add(1);

        match self.mode {
            LcdMode::OamSearch => {
                // mode 2 每 4 個 T-cycle（1 M-cycle）讀取一個 OAM row（8 bytes），
                // 但第一 row（objects 0/1）不會被 OAM bug 影響，所以對外只回報 row 1..19。
                let shifted = self.dots as i32 - 1;
                self.oam_row = if shifted >= 0 {
                    let index = shifted / 4;
                    if index <= 18 {
                        Some(8 + 8 * index as u16)
                    } else {
                        None
                    }
                } else {
                    None
                };

                // 每 2 個點檢查一個精靈
                // dots 從 1 開始，所以 dots=1,2 檢查 sprite 0，dots=3,4 檢查 sprite 1，以此類推
                if self.dots.is_multiple_of(2) {
                    let sprite_index = (self.dots / 2 - 1) as usize;
                    if sprite_index < 40 {
                        self.check_sprite_visibility(mmu, sprite_index);
                    }
                }

                if self.dots >= 80 {
                    // OAM 搜索結束後排序精靈
                    self.sort_sprites();
                    self.change_mode(LcdMode::PixelTransfer, interrupt_flags);
                }
            }
            LcdMode::PixelTransfer => {
                self.oam_row = None;
                if self.dots >= 252 {
                    self.render_scanline(mmu);
                    self.change_mode(LcdMode::HBlank, interrupt_flags);
                }
            }
            LcdMode::HBlank => {
                self.oam_row = None;
                if self.dots >= self.line_length {
                    self.dots = 0;
                    self.ly += 1;
                    self.line_length = 456;
                    self.update_stat(interrupt_flags);

                    if self.ly >= 144 {
                        self.change_mode(LcdMode::VBlank, interrupt_flags);
                        *interrupt_flags |= 0x01; // VBlank 中斷
                        self.present_buffer.copy_from_slice(&self.framebuffer);
                        self.frame_ready = true;
                    } else {
                        self.change_mode(LcdMode::OamSearch, interrupt_flags);
                    }
                }
            }
            LcdMode::VBlank => {
                self.oam_row = None;
                if self.dots >= 456 {
                    self.dots = 0;
                    self.ly += 1;
                    self.update_stat(interrupt_flags);

                    if self.ly >= 154 {
                        self.ly = 0;
                        self.window_line_counter = 0;
                        self.window_triggered = false;
                        self.change_mode(LcdMode::OamSearch, interrupt_flags);
                    }
                }
            }
        }
    }

    fn sample_bg_tile_pixel(
        mmu: &Mmu,
        map_base: u16,
        tile_data_8000: bool,
        px_x: u8,
        px_y: u8,
        is_cgb: bool,
    ) -> (u8, u8, bool) {
        let tile_x = u16::from(px_x / 8);
        let tile_y = u16::from(px_y / 8);
        let tile_addr = map_base + (tile_y * 32) + tile_x;
        let tile_index = mmu.read_vram_bank(0, tile_addr);

        let (palette_num, tile_vram_bank, x_flip, y_flip, bg_priority) = if is_cgb {
            let attr = mmu.read_vram_bank(1, tile_addr);
            (
                attr & 0x07,
                (attr >> 3) & 0x01,
                (attr & 0x20) != 0,
                (attr & 0x40) != 0,
                (attr & 0x80) != 0,
            )
        } else {
            (0, 0, false, false, false)
        };

        let tile_data_addr = if tile_data_8000 {
            0x8000u16 + (u16::from(tile_index) * 16)
        } else {
            let signed_index = tile_index as i8 as i32;
            (0x9000i32 + (signed_index * 16)) as u16
        };

        let raw_line = px_y % 8;
        let tile_line = u16::from(if y_flip { 7 - raw_line } else { raw_line });
        let line_addr = tile_data_addr + (tile_line * 2);
        let low_byte = mmu.read_vram_bank(tile_vram_bank, line_addr);
        let high_byte = mmu.read_vram_bank(tile_vram_bank, line_addr + 1);

        let pixel_x = px_x % 8;
        let bit_index = if x_flip { pixel_x } else { 7 - pixel_x };
        let low_bit = (low_byte >> bit_index) & 0x01;
        let high_bit = (high_byte >> bit_index) & 0x01;
        let color_idx = (high_bit << 1) | low_bit;

        (color_idx, palette_num, bg_priority)
    }

    // 渲染當前掃描線 - 背景 + 視窗 + 精靈
    fn render_scanline(&mut self, mmu: &Mmu) {
        if self.ly >= 144 {
            return;
        }

        let ly = self.ly;
        let scx = self.scx;
        let scy = self.scy;
        let wy = self.wy;
        let wx = self.wx;
        let lcdc = self.lcdc;
        let bgp = self.bgp;
        let obp0 = self.obp0;
        let obp1 = self.obp1;
        let is_cgb = matches!(self.console_mode, ConsoleMode::Cgb { dmg_compat: false });

        let bg_enabled = (lcdc & 0x01) != 0;
        let sprite_enabled = (lcdc & 0x02) != 0;
        let window_enabled = (lcdc & 0x20) != 0;
        let sprite_size_16 = (lcdc & 0x04) != 0;

        // 更新視窗觸發鎖存器 (WY condition)
        // CGB 模式下 LCDC.0 改為 Master Priority，不再關閉背景與視窗
        if window_enabled && (is_cgb || bg_enabled) && ly >= wy {
            self.window_triggered = true;
        }

        // 檢查此掃描線是否渲染視窗：鎖存器已設定 且 視窗當前啟用
        let render_window = self.window_triggered && window_enabled && (is_cgb || bg_enabled);

        let bg_map_base: u16 = if (lcdc & 0x08) != 0 { 0x9C00 } else { 0x9800 };
        let win_map_base: u16 = if (lcdc & 0x40) != 0 { 0x9C00 } else { 0x9800 };
        let tile_data_8000 = (lcdc & 0x10) != 0;

        let window_line = self.window_line_counter;
        let base_offset = ly as usize * 160;
        let mut window_used_this_line = false;

        // 克隆精靈列表以避免借用衝突
        let sprites = self.oam_sprites.clone();

        for x in 0..160u8 {
            let mut bg_color_idx: u8 = 0;
            let mut bg_priority = false;
            let mut final_rgba = DMG_PALETTE_RGBA[0];
            let mut used_window = false;

            if is_cgb || bg_enabled {
                let (map_base, px_x, px_y, is_win) = if render_window && (x as i16 >= wx as i16 - 7)
                {
                    (
                        win_map_base,
                        (x as i16 - (wx as i16 - 7)) as u8,
                        window_line,
                        true,
                    )
                } else {
                    (
                        bg_map_base,
                        x.wrapping_add(scx),
                        ly.wrapping_add(scy),
                        false,
                    )
                };

                let (color_idx, palette_num, priority) =
                    Self::sample_bg_tile_pixel(mmu, map_base, tile_data_8000, px_x, px_y, is_cgb);
                bg_color_idx = color_idx;
                bg_priority = priority;
                used_window = is_win;

                final_rgba = if is_cgb {
                    Self::cram_rgba(&self.bg_cram, palette_num, color_idx)
                } else {
                    let shift = color_idx * 2;
                    DMG_PALETTE_RGBA[((bgp >> shift) & 0x03) as usize]
                };
            }

            if used_window {
                window_used_this_line = true;
            }

            // 精靈渲染
            if sprite_enabled {
                let sprite_height: i16 = if sprite_size_16 { 16 } else { 8 };

                for (_, sprite) in sprites.iter() {
                    let sprite_x = sprite.x_pos as i16 - 8;

                    // 檢查像素是否在精靈 X 範圍內
                    if (x as i16) < sprite_x || (x as i16) >= sprite_x + 8 {
                        continue;
                    }

                    // x_pos == 0 的精靈完全在螢幕外，不渲染
                    if sprite.x_pos == 0 {
                        continue;
                    }

                    // 計算精靈內部相對座標
                    let rel_x = (x as i16 - sprite_x) as u8;
                    let mut rel_y = (ly as i16 - (sprite.y_pos as i16 - 16)) as u8;

                    // 垂直翻轉
                    if (sprite.attributes & 0x40) != 0 {
                        rel_y = (sprite_height as u8) - 1 - rel_y;
                    }

                    // 確定圖塊索引 (8x16 模式下 bit 0 被忽略)
                    let tile_index = if sprite_size_16 {
                        if rel_y >= 8 {
                            sprite.tile_index | 0x01
                        } else {
                            sprite.tile_index & 0xFE
                        }
                    } else {
                        sprite.tile_index
                    };

                    // 獲取圖塊資料（精靈總是使用 0x8000 定址；CGB 可指定 VRAM bank 1）
                    let tile_bank = if is_cgb {
                        (sprite.attributes >> 3) & 0x01
                    } else {
                        0
                    };
                    let tile_line = (rel_y % 8) as u16;
                    let tile_addr = 0x8000u16 + (tile_index as u16 * 16) + (tile_line * 2);
                    let low_byte = mmu.read_vram_bank(tile_bank, tile_addr);
                    let high_byte = mmu.read_vram_bank(tile_bank, tile_addr + 1);

                    // 提取像素顏色 - 處理水平翻轉
                    let bit_index = if (sprite.attributes & 0x20) != 0 {
                        rel_x
                    } else {
                        7 - rel_x
                    };
                    let low_bit = (low_byte >> bit_index) & 0x01;
                    let high_bit = (high_byte >> bit_index) & 0x01;
                    let sprite_color_idx = (high_bit << 1) | low_bit;

                    // 跳過透明像素
                    if sprite_color_idx == 0 {
                        continue;
                    }

                    let sprite_behind_bg = (sprite.attributes & 0x80) != 0;
                    if is_cgb {
                        let bg_wins = bg_color_idx != 0
                            && (lcdc & 0x01) != 0
                            && (bg_priority || sprite_behind_bg);
                        if !bg_wins {
                            final_rgba = Self::cram_rgba(
                                &self.obj_cram,
                                sprite.attributes & 0x07,
                                sprite_color_idx,
                            );
                        }
                        break;
                    }

                    // DMG 優先級：BehindBg 且背景非透明時，背景優先
                    if sprite_behind_bg && bg_color_idx != 0 {
                        break;
                    }

                    // 應用精靈調色板
                    let palette = if (sprite.attributes & 0x10) != 0 {
                        obp1
                    } else {
                        obp0
                    };
                    let shift = sprite_color_idx * 2;
                    let shade = (palette >> shift) & 0x03;
                    final_rgba = DMG_PALETTE_RGBA[shade as usize];
                    break;
                }
            }

            let pixel_offset = (base_offset + x as usize) * 4;
            self.framebuffer[pixel_offset..pixel_offset + 4].copy_from_slice(&final_rgba);
        }

        if window_used_this_line {
            self.window_line_counter += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{DMG_PALETTE_RGBA, FRAMEBUFFER_RGBA_LEN, Ppu};
    use crate::gameboy::ConsoleMode;
    use crate::mmu::Mmu;

    #[test]
    fn new_ppu_initializes_rgba_buffers_with_lightest_dmg_shade() {
        let ppu = Ppu::new();
        let present = ppu.get_present_framebuffer();

        assert_eq!(present.len(), FRAMEBUFFER_RGBA_LEN);
        assert!(
            present
                .as_chunks::<4>()
                .0
                .iter()
                .all(|&px| px == DMG_PALETTE_RGBA[0])
        );
    }

    #[test]
    fn disabling_lcd_clears_framebuffer_to_lightest_dmg_rgba() {
        let mut ppu = Ppu::new();
        let mut if_reg = 0;
        ppu.framebuffer.fill(0);

        ppu.write_register(0xFF40, 0x00, &mut if_reg);

        assert!(
            ppu.framebuffer
                .as_chunks::<4>()
                .0
                .iter()
                .all(|&px| px == DMG_PALETTE_RGBA[0])
        );
    }

    #[test]
    fn render_scanline_maps_dmg_palette_shades_to_rgba8888() {
        let mut ppu = Ppu::new();
        let mut mmu = Mmu::new();
        // BGP = 0xE4 (index 0->0, 1->1, 2->2, 3->3)
        ppu.bgp = 0xE4;
        ppu.ly = 0;
        // Tile 0 row 0: pixels 0..7 -> indices [3, 2, 1, 0, 0, 0, 0, 0]
        // bit0 (low)  = 0b1010_0000 = 0xA0
        // bit1 (high) = 0b1100_0000 = 0xC0
        mmu.write_byte(0x8000, 0xA0);
        mmu.write_byte(0x8001, 0xC0);

        ppu.render_scanline(&mmu);

        assert_eq!(&ppu.framebuffer[0..4], &DMG_PALETTE_RGBA[3]);
        assert_eq!(&ppu.framebuffer[4..8], &DMG_PALETTE_RGBA[2]);
        assert_eq!(&ppu.framebuffer[8..12], &DMG_PALETTE_RGBA[1]);
        assert_eq!(&ppu.framebuffer[12..16], &DMG_PALETTE_RGBA[0]);
    }

    #[test]
    fn cgb_bg_palette_ram_auto_increments_and_renders_rgb555_with_vram_bank1_attrs() {
        let mut ppu = Ppu::new();
        let mut mmu = Mmu::new();
        let mut if_reg = 0;
        let mode = ConsoleMode::Cgb { dmg_compat: false };
        ppu.set_console_mode(mode);
        mmu.set_console_mode(mode);

        // 設定 BG Palette 2 Color 3 為純藍 RGB555 (0x7C00 -> lo=0x00, hi=0x7C)
        ppu.write_register(0xFF68, 0x80 | (2 * 8 + 3 * 2), &mut if_reg);
        ppu.write_register(0xFF69, 0x00, &mut if_reg);
        ppu.write_register(0xFF69, 0x7C, &mut if_reg);
        assert_eq!(ppu.read_register(0xFF68), 0x80 | 0x40 | (2 * 8 + 3 * 2 + 2));

        // VRAM bank 1 Tilemap (0x9800): palette=2, tile_bank=1, x_flip=1 (0x02 | 0x08 | 0x20 = 0x2A)
        mmu.write_byte(0xFF4F, 0x01);
        mmu.write_byte(0x9800, 0x2A);
        // VRAM bank 1 Tile 0 row 0 最右像素 (x_flip 後變成 x=0) 設為 color index 3
        mmu.write_byte(0x8000, 0x01);
        mmu.write_byte(0x8001, 0x01);

        ppu.ly = 0;
        ppu.lcdc = 0x90; // LCDC.0 = 0 在 CGB 模式下仍應正常繪製背景
        ppu.render_scanline(&mmu);

        assert_eq!(&ppu.framebuffer[0..4], &[0, 0, 255, 255]);
    }

    #[test]
    fn cgb_sprite_priority_uses_oam_order_and_master_priority() {
        let mut ppu = Ppu::new();
        let mut mmu = Mmu::new();
        let mut if_reg = 0;
        let mode = ConsoleMode::Cgb { dmg_compat: false };
        ppu.set_console_mode(mode);
        mmu.set_console_mode(mode);

        // OBJ Palette 0 Color 1 = 純紅 (0x001F), OBJ Palette 1 Color 1 = 純綠 (0x03E0)
        ppu.write_register(0xFF6A, 0x82, &mut if_reg);
        ppu.write_register(0xFF6B, 0x1F, &mut if_reg);
        ppu.write_register(0xFF6B, 0x00, &mut if_reg);
        ppu.write_register(0xFF6A, 0x8A, &mut if_reg);
        ppu.write_register(0xFF6B, 0xE0, &mut if_reg);
        ppu.write_register(0xFF6B, 0x03, &mut if_reg);

        // BG Palette 0 Color 1 = 純藍 (0x7C00)
        ppu.write_register(0xFF68, 0x82, &mut if_reg);
        ppu.write_register(0xFF69, 0x00, &mut if_reg);
        ppu.write_register(0xFF69, 0x7C, &mut if_reg);

        // BG tile 0 pixel 0 = color 1
        mmu.write_byte(0x8000, 0x80);
        // Sprite tile 1 pixel 0 = color 1
        mmu.write_byte(0x8010, 0x80);

        // OAM #0 在 X=10 (x_pos=18, 較大) 用 Palette 0；OAM #1 在 X=8 (x_pos=16, 較小) 用 Palette 1
        // CGB 應由 OAM #0 贏過 OAM #1（不看 X 座標）
        mmu.write_byte(0xFE00, 16);
        mmu.write_byte(0xFE01, 18);
        mmu.write_byte(0xFE02, 1);
        mmu.write_byte(0xFE03, 0x00);

        mmu.write_byte(0xFE04, 16);
        mmu.write_byte(0xFE05, 16);
        mmu.write_byte(0xFE06, 1);
        mmu.write_byte(0xFE07, 0x01);

        ppu.oam_sprites = vec![
            (0, super::Sprite::new(16, 18, 1, 0x00)),
            (1, super::Sprite::new(16, 16, 1, 0x01)),
        ];
        ppu.sort_sprites();
        assert_eq!(ppu.oam_sprites[0].0, 0);

        // 測試 LCDC.0 = 0 (Master Priority off) 時，即使 OAM #0 BehindBg=1 仍壓在 BG 上
        ppu.oam_sprites = vec![(0, super::Sprite::new(16, 8, 1, 0x80))];
        ppu.ly = 0;
        ppu.lcdc = 0x92; // LCD on, BG 8000, OBJ on, LCDC.0 = 0
        ppu.render_scanline(&mmu);
        assert_eq!(&ppu.framebuffer[0..4], &[255, 0, 0, 255]);

        // 開啟 LCDC.0 = 1 後，BehindBg=1 且 BG 非透明時 BG 勝出（藍色）
        ppu.lcdc = 0x93;
        ppu.render_scanline(&mmu);
        assert_eq!(&ppu.framebuffer[0..4], &[0, 0, 255, 255]);
    }
}

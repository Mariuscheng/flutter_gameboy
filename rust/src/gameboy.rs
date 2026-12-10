// Game Boy 模擬器主結構

use crate::apu::Apu;
use crate::cpu::{Cpu, CpuState, InterruptMasterState, OPCODES, Opcode};
use crate::joypad::Joypad;
use crate::mmu::{IoHandler, Mmu, SpeedMode};
use crate::ppu::Ppu;
use crate::timer::Timer;

/// 這條指令會做幾次資料匯流排存取（不含程式計數器與堆疊）。
///
/// 讀-改-寫指令（INC/DEC (HL)、CB 的移位/旋轉/RES/SET (HL)）會先讀再寫，
/// 其餘記憶體指令只有一次存取。硬體上單一存取在最後一個 cycle，
/// 讀-改-寫則是倒數第二個 cycle 讀、最後一個 cycle 寫。
fn bus_accesses(opcode: &Opcode) -> u32 {
    let has_memory_operand = opcode
        .operands
        .iter()
        .any(|operand| operand.immediate == Some(false));
    if !has_memory_operand {
        return 0;
    }

    let is_read_modify_write = matches!(
        opcode.mnemonic.as_str(),
        "INC"
            | "DEC"
            | "RLC"
            | "RRC"
            | "RL"
            | "RR"
            | "SLA"
            | "SRA"
            | "SRL"
            | "SWAP"
            | "RES"
            | "SET"
    );

    if is_read_modify_write { 2 } else { 1 }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OamBusEvent {
    Read(u16),
    Write(u16),
}

#[cfg(debug_assertions)]
fn log_ff00_read(value: u8, select: u8, action_keys: u8, direction_keys: u8) {
    let _ = (value, select, action_keys, direction_keys);
}

#[cfg(not(debug_assertions))]
fn log_ff00_read(_value: u8, _select: u8, _action_keys: u8, _direction_keys: u8) {}

#[cfg(debug_assertions)]
fn log_ff00_write(value: u8, result: u8, select: u8, action_keys: u8, direction_keys: u8) {
    let _ = (value, result, select, action_keys, direction_keys);
}

#[cfg(not(debug_assertions))]
fn log_ff00_write(_value: u8, _result: u8, _select: u8, _action_keys: u8, _direction_keys: u8) {}

#[cfg(debug_assertions)]
pub(crate) fn log_joypad_interrupt_service(pc: u16, ie: u8, iff: u8) {
    let _ = (pc, ie, iff);
}

#[cfg(not(debug_assertions))]
pub(crate) fn log_joypad_interrupt_service(_pc: u16, _ie: u8, _iff: u8) {}

// Custom error types for better error handling (Rust 1.93.0 improvements)
#[derive(Debug)]
#[allow(dead_code)]
pub enum GameBoyError {
    RomLoad {
        path: String,
        source: Box<dyn std::error::Error>,
    },
    Timing(String),
    Interrupt(String),
    Io(std::io::Error),
}

impl std::fmt::Display for GameBoyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            GameBoyError::RomLoad { path, source } => {
                write!(f, "Failed to load ROM '{}': {}", path, source)
            }
            GameBoyError::Timing(msg) => write!(f, "Timing error: {}", msg),
            GameBoyError::Interrupt(msg) => write!(f, "Interrupt error: {}", msg),
            GameBoyError::Io(err) => write!(f, "I/O error: {}", err),
        }
    }
}

impl std::error::Error for GameBoyError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            GameBoyError::RomLoad { source, .. } => Some(source.as_ref()),
            GameBoyError::Io(err) => Some(err),
            _ => None,
        }
    }
}

impl From<std::io::Error> for GameBoyError {
    fn from(err: std::io::Error) -> Self {
        GameBoyError::Io(err)
    }
}

struct GameBoyIoWrapper {
    ppu: *mut Ppu,
    apu: *mut Apu,
    timer: *mut Timer,
    joypad: *mut Joypad,
}

impl GameBoyIoWrapper {
    fn new(ppu: *mut Ppu, apu: *mut Apu, timer: *mut Timer, joypad: *mut Joypad) -> Self {
        GameBoyIoWrapper {
            ppu,
            apu,
            timer,
            joypad,
        }
    }
}

/// 只有當子系統指標已接上時才執行 `f`，把「可為空」的判斷集中在這裡。
unsafe fn write_if_present<T, F: FnOnce(&mut T)>(pointer: *mut T, f: F) {
    // SAFETY: 呼叫端保證 `pointer` 要嘛是 null、要嘛指向仍存活的 `T`。
    if let Some(target) = unsafe { pointer.as_mut() } {
        f(target);
    }
}

impl IoHandler for GameBoyIoWrapper {
    fn read_io(&self, address: u16) -> u8 {
        // 子系統以 `Option` 表示「是否已接上」，避免每個分支重複 `is_null` 判斷。
        // 0xFF0F (IF) 與 0xFFFF (IE) 由 MMU 直接作為單一事實來源管理，不經由 IoHandler。
        unsafe {
            match address {
                0xFF00 => self.joypad.as_ref().map_or(0xFF, |joypad| {
                    let value = joypad.read_register();
                    log_ff00_read(
                        value,
                        joypad.select,
                        joypad.action_keys,
                        joypad.direction_keys,
                    );
                    value
                }),
                0xFF04..=0xFF07 => self
                    .timer
                    .as_ref()
                    .map_or(0, |timer| timer.read_register(address)),
                0xFF10..=0xFF3F => self
                    .apu
                    .as_ref()
                    .map_or(0, |apu| apu.read_register(address)),
                0xFF40..=0xFF4B | 0xFF68..=0xFF6C => self
                    .ppu
                    .as_ref()
                    .map_or(0, |ppu| ppu.read_register(address)),
                _ => 0,
            }
        }
    }

    fn write_io(&mut self, address: u16, value: u8, interrupt_flags: &mut u8) {
        unsafe {
            match address {
                0xFF00 => write_if_present(self.joypad, |joypad| {
                    joypad.write_register(value, interrupt_flags);
                    log_ff00_write(
                        value,
                        joypad.read_register(),
                        joypad.select,
                        joypad.action_keys,
                        joypad.direction_keys,
                    );
                }),
                0xFF04..=0xFF07 => write_if_present(self.timer, |timer| {
                    timer.write_register(address, value, interrupt_flags);
                }),
                0xFF10..=0xFF3F => write_if_present(self.apu, |apu| {
                    apu.write_register(address, value);
                }),
                0xFF40..=0xFF4B | 0xFF68..=0xFF6C => write_if_present(self.ppu, |ppu| {
                    ppu.write_register(address, value, interrupt_flags);
                }),
                _ => {}
            }
        }
    }
}

/// 模擬器硬體執行模式（DMG / CGB）。
///
/// 於 ROM 載入邊界依 header `0x0143` 解析一次，避免在核心各處散落無關聯的 `bool` 旗標。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ConsoleMode {
    #[default]
    Dmg,
    Cgb {
        dmg_compat: bool,
    },
}

impl ConsoleMode {
    /// 依 ROM header `0x0143`（CGB flag）解析目標執行模式。
    ///
    /// `enable_cgb_for_dual_mode` 為 `false` 時，支援雙模式的 `0x80` ROM
    /// 仍以 DMG 模式執行（在 CGB 記憶體與色彩管線完成前避免誤切換）。
    pub fn from_cgb_flag(cgb_flag: u8, enable_cgb_for_dual_mode: bool) -> Self {
        match cgb_flag {
            0xC0 => Self::Cgb { dmg_compat: false },
            0x80 if enable_cgb_for_dual_mode => Self::Cgb { dmg_compat: false },
            _ => Self::Dmg,
        }
    }

    pub fn is_cgb(self) -> bool {
        matches!(self, Self::Cgb { .. })
    }

    pub fn is_dmg_quirks_enabled(self) -> bool {
        matches!(self, Self::Dmg)
    }
}

#[derive(Debug)]
pub struct GameBoy {
    pub console_mode: ConsoleMode,
    pub cpu: Cpu,
    pub mmu: Mmu,
    pub ppu: Ppu,
    pub apu: Apu,
    pub timer: Timer,
    pub joypad: Joypad,
    pub cycles: u64,
    double_speed_half_tick: bool,
}

impl GameBoy {
    pub fn new() -> Box<Self> {
        let mut gb = Box::new(GameBoy {
            console_mode: ConsoleMode::Dmg,
            cpu: Cpu::new(),
            mmu: Mmu::new(),
            ppu: Ppu::new(),
            apu: Apu::new(),
            timer: Timer::new(),
            joypad: Joypad::new(),
            cycles: 0,
            double_speed_half_tick: false,
        });

        // 設置 I/O 處理器
        let ppu_ptr = std::ptr::addr_of_mut!(gb.ppu);
        let apu_ptr = std::ptr::addr_of_mut!(gb.apu);
        let timer_ptr = std::ptr::addr_of_mut!(gb.timer);
        let joypad_ptr = std::ptr::addr_of_mut!(gb.joypad);

        let io_wrapper = GameBoyIoWrapper::new(ppu_ptr, apu_ptr, timer_ptr, joypad_ptr);
        gb.mmu.set_io_handler(Box::new(io_wrapper));

        // 讓 MMU 能依 PPU mode 套用 VRAM/OAM CPU 存取限制
        gb.mmu.set_ppu(ppu_ptr);

        // 設置初始硬體狀態 (模擬啟動後狀態)
        gb.mmu.write_byte(0xFFFF, 0x00); // 關閉所有中斷
        gb.mmu.write_byte(0xFF40, 0x91); // 啟用 LCD, 背景, 圖塊集 0
        gb.mmu.write_byte(0xFF41, 0x85); // STAT
        gb.mmu.write_byte(0xFF44, 0x00); // LY

        gb
    }

    /// 套用指定硬體模式至各子系統（開機暫存器與 DMG 專屬怪癖開關）。
    pub fn apply_console_mode(&mut self, mode: ConsoleMode) {
        self.console_mode = mode;
        self.double_speed_half_tick = false;
        self.cpu.reset_for_mode(mode);
        self.mmu.set_console_mode(mode);
        self.ppu.set_console_mode(mode);
        self.apu.set_dmg_wave_quirks(mode.is_dmg_quirks_enabled());
    }

    // 載入 ROM（App 端預設對 0x80 雙模式 ROM 啟用 CGB 彩色模式）
    pub fn load_rom(&mut self, path: &str) -> Result<(), GameBoyError> {
        let bytes = std::fs::read(path).map_err(|source| GameBoyError::RomLoad {
            path: path.to_string(),
            source: Box::new(source),
        })?;

        self.load_rom_from_bytes_with_label(bytes, path, true)
    }

    pub fn load_rom_from_bytes(&mut self, bytes: Vec<u8>) -> Result<(), GameBoyError> {
        self.load_rom_from_bytes_with_label(bytes, "Memory Buffer", true)
    }

    pub fn load_rom_from_bytes_with_cgb_preference(
        &mut self,
        bytes: Vec<u8>,
        enable_cgb_for_dual_mode: bool,
    ) -> Result<(), GameBoyError> {
        self.load_rom_from_bytes_with_label(bytes, "Memory Buffer", enable_cgb_for_dual_mode)
    }

    fn load_rom_from_bytes_with_label(
        &mut self,
        bytes: Vec<u8>,
        label: &str,
        enable_cgb_for_dual_mode: bool,
    ) -> Result<(), GameBoyError> {
        self.mmu
            .load_rom_from_bytes(bytes)
            .map_err(|source| GameBoyError::RomLoad {
                path: label.to_string(),
                source,
            })?;

        let cgb_flag = self.mmu.rom.get(0x143).copied().unwrap_or(0);
        let mode = ConsoleMode::from_cgb_flag(cgb_flag, enable_cgb_for_dual_mode);
        self.apply_console_mode(mode);
        Ok(())
    }

    pub fn set_serial_backend(&mut self, backend: Box<dyn crate::serial::SerialBackend>) {
        self.mmu.set_serial_backend(backend);
    }

    pub fn disconnect_serial(&mut self) {
        self.mmu
            .set_serial_backend(Box::new(crate::serial::DisconnectedSerial {}));
    }

    pub fn is_serial_connected(&self) -> bool {
        self.mmu.is_serial_connected()
    }

    pub fn step_frame(&mut self) {
        self.run_frame();
    }

    pub fn run_instructions(&mut self, instructions_count: u32) {
        for _ in 0..instructions_count {
            let instruction_cycles = self.step_cpu_with_timing();
            self.cycles = self.cycles.saturating_add(instruction_cycles as u64);
        }
    }

    // 執行到一幀完成（進入 VBlank）為止，確保畫面呈現穩定
    pub fn run_frame(&mut self) {
        const BASE_CYCLES_PER_FRAME: u32 = 70_224;
        const MAX_BASE_FRAME_CYCLES: u32 = BASE_CYCLES_PER_FRAME * 2;

        // 清掉上一幀可能殘留的 ready
        let _ = self.ppu.take_frame_ready();

        let mut base_frame_cycles: u32 = 0;

        // 以「進入 VBlank 的升緣」作為幀完成訊號：不會被指令邊界漏掉。
        // 雙倍速下 CPU T-cycle 為 PPU 的兩倍，預算以 4.194 MHz 基準週期計算避免提早截斷幀。
        loop {
            let speed_div = match self.mmu.speed_mode {
                SpeedMode::Normal => 1,
                SpeedMode::Double => 2,
            };
            let cycles = self.step_cpu_with_timing();
            self.cycles = self.cycles.saturating_add(u64::from(cycles));
            base_frame_cycles = base_frame_cycles.saturating_add(cycles / speed_div);

            if self.ppu.take_frame_ready() {
                break;
            }

            let lcd_disabled = (self.ppu.lcdc & 0x80) == 0;
            if (lcd_disabled && base_frame_cycles >= BASE_CYCLES_PER_FRAME)
                || base_frame_cycles >= MAX_BASE_FRAME_CYCLES
            {
                break;
            }
        }
    }

    pub fn get_present_framebuffer(&self) -> &[u8] {
        self.ppu.get_present_framebuffer()
    }

    fn consume_external_interrupts(&mut self) {
        if self.joypad.take_interrupt() {
            let merged_if = self.mmu.read_byte(0xFF0F) | 0x10 | 0xE0;
            self.write_if(merged_if);
        }
    }

    // 執行一個 CPU 指令，並在執行期間同步更新 Timer 和 PPU
    fn step_cpu_with_timing(&mut self) -> u32 {
        // 1. 將按鍵等外部觸發的中斷標記匯入 MMU
        self.consume_external_interrupts();

        // 2. 16-bit INC/DEC 會在 IDU 內部把暫存器值直接放到位址匯流排；
        //    若值落在 OAM 範圍且 PPU 正在 mode 2，DMG 硬體會觸發 OAM corruption bug。
        if self.console_mode.is_dmg_quirks_enabled()
            && let Some(value) = self.peek_inc_dec_rr()
            && (0xFE00..=0xFEFF).contains(&value)
        {
            let mut if_reg = self.mmu.read_byte(0xFF0F);
            let delay = 4u32;
            self.tick_components(delay, &mut if_reg);
            self.write_if(if_reg);

            if let Some(row) = self.ppu.oam_row {
                self.mmu.oam_write_corruption(row);
            }

            let cycles = self.cpu.step(&mut self.mmu);
            let mut if_reg = self.mmu.read_byte(0xFF0F);
            self.tick_components(cycles.saturating_sub(delay), &mut if_reg);
            self.write_if(if_reg);
            return cycles;
        }

        // 3. POP/PUSH/LD A,(HL±) 在指令內部有多個 OAM 匯流排事件，
        //    依硬體 cycle 逐一觸發（read/write corruption）。
        let oam_events = if self.console_mode.is_dmg_quirks_enabled() {
            self.oam_events_for_next_instruction()
        } else {
            Vec::new()
        };
        if !oam_events.is_empty() {
            let mut if_reg = self.mmu.read_byte(0xFF0F);
            let mut consumed = 0u32;
            for (offset, event) in &oam_events {
                let target = (*offset).min(16);
                if target > consumed {
                    self.tick_components(target - consumed, &mut if_reg);
                    consumed = target;
                    self.write_if(if_reg);
                }

                if let Some(row) = self.ppu.oam_row {
                    match *event {
                        OamBusEvent::Read(address) if (0xFE00..=0xFEFF).contains(&address) => {
                            self.mmu.oam_read_corruption(row);
                        }
                        OamBusEvent::Write(address) if (0xFE00..=0xFEFF).contains(&address) => {
                            self.mmu.oam_write_corruption(row);
                        }
                        _ => {}
                    }
                }
            }

            let cycles = self.cpu.step(&mut self.mmu);
            let mut if_reg = self.mmu.read_byte(0xFF0F);
            self.tick_components(cycles.saturating_sub(consumed), &mut if_reg);
            self.write_if(if_reg);
            return cycles;
        }

        // 3. 先看這一條指令會在匯流排上做幾次資料存取。
        //    CPU 是一個指令執行完才一次讀寫，所以要在執行前先把週期補到
        //    存取發生的位置，讀寫才會落在硬體正確的 cycle 上。
        let Some((instruction_cycles, bus_accesses)) = self.instruction_bus_profile() else {
            // 沒有資料存取（或中斷/ halted）：維持原本「執行完整條指令後再一次補週期」。
            let cycles = self.cpu.step(&mut self.mmu);
            let mut if_reg = self.mmu.read_byte(0xFF0F);
            self.tick_components(cycles, &mut if_reg);
            self.write_if(if_reg);
            return cycles;
        };

        let mut if_reg = self.mmu.read_byte(0xFF0F);
        let mut consumed_cycles = 0;

        // 單一讀寫：存取在最後一個 cycle（最後一個 T-cycle），先補 cycles-1。
        // 讀-改-寫：讀在倒數第二個 cycle、寫在最後一個 cycle；兩者相差一個
        // M-cycle (4 T-cycles)，所以先補 cycles-5，讀完再隔 4 個 T-cycle 才寫入。
        let (pre_ticks, gap_ticks) = if bus_accesses == 2 {
            (instruction_cycles.saturating_sub(5), 4)
        } else {
            (instruction_cycles.saturating_sub(1), 1)
        };
        if pre_ticks > 0 {
            self.tick_components(pre_ticks, &mut if_reg);
            consumed_cycles += pre_ticks;
            // 讓 cpu.step() 看到補完週期後的中斷狀態
            self.write_if(if_reg);
        }

        if bus_accesses == 2 {
            self.mmu.capture_writes = true;
        }
        let cycles = self.cpu.step(&mut self.mmu);
        if bus_accesses == 2 {
            self.mmu.capture_writes = false;
        }

        let mut if_reg = self.mmu.read_byte(0xFF0F);

        if bus_accesses == 2 {
            if consumed_cycles < cycles {
                // 讀完之後、寫入之前隔一個 M-cycle：寫入落在最後一個 cycle
                let gap = gap_ticks.min(cycles - consumed_cycles);
                self.tick_components(gap, &mut if_reg);
                consumed_cycles += gap;
            }

            let writes = std::mem::take(&mut self.mmu.captured_writes);
            for (address, value) in writes {
                self.mmu.write_byte(address, value);
            }
        }

        let remaining = cycles.saturating_sub(consumed_cycles);
        self.tick_components(remaining, &mut if_reg);
        self.write_if(if_reg);

        cycles
    }

    // 補週期：Timer 跟隨 CPU 時脈；PPU / APU 在 CGB 雙倍速下維持 4.194 MHz 原速（每 2 CPU T-cycle 推進一次）
    fn tick_components(&mut self, cycles: u32, if_reg: &mut u8) {
        for _cycle in 0..cycles {
            self.timer.tick(if_reg);

            let tick_base_rate = match self.mmu.speed_mode {
                SpeedMode::Normal => true,
                SpeedMode::Double => {
                    self.double_speed_half_tick = !self.double_speed_half_tick;
                    !self.double_speed_half_tick
                }
            };

            if tick_base_rate {
                self.mmu.tick_serial(if_reg);
                self.ppu.tick(&self.mmu, if_reg);
                if self.ppu.take_entered_hblank() && self.cpu.state != CpuState::Halted {
                    self.mmu.step_hblank_dma();
                }
                self.apu.tick();
            }
        }
    }

    fn write_if(&mut self, if_reg: u8) {
        self.mmu.write_byte(0xFF0F, if_reg);
        self.mmu.if_reg = if_reg;
    }

    /// 下一條指令若是 16-bit INC/DEC（BC/DE/HL/SP），回傳操作前的暫存器值。
    fn peek_inc_dec_rr(&self) -> Option<u16> {
        if self.cpu.state == CpuState::Halted {
            return None;
        }
        if self.cpu.ime == InterruptMasterState::Enabled
            && (self.mmu.ie & self.mmu.if_reg & 0x1F) != 0
        {
            return None;
        }

        let opcode = self.mmu.read_byte_ppu(self.cpu.pc);
        match opcode {
            0x03 | 0x0B => Some(self.cpu.get_bc()),
            0x13 | 0x1B => Some(self.cpu.get_de()),
            0x23 | 0x2B => Some(self.cpu.get_hl()),
            0x33 | 0x3B => Some(self.cpu.sp),
            _ => None,
        }
    }

    /// POP/PUSH/LD A,(HL±) 這一類指令內部會產生多個 OAM 匯流排事件。
    /// 回傳 (T-cycle 偏移, 事件) 的清單，供呼叫端在正確時點觸發 corruption。
    fn oam_events_for_next_instruction(&self) -> Vec<(u32, OamBusEvent)> {
        if self.cpu.state == CpuState::Halted {
            return Vec::new();
        }
        if self.cpu.ime == InterruptMasterState::Enabled
            && (self.mmu.ie & self.mmu.if_reg & 0x1F) != 0
        {
            return Vec::new();
        }

        let mut events = Vec::new();
        let opcode = self.mmu.read_byte_ppu(self.cpu.pc);
        match opcode {
            // POP rr：M2/M3 各讀一次，讀取的位址也在 $FE00-$FEFF 時觸發
            // read corruption（POP 的兩次 SP 增量即表現在這兩個位址上）。
            0xC1 | 0xD1 | 0xE1 | 0xF1 => {
                let sp = self.cpu.sp;
                events.push((4, OamBusEvent::Read(sp)));
                events.push((8, OamBusEvent::Read(sp.wrapping_add(1))));
            }
            // PUSH rr：SP 的兩次遞減在 M2/M3/M4 三個 cycle 都會把值放上
            // 位址匯流排，各觸發一次 write corruption。觸發條件看的是遞減前
            // 的 SP（$FE00 仍會觸發，即使實際寫入位址已是 $FDFF）。
            0xC5 | 0xD5 | 0xE5 | 0xF5 => {
                let sp = self.cpu.sp;
                events.push((4, OamBusEvent::Write(sp)));
                events.push((8, OamBusEvent::Write(sp)));
                events.push((12, OamBusEvent::Write(sp)));
            }
            // LD A,(HL+) / LD A,(HL-)：M2 讀取時 HL 增量驅動位址匯流排
            0x2A | 0x3A => {
                let hl = self.cpu.get_hl();
                events.push((4, OamBusEvent::Read(hl)));
            }
            _ => {}
        }
        events
    }

    /// 回傳 (指令總 cycle 數, 資料匯流排存取次數)。
    ///
    /// 只處理「會在最後兩個 cycle 存取記憶體」的指令；中斷分派、HALT 與
    /// push/pop/call/ret 等堆疊指令不在這裡處理（堆疊存取不列入 mem_timing）。
    fn instruction_bus_profile(&self) -> Option<(u32, u32)> {
        if self.cpu.state == CpuState::Halted {
            return None;
        }
        if self.cpu.ime == InterruptMasterState::Enabled
            && (self.mmu.ie & self.mmu.if_reg & 0x1F) != 0
        {
            // 這一條會變成中斷分派，不要預先補週期
            return None;
        }

        let pc = self.cpu.pc;
        let first = self.mmu.read_byte_ppu(pc);
        let opcode = if first == 0xCB {
            let second = self.mmu.read_byte_ppu(pc.wrapping_add(1));
            OPCODES.cbprefixed[second as usize].as_ref()?
        } else {
            OPCODES.unprefixed[first as usize].as_ref()?
        };

        let accesses = bus_accesses(opcode);
        if accesses == 0 {
            return None;
        }

        let cycles = u32::from(*opcode.cycles.first()?);
        Some((cycles, accesses))
    }

    // 獲取當前畫面緩衝區
    #[allow(dead_code)]
    pub fn get_framebuffer(&self) -> &[u8] {
        self.ppu.get_present_framebuffer()
    }
}

#[cfg(test)]
mod tests {
    use super::GameBoy;
    use crate::cpu::{CpuState, InterruptMasterState};
    use crate::joypad::JoypadKey;

    #[test]
    fn joypad_interrupt_is_forwarded_into_mmu_if_register() {
        let mut gameboy = GameBoy::new();

        gameboy.mmu.write_byte(0xFF00, 0x20);
        assert!(gameboy.joypad.set_key(JoypadKey::Right, true));

        gameboy.consume_external_interrupts();

        assert_eq!(gameboy.mmu.read_byte(0xFF0F) & 0x10, 0x10);
        assert!(!gameboy.joypad.take_interrupt());
    }

    #[test]
    fn cpu_reads_selected_ff00_row_from_mmu() {
        let mut gameboy = GameBoy::new();

        gameboy.mmu.write_byte(0xFF00, 0x20);
        gameboy.joypad.set_key(JoypadKey::Right, true);

        assert_eq!(gameboy.mmu.read_byte(0xFF00) & 0x0F, 0x0E);

        gameboy.mmu.write_byte(0xFF00, 0x10);
        gameboy.joypad.set_key(JoypadKey::Start, true);

        assert_eq!(gameboy.mmu.read_byte(0xFF00) & 0x0F, 0x07);
    }

    #[test]
    fn joypad_interrupt_wakes_halted_cpu() {
        let mut gameboy = GameBoy::new();

        gameboy.cpu.state = CpuState::Halted;
        gameboy.cpu.ime = InterruptMasterState::Enabled;
        gameboy.mmu.write_byte(0xFFFF, 0x10);
        gameboy.mmu.write_byte(0xFF00, 0x20);
        gameboy.joypad.set_key(JoypadKey::Right, true);

        let cycles = gameboy.step_cpu_with_timing();

        assert_eq!(cycles, 20);
        assert_eq!(gameboy.cpu.state, CpuState::Running);
        assert_eq!(gameboy.cpu.pc, 0x60);
    }

    #[test]
    fn load_rom_returns_error_when_file_missing() {
        let mut gameboy = GameBoy::new();
        let result = gameboy.load_rom("definitely_nonexistent_rom_path_12345.gb");
        assert!(matches!(result, Err(super::GameBoyError::RomLoad { .. })));
    }

    #[test]
    fn run_frame_terminates_when_lcd_is_disabled() {
        let mut gameboy = GameBoy::new();
        let mut rom = vec![0x00u8; 0x8000];
        // 0x0100: JR -2（無限迴圈，方便測試關螢幕時是否會在單幀預算結束後返回）
        rom[0x0100] = 0x18;
        rom[0x0101] = 0xFE;
        gameboy.load_rom_from_bytes(rom).unwrap();
        gameboy.mmu.write_byte(0xFF40, 0x00); // 關閉 LCD

        gameboy.run_frame();

        assert!(gameboy.cycles >= 70_224);
        assert!(gameboy.cycles < 70_300);
    }

    #[test]
    fn run_frame_advances_cycles_when_lcd_is_enabled() {
        let mut gameboy = GameBoy::new();
        let mut rom = vec![0x00u8; 0x8000];
        // 0x0100: JR -2
        rom[0x0100] = 0x18;
        rom[0x0101] = 0xFE;
        gameboy.load_rom_from_bytes(rom).unwrap();

        gameboy.run_frame();
        let first_frame_cycles = gameboy.cycles;
        // 初始 LY=0，進入 VBlank (LY=144) 約需 144 * 456 = 65,664 T-cycles
        assert!(first_frame_cycles >= 65_664);

        gameboy.run_frame();
        let second_frame_delta = gameboy.cycles - first_frame_cycles;
        // 後續每幀 154 * 456 = 70,224 T-cycles
        assert!((70_224..=70_248).contains(&second_frame_delta));
    }

    #[test]
    fn console_mode_parses_cgb_flag_and_sets_post_boot_registers() {
        assert_eq!(
            super::ConsoleMode::from_cgb_flag(0x00, true),
            super::ConsoleMode::Dmg
        );
        assert_eq!(
            super::ConsoleMode::from_cgb_flag(0x80, false),
            super::ConsoleMode::Dmg
        );
        assert_eq!(
            super::ConsoleMode::from_cgb_flag(0x80, true),
            super::ConsoleMode::Cgb { dmg_compat: false }
        );
        assert_eq!(
            super::ConsoleMode::from_cgb_flag(0xC0, false),
            super::ConsoleMode::Cgb { dmg_compat: false }
        );

        let mut gameboy = GameBoy::new();
        let mut rom = vec![0x00u8; 0x8000];
        rom[0x0143] = 0xC0;
        gameboy.load_rom_from_bytes(rom).unwrap();

        assert_eq!(
            gameboy.console_mode,
            super::ConsoleMode::Cgb { dmg_compat: false }
        );
        assert!(gameboy.console_mode.is_cgb());
        assert!(!gameboy.console_mode.is_dmg_quirks_enabled());
        assert_eq!(gameboy.cpu.a(), 0x11);
    }

    #[test]
    fn cgb_mode_skips_dmg_oam_corruption_on_inc_hl() {
        let setup_oam_test = |cgb_flag: u8| {
            let mut gameboy = GameBoy::new();
            let mut rom = vec![0x00u8; 0x8000];
            rom[0x0143] = cgb_flag;
            rom[0x0100] = 0x23; // INC HL
            gameboy.load_rom_from_bytes(rom).unwrap();

            gameboy.cpu.set_hl(0xFE00);
            gameboy.ppu.dots = 4;
            gameboy.mmu.oam[0x08..0x18].copy_from_slice(&[
                0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, // row 0x08
                0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0xFF, 0x12, 0x34, // row 0x10
            ]);

            gameboy.step_cpu_with_timing();
            gameboy.mmu.oam[0x10..0x18].to_vec()
        };

        let dmg_row = setup_oam_test(0x00);
        let cgb_row = setup_oam_test(0xC0);

        assert_ne!(
            dmg_row,
            vec![0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0xFF, 0x12, 0x34]
        );
        assert_eq!(
            cgb_row,
            vec![0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0xFF, 0x12, 0x34]
        );
    }

    #[test]
    fn cgb_key1_stop_switches_double_speed_and_keeps_ppu_at_base_rate() {
        let mut gameboy = GameBoy::new();
        let mut rom = vec![0x00u8; 0x8000];
        rom[0x0143] = 0xC0;
        // 0x0100: STOP 0x00 (0x10 0x00), 0x0102: NOP (0x00)
        rom[0x0100] = 0x10;
        rom[0x0101] = 0x00;
        rom[0x0102] = 0x00;
        gameboy.load_rom_from_bytes(rom).unwrap();

        assert_eq!(gameboy.mmu.read_byte(0xFF4D), 0x7E);
        gameboy.mmu.write_byte(0xFF4D, 0x01);
        assert_eq!(gameboy.mmu.read_byte(0xFF4D), 0x7F);

        // STOP 切換到雙倍速並清除 bit 0
        gameboy.step_cpu_with_timing();
        assert_eq!(gameboy.mmu.speed_mode, super::SpeedMode::Double);
        assert_eq!(gameboy.mmu.read_byte(0xFF4D), 0xFE);

        // 雙倍速下執行 1 個 NOP (4 CPU T-cycles)：Timer (DIV) 前進 4，PPU dots 只前進 2
        let div_before = gameboy.timer.div;
        let dots_before = gameboy.ppu.dots;
        gameboy.step_cpu_with_timing();

        assert_eq!(gameboy.timer.div.wrapping_sub(div_before), 4);
        assert_eq!(gameboy.ppu.dots.wrapping_sub(dots_before), 2);
    }

    #[test]
    fn dual_mode_rom_defaults_to_cgb_and_respects_explicit_dmg_preference() {
        let mut rom = vec![0x00u8; 0x8000];
        rom[0x0143] = 0x80;

        let mut app_gb = GameBoy::new();
        app_gb.load_rom_from_bytes(rom.clone()).unwrap();
        assert_eq!(
            app_gb.console_mode,
            super::ConsoleMode::Cgb { dmg_compat: false }
        );
        assert_eq!(app_gb.cpu.a(), 0x11);

        let mut dmg_gb = GameBoy::new();
        dmg_gb
            .load_rom_from_bytes_with_cgb_preference(rom, false)
            .unwrap();
        assert_eq!(dmg_gb.console_mode, super::ConsoleMode::Dmg);
        assert_eq!(dmg_gb.cpu.a(), 0x01);
    }

    #[test]
    fn dual_gameboy_instances_exchange_serial_bytes_over_local_link() {
        use crate::serial::{LocalDualLink, NORMAL_SERIAL_TRANSFER_CYCLES};

        let mut master_gb = GameBoy::new();
        let mut slave_gb = GameBoy::new();
        let (master_link, slave_link) = LocalDualLink::pair();
        master_gb.set_serial_backend(Box::new(master_link));
        slave_gb.set_serial_backend(Box::new(slave_link));

        let mut master_rom = vec![0x00u8; 0x8000];
        // 0x0100: LD A, 0x42; LDH (0x01), A; LD A, 0x81; LDH (0x02), A; JR -2
        master_rom[0x0100..0x010C]
            .copy_from_slice(&[0x3E, 0x42, 0xE0, 0x01, 0x3E, 0x81, 0xE0, 0x02, 0x18, 0xFE, 0, 0]);

        let mut slave_rom = vec![0x00u8; 0x8000];
        // 0x0100: LD A, 0x99; LDH (0x01), A; LD A, 0x80; LDH (0x02), A; JR -2
        slave_rom[0x0100..0x010C]
            .copy_from_slice(&[0x3E, 0x99, 0xE0, 0x01, 0x3E, 0x80, 0xE0, 0x02, 0x18, 0xFE, 0, 0]);

        master_gb.load_rom_from_bytes(master_rom).unwrap();
        slave_gb.load_rom_from_bytes(slave_rom).unwrap();

        // Slave 先執行幾條指令進入 SC=0x80 待機，接著兩台推進完整 4,096 T-cycles
        slave_gb.run_instructions(10);
        master_gb.run_instructions(4);
        assert_eq!(master_gb.mmu.read_byte(0xFF02) & 0x80, 0x80);

        while master_gb.cycles < u64::from(NORMAL_SERIAL_TRANSFER_CYCLES) + 200 {
            master_gb.run_instructions(1);
            slave_gb.run_instructions(1);
        }

        assert_eq!(master_gb.mmu.read_byte(0xFF02) & 0x80, 0x00);
        assert_eq!(slave_gb.mmu.read_byte(0xFF02) & 0x80, 0x00);
        assert_eq!(master_gb.mmu.read_byte(0xFF01), 0x99);
        assert_eq!(slave_gb.mmu.read_byte(0xFF01), 0x42);
        assert_eq!(master_gb.mmu.read_byte(0xFF0F) & 0x08, 0x08);
        assert_eq!(slave_gb.mmu.read_byte(0xFF0F) & 0x08, 0x08);
    }
}

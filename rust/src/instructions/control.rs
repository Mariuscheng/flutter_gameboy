//! 控制指令的處理模組
//!
//! 包含 NOP, STOP, HALT, DI, EI 等控制指令

use crate::cpu::Cpu;
use crate::mmu::Mmu;

/// 處理 NOP 指令
pub fn handle_nop(_cpu: &mut Cpu, _opcode: &crate::cpu::Opcode) {
    // 無操作
}

/// 處理 STOP 指令
pub fn handle_stop(cpu: &mut Cpu, mmu: &mut Mmu, _opcode: &crate::cpu::Opcode) {
    // STOP 指令 - 讀取 n8 操作數（硬體上通常為 0x00）
    let _operand = cpu.fetch_byte(mmu);
    // CGB 在 KEY1 (0xFF4D) bit 0 為 1 時，STOP 會執行 1x <-> 2x 速度切換而非永久停機
    let _switched = mmu.try_speed_switch();
}

/// 處理 DI 指令 (停用中斷)
pub fn handle_di(cpu: &mut Cpu, _mmu: &mut Mmu, _opcode: &crate::cpu::Opcode) {
    cpu.ime = crate::cpu::InterruptMasterState::Disabled;
}

/// 處理 SCF 指造 (設定進位旗標)
pub fn handle_scf(cpu: &mut Cpu, _mmu: &mut Mmu, _opcode: &crate::cpu::Opcode) {
    cpu.flags.c = crate::cpu::FlagState::Set;
    cpu.flags.n = crate::cpu::FlagState::Clear;
    cpu.flags.h = crate::cpu::FlagState::Clear;
}

//! A Game Boy Advance BIOS of our own, for the tests, as the console's can't
//! be in the repository. It sets the stacks up and starts the cartridge, and
//! calls the game's interrupt handler. Its other calls do nothing, so games
//! don't get far with it, but every ROM here runs the same both ways.

const CODE: [u32; 27] = [
    0xEA00000E, // 00 reset: b 0x40
    0xE1B0F00E, // 04 undefined instruction: movs pc, lr
    0xE1B0F00E, // 08 swi: movs pc, lr
    0xE25EF004, // 0c prefetch abort: subs pc, lr, #4
    0xE25EF004, // 10 data abort: subs pc, lr, #4
    0xE1A00000, // 14 nop
    0xEA000000, // 18 interrupt: b 0x20
    0xE25EF004, // 1c fast interrupt: subs pc, lr, #4
    0xE92D500F, // 20 stmfd sp!, {r0-r3, r12, lr}
    0xE3A00301, // 24 mov r0, #0x04000000
    0xE28FE000, // 28 add lr, pc, #0
    0xE510F004, // 2c ldr pc, [r0, #-4]
    0xE8BD500F, // 30 ldmfd sp!, {r0-r3, r12, lr}
    0xE25EF004, // 34 subs pc, lr, #4
    0xE1A00000, // 38 nop
    0xE1A00000, // 3c nop
    0xE3A00403, // 40 mov r0, #0x03000000
    0xE2800C7F, // 44 add r0, r0, #0x7f00
    0xE321F0D3, // 48 msr cpsr_c, #0xd3 (supervisor)
    0xE280D0E0, // 4c add sp, r0, #0xe0
    0xE321F0D2, // 50 msr cpsr_c, #0xd2 (interrupt)
    0xE280D0A0, // 54 add sp, r0, #0xa0
    0xE321F01F, // 58 msr cpsr_c, #0x1f (system)
    0xE1A0D000, // 5c mov sp, r0
    0xE3A0E302, // 60 mov lr, #0x08000000
    0xE3A00000, // 64 mov r0, #0
    0xE12FFF1E, // 68 bx lr
];

pub fn gba() -> Vec<u8> {
    let mut bios: Vec<u8> = CODE.iter().flat_map(|w| w.to_le_bytes()).collect();
    bios.resize(0x4000, 0);
    bios
}

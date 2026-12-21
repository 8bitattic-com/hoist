//! The peripheral interface: DMA between RDRAM and the cartridge, and the
//! cart's timing registers.
//!
//! A transfer moves its bytes at once, and reports done (busy, then the
//! interrupt) after the time the cart's domain 1 timing gives it.

pub struct Pi {
    pub dram_addr: u32,
    pub cart_addr: u32,
    /// `PI_BSD_DOM1_LAT` and on: latency, pulse width, page size, release,
    /// for domains 1 and 2.
    pub bsd: [u32; 8],
    /// The clock the transfer in progress ends at.
    pub busy_until: Option<u64>,
    pub error: bool,
    /// What `PI_WR_LEN` reads back.
    pub len_read: u32,
}

impl Pi {
    pub fn new(header: u32) -> Pi {
        let mut bsd = [0u32; 8];
        // The boot leaves domain 1 at the header's timing.
        bsd[0] = header & 0xFF;
        bsd[1] = header >> 8 & 0xFF;
        bsd[2] = header >> 16 & 0x0F;
        bsd[3] = header >> 20 & 0x03;
        Pi {
            dram_addr: 0,
            cart_addr: 0,
            bsd,
            busy_until: None,
            error: false,
            len_read: 0x7F,
        }
    }

    pub fn status(&self, clock: u64) -> u32 {
        let busy = self.busy_until.is_some_and(|t| t > clock) as u32;
        busy | (self.error as u32) << 2
    }

    /// CPU cycles moving `len` bytes takes, by domain 1's timing: each
    /// page costs the latency, and each 16-bit word a pulse and a release,
    /// in RCP cycles (two thirds of the CPU's).
    pub fn cycles(&self, len: u32) -> u64 {
        let lat = self.bsd[0] as u64 + 1;
        let pwd = self.bsd[1] as u64 + 1;
        let page = 1u64 << (self.bsd[2] + 2);
        let rls = self.bsd[3] as u64 + 1;
        let len = len as u64;
        let pages = len.div_ceil(page);
        let rcp = pages * lat + len.div_ceil(2) * (pwd + rls);
        rcp * 3 / 2
    }
}

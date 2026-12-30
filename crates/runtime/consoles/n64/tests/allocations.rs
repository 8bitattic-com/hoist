//! Drawing allocates nothing, as jobs must not (see `hoist_core::jobs`).
//!
//! In a process of its own, so that no other test has made what drawing would
//! make the first time.

use hoist_n64::rdp::{Dp, command_words};
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};

struct Counting;

static ALLOCATIONS: AtomicUsize = AtomicUsize::new(0);

// SAFETY: `System` does the work.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, at: *mut u8, layout: Layout) {
        unsafe { System.dealloc(at, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

const SYNC: u64 = 0x29 << 56;

/// Give the RDP `commands` from RDRAM.
fn draw(dp: &mut Dp, rdram: &mut [u8], commands: &[u64]) {
    const LIST: usize = 0x10_0000;
    for (to, word) in rdram[LIST..].chunks_mut(8).zip(commands) {
        to.copy_from_slice(&word.to_be_bytes());
    }
    dp.write(0x00, LIST as u32, rdram, &[]);
    dp.write(0x04, (LIST + commands.len() * 8) as u32, rdram, &[]);
}

/// A list that draws rectangles in each cycle type, with every blender and depth
/// switch off and on, and `triangles` of every kind too, which are taller.
fn list(triangles: bool) -> Vec<u64> {
    let area = 32 << 46 | 32 << 34;
    let mut list = vec![
        0x2D << 56 | 64 << 14 | 64 << 2,
        // The picture and the texture, both of 16 bits, and the depths.
        0x3F << 56 | 2 << 51 | 63 << 32,
        0x3D << 56 | 2 << 51 | 63 << 32 | 0x2_0000,
        0x3E << 56 | 0x4_0000,
        0x35 << 56 | 2 << 51 | 4 << 41,
        0x34 << 56 | 15 << 14 | 15 << 2,
        0x30 << 56 | 255 << 14,
    ];
    for modes in (0..4).flat_map(|cycle| [cycle << 52, cycle << 52 | 0x0008_00F0_FFFF_FFFF]) {
        list.extend([0x2F << 56 | modes, 0x36 << 56 | area]);
        list.extend([0x24 << 56 | area, 1 << 58 | 1 << 42]);
        for id in 0x08..=0x0F {
            let mut words = [0; 22];
            if triangles {
                let edges = [id << 56 | 1 << 55 | 192 << 32 | 192 << 16, 0, 0, 32 << 48];
                words[..4].copy_from_slice(&edges);
            }
            list.extend(&words[..command_words(id as u32) as usize]);
        }
    }
    list.push(SYNC);
    list
}

/// On one thread, which does what a job does and none of what `Dp::flush` does
/// before it starts any.
#[test]
fn drawing_allocates_nothing() {
    let mut rdram = vec![0x55; 0x80_0000];
    let mut dp = Dp::default();
    // The queue grows as it takes the first list, before drawing.
    draw(&mut dp, &mut rdram, &list(false));
    let triangles = list(true);
    let drawn = rdram[..0x2000].to_vec();
    let before = ALLOCATIONS.load(Ordering::Relaxed);
    draw(&mut dp, &mut rdram, &triangles);
    let made = ALLOCATIONS.load(Ordering::Relaxed) - before;
    assert_eq!(made, 0);
    assert!(rdram[..0x2000] != drawn, "the triangles drew");
}

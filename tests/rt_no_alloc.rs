//! Verifies that the code run inside the audio callbacks never touches the heap.
//! A counting global allocator is installed for this test binary only.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use cpal::{InputCallbackInfo, InputStreamTimestamp, OutputCallbackInfo, OutputStreamTimestamp, StreamInstant};
use rscope::audio::AudioStats;
use rscope::audio::callback::{InputProcessor, OutputProcessor};

struct Counting;
static ALLOCS: AtomicUsize = AtomicUsize::new(0);
thread_local! {
    // Only the thread that runs the audio path is measured (tests run in parallel).
    static ARMED: Cell<bool> = const { Cell::new(false) };
}

fn armed() -> bool {
    ARMED.try_with(|a| a.get()).unwrap_or(false)
}

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        if armed() {
            ALLOCS.fetch_add(1, Ordering::Relaxed);
        }
        unsafe { System.alloc(l) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        if armed() {
            ALLOCS.fetch_add(1, Ordering::Relaxed);
        }
        unsafe { System.dealloc(p, l) }
    }
    unsafe fn realloc(&self, p: *mut u8, l: Layout, n: usize) -> *mut u8 {
        if armed() {
            ALLOCS.fetch_add(1, Ordering::Relaxed);
        }
        unsafe { System.realloc(p, l, n) }
    }
}

#[global_allocator]
static GLOBAL: Counting = Counting;

#[test]
fn callbacks_do_not_allocate() {
    let stats = Arc::new(AudioStats::default());
    let (scope_tx, mut scope_rx) = rtrb::RingBuffer::<f32>::new(4096 * 4);
    let (pt_tx, pt_rx) = rtrb::RingBuffer::<f32>::new(4096 * 2);
    let mut input = InputProcessor::new(scope_tx, Some(pt_tx), 4, 2, &[1, 3], stats.clone());
    let mut output = OutputProcessor::new(pt_rx, 2, 256, stats.clone());

    let in_i16: Vec<i16> = (0..256 * 4).map(|i| (i * 37 % 65_536 - 32_768) as i16).collect();
    let in_f32: Vec<f32> = (0..256 * 4).map(|i| (i as f32 * 0.01).sin()).collect();
    let mut out_f32 = vec![0.0f32; 256 * 2];
    let mut out_i16 = vec![0i16; 256 * 2];
    let in_info = InputCallbackInfo::new(InputStreamTimestamp {
        callback: StreamInstant::from_nanos(2_000_000),
        capture: StreamInstant::from_nanos(1_000_000),
    });
    let out_info = OutputCallbackInfo::new(OutputStreamTimestamp {
        callback: StreamInstant::from_nanos(1_000_000),
        playback: StreamInstant::from_nanos(3_000_000),
    });
    let mut drain = vec![0.0f32; 4096 * 4];

    ARMED.with(|a| a.set(true));
    for round in 0..200 {
        input.note_timestamp(&in_info);
        if round % 2 == 0 {
            input.process(&in_i16);
        } else {
            input.process(&in_f32);
        }
        // Includes the paths for priming, normal playback, underrun and drift trimming.
        if round % 3 != 0 {
            output.process(&mut out_f32, &out_info);
        } else {
            output.process(&mut out_i16, &out_info);
        }
        // The render thread side (also allocation free).
        let n = scope_rx.slots();
        if let Ok(chunk) = scope_rx.read_chunk(n) {
            let (a, b) = chunk.as_slices();
            drain[..a.len()].copy_from_slice(a);
            drain[a.len()..a.len() + b.len()].copy_from_slice(b);
            chunk.commit_all();
        }
    }
    ARMED.with(|a| a.set(false));

    assert_eq!(ALLOCS.load(Ordering::SeqCst), 0, "heap used inside the audio path");
    assert!(stats.callbacks.load(Ordering::Relaxed) == 200);
    // Channel map: output 1 <- input 2, output 2 <- input 4.
    assert!(out_f32.iter().any(|v| *v != 0.0));
}

#[test]
fn ring_overflow_is_counted_not_blocking() {
    let stats = Arc::new(AudioStats::default());
    let (scope_tx, _rx) = rtrb::RingBuffer::<f32>::new(1000);
    let mut input = InputProcessor::new(scope_tx, None, 2, 0, &[], stats.clone());
    let block = vec![0.5f32; 512];
    for _ in 0..10 {
        input.process(&block);
    }
    assert!(stats.overruns.load(Ordering::Relaxed) >= 8);
}

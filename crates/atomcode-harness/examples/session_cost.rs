//! cargo run -p atomcode-harness --example session_cost
//! Single-thread microbenchmarks. Compare runs with the same profile. Allocation
//! counts include reallocations and bytes requested, not resident or peak memory.
use atomcode_harness::{
    events::{AssistantChunk, Chunk},
    plugins::loop_policy::settled_span,
    session::{commit, retention, SessionEvent, SessionLog},
};
use atomcode_plexus::{App, ConfigTree, PluginRegistry};
use std::alloc::{GlobalAlloc, Layout, System};
use std::hint::black_box;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::time::Instant;

struct Counting;
#[global_allocator]
static ALLOCATOR: Counting = Counting;
static CALLS: AtomicUsize = AtomicUsize::new(0);
static BYTES: AtomicUsize = AtomicUsize::new(0);

// SAFETY: only allocation-free counters are touched before forwarding every
// pointer and layout unchanged to the process allocator.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        CALLS.fetch_add(1, Relaxed);
        BYTES.fetch_add(layout.size(), Relaxed);
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        CALLS.fetch_add(1, Relaxed);
        BYTES.fetch_add(size, Relaxed);
        unsafe { System.realloc(ptr, layout, size) }
    }
}

fn measure(turns: usize, name: &str, mut run: impl FnMut()) {
    run();
    let mut samples = [(0, 0, 0); 7];
    for sample in &mut samples {
        let calls = CALLS.load(Relaxed);
        let bytes = BYTES.load(Relaxed);
        let start = Instant::now();
        run();
        *sample = (
            start.elapsed().as_nanos(),
            CALLS.load(Relaxed) - calls,
            BYTES.load(Relaxed) - bytes,
        );
    }
    samples.sort_unstable();
    let (ns, calls, bytes) = samples[samples.len() / 2];
    println!("{turns},{name},{ns},{calls},{bytes}");
}

fn main() {
    let app = App::new(PluginRegistry::new(), ConfigTree::default());
    let ctx = app.context();
    println!("turns,operation,median_ns,allocations,requested_bytes");
    for turns in [100, 1000, 10000] {
        let log = SessionLog::new("bench");
        for _ in 0..turns {
            let turn = log.next_turn();
            log.append(SessionEvent::TurnStart { turn });
            log.append(SessionEvent::UserMessage {
                turn,
                text: "u".repeat(128),
                images: vec![],
            });
            log.append(SessionEvent::AssistantMessage {
                turn,
                round: 1,
                text: "a".repeat(1024),
                reasoning: String::new(),
                tool_calls: vec![],
                reasoning_blocks: vec![],
                meta: None,
            });
        }
        measure(turns, "settled_span", || {
            let span = settled_span(&log, 2).unwrap();
            assert_eq!(span.prompts.len(), turns - 2);
            black_box(span);
        });
        measure(turns, "projection", || {
            assert_eq!(black_box(log.derive_messages()).len(), turns * 2);
        });
        // History part of request preparation, excluding tools, prompts and network.
        measure(turns, "request_history", || {
            let messages = log.derive_messages();
            log.read_events(|events| retention::validate_request(events, &messages))
                .unwrap();
            black_box(messages);
        });
        // No persistence or UI listeners. Measure consecutive batches within one open round.
        let turn = log.next_turn();
        log.append(SessionEvent::TurnStart { turn });
        measure(turns, "stream_256", || {
            for _ in 0..256 {
                commit(
                    &ctx,
                    &log,
                    SessionEvent::AssistantChunk {
                        turn,
                        round: 1,
                        delta: "abcd".into(),
                        reasoning: false,
                    },
                );
                ctx.emit::<AssistantChunk>(&Chunk {
                    text: "abcd".into(),
                    reasoning: false,
                });
            }
        });
    }
}

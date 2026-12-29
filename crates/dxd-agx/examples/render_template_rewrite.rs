#![cfg(target_os = "macos")]
// M2 method-1 demo: dxdirect AUTHORS its own triangle geometry and renders
// it on the G18G GPU through the captured setup template.
//
// The capture (refs/tri_m6.cap) is the template: 44 setup calls + 26
// resource regions + TRAP0. dxdirect rewrites ONLY the semantically-known
// vertex payload (three clip-space xy pairs at OutputHeap +0x800) and
// replays the rest verbatim through RenderSession. The 8x8 BGRA8 output
// view (view #05 at +0x200) is read back live and printed.
//
// Presets:
//   fullscreen  [-1,-1  3,-1  -1,3]   (the captured triangle; all 64 px red)
//   centered    [-0.5,-0.5  0.5,-0.5  0,0.5]  (small triangle; center red)
//   corner      [-1,-1  0,-1  -1,0]   (lower-left; center cleared)
//
// Run: cargo run -p dxd-agx --release --example render_template_rewrite -- \
//        --preset centered
//      cargo run -p dxd-agx --release --example render_template_rewrite -- \
//        --tri -0.25,-0.25 0.25,-0.25 0,0.25
use dxd_agx::render_session::RenderSession;
use dxd_agx::render_template::RenderTemplate;
use std::time::{Duration, Instant};

const OUTPUT_HEAP_VA: u64 = 0x104d30000;
const OUTPUT_VIEW_OFFSET: usize = 0x200;
const CENTER_PIXEL_OFFSET: usize = 0x290;

fn preset(name: &str) -> Option<[[f32; 2]; 3]> {
    match name {
        "fullscreen" => Some([[-1.0, -1.0], [3.0, -1.0], [-1.0, 3.0]]),
        "centered" => Some([[-0.5, -0.5], [0.5, -0.5], [0.0, 0.5]]),
        "corner" => Some([[-1.0, -1.0], [0.0, -1.0], [-1.0, 0.0]]),
        _ => None,
    }
}

fn parse_tri(args: &[String]) -> Option<[[f32; 2]; 3]> {
    let mut verts = [[0f32; 2]; 3];
    for (i, slot) in verts.iter_mut().enumerate() {
        let text = args.get(i + 1)?;
        let (x, y) = text.split_once(',')?;
        slot[0] = x.parse().ok()?;
        slot[1] = y.parse().ok()?;
    }
    Some(verts)
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let capture = args
        .iter()
        .position(|a| a == "--capture")
        .and_then(|i| args.get(i + 1))
        .map(String::as_str)
        .unwrap_or(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../backends/agx/refs/tri_m6.cap"
        ));

    let verts = args
        .iter()
        .position(|a| a == "--preset")
        .and_then(|i| args.get(i + 1))
        .and_then(|name| preset(name))
        .or_else(|| parse_tri(&args))
        .unwrap_or_else(|| {
            eprintln!("usage: render_template_rewrite [--preset fullscreen|centered|corner] [--tri x0,y0 x1,y1 x2,y2] [--capture PATH]");
            std::process::exit(2);
        });

    let raw = std::fs::read(capture).expect("read capture");
    let mut template = RenderTemplate::from_capture(&raw).expect("template");
    template.set_heap_vertices(verts).expect("rewrite vertices");

    println!("template: {} ({} bytes)", capture, raw.len());
    println!(
        "authored triangle: ({}, {}) ({}, {}) ({}, {}) clip-space",
        verts[0][0], verts[0][1], verts[1][0], verts[1][1], verts[2][0], verts[2][1]
    );

    let t0 = Instant::now();
    let mut session = RenderSession::open().expect("open AGX");
    session
        .execute_events(&template.events_without_expected())
        .expect("execute rewritten template");
    // No EXPECTED event: wait a conservative fixed window for the async
    // render (the captured triangle renders in ~2 ms).
    std::thread::sleep(Duration::from_millis(100));
    let elapsed = t0.elapsed();

    let bytes = session
        .read_region(OUTPUT_HEAP_VA, OUTPUT_VIEW_OFFSET, 8 * 8 * 4)
        .expect("read output view");
    let center = session
        .read_region(OUTPUT_HEAP_VA, CENTER_PIXEL_OFFSET, 4)
        .expect("read center pixel");

    println!("\n8x8 BGRA8 output view (row 0 = top):");
    for row in 0..8 {
        let line: Vec<String> = (0..8)
            .map(|col| {
                let o = 4 * (row * 8 + col);
                format!(
                    "{:02x}{:02x}{:02x}{:02x}",
                    bytes[o],
                    bytes[o + 1],
                    bytes[o + 2],
                    bytes[o + 3]
                )
            })
            .collect();
        println!("  {}", line.join(" "));
    }
    let red = bytes
        .chunks(4)
        .filter(|p| *p == [0x00, 0x00, 0xff, 0xff])
        .count();
    println!(
        "\ncenter pixel: {:02x} {:02x} {:02x} {:02x}; red pixels: {red}/64; total {:.1} ms",
        center[0],
        center[1],
        center[2],
        center[3],
        elapsed.as_secs_f64() * 1e3
    );
    if red == 0 {
        eprintln!("FAIL: no red pixels rendered");
        std::process::exit(1);
    }
}

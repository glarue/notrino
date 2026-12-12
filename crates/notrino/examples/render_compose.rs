//! Renders the compose card offscreen (no screen access needed) for the renderer comparison.
//! `SLINT_BACKEND=winit-femtovg cargo run --example render_compose -- femtovg`
//! `SLINT_BACKEND=winit-skia cargo run --features skia --example render_compose -- skia`
//! Writes `target/shots/compose-{empty,multiline,chip}-<renderer>.png` (card only, native pixels).
use std::cell::Cell;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use image::{imageops, RgbaImage};
use notrino::PanelWindow;
use slint::ComponentHandle;

const MULTI: &str = "Pick up the dry cleaning on Thursday\nBook the dentist for next week\nEmail Sam about the Q4 budget review and the follow up with the team";

fn main() {
    let renderer = std::env::args().nth(1).unwrap_or_else(|| "femtovg".into());
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let out = root.join("../../target/shots");
    std::fs::create_dir_all(&out).unwrap();
    let ui = PanelWindow::new().unwrap();
    ui.window().set_position(slint::PhysicalPosition::new(-10_000, -10_000));
    ui.show().unwrap();
    eprintln!("renderer={renderer} scale={}", ui.window().scale_factor());

    // A generated stand-in for a screenshot thumbnail (204x128 px, 102x64 pt at 2x).
    let mut px = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::new(204, 128);
    for (i, p) in px.make_mut_slice().iter_mut().enumerate() {
        let (x, y) = ((i % 204) as u8, (i / 204) as u8);
        *p = slint::Rgba8Pixel { r: 90 + x / 2, g: 120 + y / 2, b: 170, a: 255 };
    }
    let thumb = slint::Image::from_rgba8(px);
    let step = Rc::new(Cell::new(0));
    let timer = slint::Timer::default();
    let ui2 = ui.clone_strong();
    timer.start(slint::TimerMode::Repeated, Duration::from_millis(500), move || {
        // Each step renders the state set on the previous tick (one frame to lay out), then advances.
        let i = step.get();
        if i > 3 {
            return;
        }
        if i > 0 {
            let name = ["empty", "multiline", "chip"][i - 1];
            let snap = ui2.window().take_snapshot().expect("snapshot");
            let sf = ui2.window().scale_factor();
            let (w, h) = (snap.width(), snap.height());
            let card_h = (ui2.get_card_h() * sf).round() as u32;
            let full = RgbaImage::from_raw(w, h, snap.as_bytes().to_vec()).unwrap();
            let card = imageops::crop_imm(&full, 0, h - card_h, w, card_h).to_image();
            card.save(out.join(format!("compose-{name}-{renderer}.png"))).unwrap();
            eprintln!("{name}: card {}x{}", card.width(), card.height());
        }
        let state = ["empty", "multiline", "chip"].get(i).copied();
        if let Some(name) = state {
            if name == "multiline" || name == "chip" {
                ui2.set_text(MULTI.into());
            }
            if name == "chip" {
                ui2.set_shot_on(true);
                ui2.set_thumb(thumb.clone());
                ui2.set_thumb_w(102.0);
                ui2.set_thumb_h(64.0);
            }
            ui2.set_can_save(true);
        }
        step.set(i + 1);
        if i >= 3 {
            let _ = slint::quit_event_loop();
        }
    });
    slint::run_event_loop().unwrap();
}

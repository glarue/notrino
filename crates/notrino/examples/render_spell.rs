//! Renders the compose card with spelling squiggles offscreen: `cargo run --example render_spell`.
//! Writes `target/shots/spell-squiggles.png` (card only) for checking the squiggles sit under the right words.
use std::cell::Cell;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use image::{imageops, RgbaImage};
use notrino::editor::Spelling;
use notrino::PanelWindow;
use slint::ComponentHandle;

const TEXT: &str = "Ths is a mispelled sentense with a fiew wrogn words that keep going until the line wraps around, and onemoreexamplewordthatisverywrongindeed ends it.\nSecond line: tomorow café wrogn 日本 emoji 😀 wrogn.";

fn main() {
    let out = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/shots");
    std::fs::create_dir_all(&out).unwrap();
    let ui = PanelWindow::new().unwrap();
    ui.window().set_position(slint::PhysicalPosition::new(-10_000, -10_000));
    ui.show().unwrap();
    let spelling = Spelling::new(ui.as_weak());
    spelling.connect(&ui, |_, _, _, _| {}, |_| {});
    ui.set_can_save(true);
    ui.set_text(TEXT.into());

    let step = Rc::new(Cell::new(0));
    let timer = slint::Timer::default();
    let ui2 = ui.clone_strong();
    timer.start(slint::TimerMode::Repeated, Duration::from_millis(500), move || {
        // Tick 0: text is laid out, compute squiggles. Tick 1: they are drawn, snapshot.
        match step.get() {
            0 => spelling.recompute(),
            1 => {
                // Right click the first flagged word (editor origin: 10px card padding + 6/4px inset).
                use slint::platform::{PointerEventButton, WindowEvent};
                let seg = slint::Model::row_data(&ui2.global::<notrino::EditorBridge>().get_segs(), 0).unwrap();
                let pos = slint::LogicalPosition::new(10.0 + 6.0 + seg.x + 4.0, 640.0 - ui2.get_card_h() + 10.0 + 4.0 + seg.y - 4.0);
                ui2.window().dispatch_event(WindowEvent::PointerMoved { position: pos });
                ui2.window().dispatch_event(WindowEvent::PointerPressed { position: pos, button: PointerEventButton::Right });
                ui2.window().dispatch_event(WindowEvent::PointerReleased { position: pos, button: PointerEventButton::Right });
            }
            _ => {
                let snap = ui2.window().take_snapshot().expect("snapshot");
                let sf = ui2.window().scale_factor();
                let (w, h) = (snap.width(), snap.height());
                let card_h = (ui2.get_card_h() * sf).round() as u32;
                let full = RgbaImage::from_raw(w, h, snap.as_bytes().to_vec()).unwrap();
                imageops::crop_imm(&full, 0, h - card_h, w, card_h).to_image().save(out.join("spell-squiggles.png")).unwrap();
                RgbaImage::from_raw(w, h, snap.as_bytes().to_vec()).unwrap().save(out.join("spell-menu.png")).unwrap();
                let _ = slint::quit_event_loop();
            }
        }
        step.set(step.get() + 1);
    });
    slint::run_event_loop().unwrap();
}

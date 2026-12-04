//! Prototype: virtualized 10k-message list for the UI bake-off. Not part of the product.
//! `--scroll-test` scrolls itself for 5 s then idles; a worker thread posts one new
//! message every 10 s through the real wake path (invoke_from_event_loop).
use slint::{Model, ModelRc, SharedString, Timer, TimerMode, VecModel};
use std::rc::Rc;
use std::time::Duration;

slint::include_modules!();

fn main() {
    let app = App::new().unwrap();
    let model = Rc::new(VecModel::<Msg>::default());
    for i in 0..10_000u32 {
        // Cheap deterministic variation in length so wrapping differs per row.
        let body = "lorem ipsum dolor sit amet ".repeat(1 + (i.wrapping_mul(2654435761) >> 29) as usize);
        model.push(Msg { author: SharedString::from(format!("user{}", i % 37)), body: body.into() });
    }
    app.set_messages(ModelRc::from(model.clone()));

    let weak = app.as_weak();
    std::thread::spawn(move || loop {
        std::thread::sleep(Duration::from_secs(10));
        let w = weak.clone();
        if weak.upgrade_in_event_loop(move |app| {
            if let Some(m) = app.get_messages().as_any().downcast_ref::<VecModel<Msg>>() {
                m.push(Msg { author: "live".into(), body: "new message".into() });
            }
            let _ = w;
        }).is_err() { break }
    });

    let timer = Timer::default();
    if std::env::args().any(|a| a == "--scroll-test") {
        let weak = app.as_weak();
        let t0 = std::time::Instant::now();
        timer.start(TimerMode::Repeated, Duration::from_millis(16), move || {
            if let Some(app) = weak.upgrade() {
                if t0.elapsed() < Duration::from_secs(5) {
                    app.set_vy(app.get_vy() - 12.0);
                } else {
                    // stop the timer so idle really is idle
                }
            }
        });
        let t = timer;
        slint::Timer::single_shot(Duration::from_secs(5), move || t.stop());
    }
    app.run().unwrap();
}

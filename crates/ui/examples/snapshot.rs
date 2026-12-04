//! Renders the window headlessly to a PPM so layouts can be checked without a display.
//! Usage: cargo run -p ui --example snapshot -- out.ppm [hover_x hover_y]

use std::rc::Rc;

use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Platform, WindowAdapter, WindowEvent};
use slint::{ComponentHandle, LogicalPosition, PhysicalSize, Rgb8Pixel};
use ui::testing::{apply, window};
use ui::*;

struct P(Rc<MinimalSoftwareWindow>);
impl Platform for P {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }
}

fn row(id: u64, author: &str, body: &str) -> MessageRow {
    MessageRow {
        id,
        key: String::new(),
        author: author.into(),
        time: "15:37".into(),
        body: body.into(),
        plain: body.into(),
        raw: body.into(),
        reply: String::new(),
        extras: String::new(),
        reactions: String::new(),
        state: SendState::Sent,
        edited: false,
        own: author == "me",
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let out = args.get(1).cloned().unwrap_or("snapshot.ppm".into());
    let hover = args
        .get(2)
        .zip(args.get(3))
        .and_then(|(x, y)| Some((x.parse::<f32>().ok()?, y.parse::<f32>().ok()?)));
    let win = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(P(win.clone()))).unwrap();
    let w = window(|i| println!("intent: {i:?}"));
    let (width, height) = (1000u32, 700u32);
    win.set_size(PhysicalSize::new(width, height));
    apply(
        &w,
        Update::Guilds(vec![GuildRow {
            id: 1,
            name: "Rust Lang".into(),
            unread: true,
            mentions: 3,
        }]),
    );
    apply(
        &w,
        Update::Channels {
            title: "Rust Lang".into(),
            rows: vec![
                ChannelRow {
                    id: None,
                    title: "TEXT".into(),
                    kind: ChannelKind::Header,
                    unread: false,
                    mentions: 0,
                },
                ChannelRow {
                    id: Some(2),
                    title: "general".into(),
                    kind: ChannelKind::Text,
                    unread: true,
                    mentions: 0,
                },
            ],
            selected: Some(2),
        },
    );
    apply(&w, Update::Chat(Some("# general".into())));
    let mut rows = vec![
        row(
            10,
            "alice",
            "hello **world**, see [docs](https://doc.rust-lang.org) and `code`",
        ),
        row(11, "me", "short"),
        row(
            12,
            "bob",
            "a much longer message that should wrap onto several lines because it just keeps going and going and going and going, past the width of the window for sure, and then some more words to be safe",
        ),
        row(13, "carol", "• one\n• two\n\n`a` ~~gone~~ ‹spoiler›"),
    ];
    rows[2].reply = "alice: hello world".into();
    rows[2].reactions = "👍 2 · 🎉 1".into();
    rows[3].extras = "📎 report.pdf (12 KB)".into();
    let mut sending = row(0, "me", "sending now");
    sending.state = SendState::Sending;
    sending.key = "n1".into();
    let mut failed = row(0, "me", "this one failed");
    failed.state = SendState::Failed;
    failed.key = "n2".into();
    rows.push(sending);
    rows.push(failed);
    apply(&w, Update::Messages(MsgOp::Reset(rows)));
    apply(&w, Update::Typing("alice is typing…".into()));
    w.show().unwrap();
    let mut buf = vec![Rgb8Pixel::default(); (width * height) as usize];
    for _ in 0..2 {
        slint::platform::update_timers_and_animations();
        win.draw_if_needed(|r| {
            r.render(&mut buf, width as usize);
        });
    }
    if let Some((x, y)) = hover {
        w.window().dispatch_event(WindowEvent::PointerMoved {
            position: LogicalPosition::new(x, y),
        });
    }
    if let Some(true) = args.get(4).map(|a| a == "click") {
        let position = LogicalPosition::new(hover.unwrap().0, hover.unwrap().1);
        let button = slint::platform::PointerEventButton::Left;
        w.window()
            .dispatch_event(WindowEvent::PointerPressed { position, button });
        w.window()
            .dispatch_event(WindowEvent::PointerReleased { position, button });
    }
    for _ in 0..3 {
        slint::platform::update_timers_and_animations();
        win.draw_if_needed(|r| {
            r.render(&mut buf, width as usize);
        });
    }
    let mut data = format!("P6\n{width} {height}\n255\n").into_bytes();
    for p in &buf {
        data.extend_from_slice(&[p.r, p.g, p.b]);
    }
    std::fs::write(out, data).unwrap();
}

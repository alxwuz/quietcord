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
        embeds: vec![],
        reactions: vec![],
        author_id: id + 100,
        state: SendState::Sent,
        edited: false,
        own: author == "me",
        avatar: format!("avatar:{author}"),
        thumb: None,
        grouped: false,
        day: String::new(),
        clock: "15:37".into(),
        system: false,
    }
}

/// Stand-in pixels for a requested image: a diagonal gradient seeded by the URL.
fn fake_pixels(url: &str, w: u32, h: u32) -> (u32, u32, Vec<u8>) {
    let seed = url
        .bytes()
        .fold(7u8, |a, b| a.wrapping_mul(31).wrapping_add(b));
    let mut px = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        for x in 0..w {
            let t = ((x + y) * 255 / (w + h).max(1)) as u8;
            px.extend_from_slice(&[seed, t, 255 - t, 255]);
        }
    }
    (w, h, px)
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
    let wanted = Rc::new(std::cell::RefCell::new(Vec::new()));
    let ww = wanted.clone();
    let w = window(move |i| {
        if let Intent::NeedImage { url, width, height } = &i {
            ww.borrow_mut().push((url.clone(), *width, *height));
        }
        println!("intent: {i:?}");
    });
    let (width, height) = (1000u32, 700u32);
    win.set_size(PhysicalSize::new(width, height));
    apply(
        &w,
        Update::Guilds(vec![GuildRow {
            id: 1,
            name: "Rust Lang".into(),
            unread: true,
            mentions: 3,
            icon: "icon:rust".into(),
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
                    status: None,
                    call: ui::CallMark::None,
                    seat: None,
                },
                ChannelRow {
                    id: Some(2),
                    title: "general".into(),
                    kind: ChannelKind::Text,
                    unread: true,
                    mentions: 0,
                    status: None,
                    call: ui::CallMark::None,
                    seat: None,
                },
                ChannelRow {
                    id: Some(3),
                    title: "friend (a DM)".into(),
                    kind: ChannelKind::Dm,
                    unread: false,
                    mentions: 0,
                    status: Some(Status::Idle),
                    call: ui::CallMark::Active,
                    seat: None,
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
    rows[2].reactions = vec![
        ReactionChip { label: "👍".into(), count: 2, me: true, key: "👍".into() },
        ReactionChip { label: "🎉".into(), count: 1, me: false, key: "🎉".into() },
        ReactionChip { label: ":ferris:".into(), count: 4, me: false, key: "ferris:42".into() },
    ];
    rows[3].extras = "📎 report.pdf (12 KB)".into();
    rows[0].embeds = vec![EmbedCard {
        color: Some(0x5865f2),
        author: "docs.rs".into(),
        title: "std::vec::Vec".into(),
        url: "https://doc.rust-lang.org/std/vec/struct.Vec.html".into(),
        body: "A contiguous **growable** array type.".into(),
        fields: vec![("Since".into(), "1.0.0".into())],
        footer: "Rust documentation".into(),
    }];
    rows[1].thumb = Some(Thumb {
        url: "thumb:cat.png".into(),
        open: "https://cdn.example/cat.png".into(),
        width: 240,
        height: 135,
    });
    let mut sending = row(0, "me", "sending now");
    sending.state = SendState::Sending;
    sending.key = "n1".into();
    let mut failed = row(0, "me", "this one failed");
    failed.state = SendState::Failed;
    failed.key = "n2".into();
    rows.push(sending);
    rows.push(failed);
    // Literal output of app::markdown::render for these inputs (see `print_samples` there).
    rows.push(row(20, "dave", r"see [https\:\/\/example\.com\/a\_b\_c\?x\=1\&y\=2](https://example.com/a_b_c?x=1&y=2) now"));
    rows.push(row(
        21,
        "dave",
        r"hi \@Alice and snake\_case\_word *it* **b** a\.b\: c\! \(d\)",
    ));
    rows.push(row(22, "dave", r"click (https\:\/\/evil\.example) end"));
    if std::env::var("MANY").is_ok() {
        for i in 0..60u64 {
            rows.push(row(100 + i, "erin", &format!("filler message number {i}")));
        }
        rows.push(row(999, "zed", "THE LAST MESSAGE"));
    }
    // What the app's view does: a day separator on the first row, consecutive rows by one author grouped.
    rows[0].day = "Today".into();
    for i in 1..rows.len() {
        rows[i].grouped = rows[i].author == rows[i - 1].author && rows[i].reply.is_empty();
    }
    apply(&w, Update::Messages(MsgOp::Reset(rows)));
    apply(&w, Update::Typing("alice is typing…".into()));
    apply(&w, Update::SelfAudio { muted: true, deafened: false });
    apply(
        &w,
        Update::Me {
            name: "me".into(),
            status: "dnd".into(),
            avatar: "avatar:me".into(),
        },
    );
    apply(&w, Update::MembersShown(true));
    let m = |id: u64, name: &str, sub: &str, status: Status, color: u32| MemberRow {
        id,
        header: false,
        name: name.into(),
        sub: sub.into(),
        status,
        color,
        avatar: format!("avatar:{name}"),
    };
    let h = |name: &str| MemberRow {
        id: 0,
        header: true,
        name: name.into(),
        sub: String::new(),
        status: Status::Offline,
        color: 0,
        avatar: String::new(),
    };
    // 50 000 rows in the list, 7 loaded (the rest render as placeholders).
    apply(
        &w,
        Update::Members(MemberOp::Reset {
            total: 50_000,
            rows: vec![
                (0, h("ADMINS — 1")),
                (
                    1,
                    m(1, "alice", "Playing Factorio", Status::Online, 0xe91e63),
                ),
                (2, h("ONLINE — 3")),
                (3, m(2, "bob", "", Status::Idle, 0)),
                (
                    4,
                    m(
                        3,
                        "carol with a very long display name indeed",
                        "busy, do not ping",
                        Status::Dnd,
                        0,
                    ),
                ),
                (5, m(4, "dave", "", Status::Online, 0)),
                (6, h("OFFLINE — 49 993")),
                (7, m(5, "erin", "", Status::Offline, 0)),
            ],
        }),
    );
    if std::env::var("PROFILE").is_ok() {
        apply(
            &w,
            Update::Profile(Some(ProfileRow {
                name: "alice".into(),
                username: "alice_01".into(),
                status: Status::Online,
                activity: "Playing Factorio".into(),
                roles: "Admins, Rustaceans".into(),
                about: "she/her\nWrites a Discord client in her spare time.".into(),
                avatar: "avatar:alice-big".into(),
            })),
        );
    }
    w.show().unwrap();
    let mut buf = vec![Rgb8Pixel::default(); (width * height) as usize];
    for _ in 0..2 {
        slint::platform::update_timers_and_animations();
        win.draw_if_needed(|r| {
            r.render(&mut buf, width as usize);
        });
    }
    // Answer the image requests the visible rows made (unless NOIMG), then draw again.
    if std::env::var("NOIMG").is_err() {
        for (url, iw, ih) in wanted.borrow_mut().drain(..) {
            apply(
                &w,
                Update::Image {
                    pixels: Some(fake_pixels(&url, iw, ih)),
                    url,
                },
            );
        }
    }
    for _ in 0..2 {
        slint::platform::update_timers_and_animations();
        win.draw_if_needed(|r| {
            r.render(&mut buf, width as usize);
        });
    }
    if std::env::var("INSERT").is_ok() {
        let n = if std::env::var("MANY").is_ok() {
            6 + 3 + 61
        } else {
            9
        };
        apply(
            &w,
            Update::Messages(MsgOp::Insert(n, row(1000, "zed", "NEW LAST MESSAGE"))),
        );
        for _ in 0..3 {
            slint::platform::update_timers_and_animations();
            win.draw_if_needed(|r| {
                r.render(&mut buf, width as usize);
            });
        }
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
    println!(
        "next timer in: {:?}",
        slint::platform::duration_until_next_timer_update()
    );
    let mut data = format!("P6\n{width} {height}\n255\n").into_bytes();
    for p in &buf {
        data.extend_from_slice(&[p.r, p.g, p.b]);
    }
    std::fs::write(out, data).unwrap();
}

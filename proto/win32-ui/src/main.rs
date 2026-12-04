//! Prototype: raw Win32 + Direct2D/DirectWrite virtualized 10k-message list (UI bake-off, not product code).
//! Only rows intersecting the viewport get a text layout at paint time. Heights come from one layout
//! measurement per message at startup/resize. `--scroll-test` self-scrolls for 5 s then idles;
//! `--unfocused` leaves the RichEdit composer unfocused (no caret). Frames painted are printed on close.
#![allow(clippy::missing_safety_doc)]
#![windows_subsystem = "windows"] // no console window to cover the UI in screenshots; stdout still works when redirected

use std::cell::RefCell;
use std::time::{Duration, Instant};

use windows::Foundation::Numerics::Vector2;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::*;
use windows::Win32::UI::HiDpi::*;
use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, w};

const WM_NEW_MESSAGE: u32 = WM_APP + 1;
const HEADER_H: f32 = 40.0;
const COMPOSER_H: f32 = 30.0;
const PAD: f32 = 8.0;
const AUTHOR_H: f32 = 20.0;

struct State {
    d2d: ID2D1Factory,
    dw: IDWriteFactory,
    body_fmt: IDWriteTextFormat,
    bold_fmt: IDWriteTextFormat,
    rt: Option<ID2D1HwndRenderTarget>,
    brush: Option<ID2D1SolidColorBrush>,
    msgs: Vec<(String, Vec<u16>)>,
    tops: Vec<f32>, // tops[i] = y of row i; tops[len] = total height
    width: f32,
    height: f32,
    offset: f32,
    frames: u32,
    edit: HWND,
    scroll_until: Option<Instant>,
}

thread_local! { static ST: RefCell<Option<State>> = const { RefCell::new(None) }; }

fn utf16(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

impl State {
    fn relayout(&mut self) {
        self.tops.clear();
        let mut y = 0.0;
        for (_, body) in &self.msgs {
            self.tops.push(y);
            y += AUTHOR_H + self.body_height(body) + PAD;
        }
        self.tops.push(y);
        self.offset = self.offset.min(self.max_offset());
    }

    fn body_height(&self, body: &[u16]) -> f32 {
        unsafe {
            let l = self.dw.CreateTextLayout(body, &self.body_fmt, (self.width - 2.0 * PAD).max(50.0), 1e6).unwrap();
            let mut m = DWRITE_TEXT_METRICS::default();
            l.GetMetrics(&mut m).unwrap();
            m.height
        }
    }

    fn viewport_h(&self) -> f32 {
        (self.height - HEADER_H - COMPOSER_H).max(0.0)
    }
    fn max_offset(&self) -> f32 {
        (self.tops.last().copied().unwrap_or(0.0) - self.viewport_h()).max(0.0)
    }

    fn paint(&mut self, hwnd: HWND) {
        unsafe {
            if self.rt.is_none() {
                let dpi = GetDpiForWindow(hwnd) as f32;
                let mut rc = RECT::default();
                let _ = GetClientRect(hwnd, &mut rc);
                let props = D2D1_RENDER_TARGET_PROPERTIES { dpiX: dpi, dpiY: dpi, ..Default::default() };
                let hp = D2D1_HWND_RENDER_TARGET_PROPERTIES {
                    hwnd,
                    pixelSize: D2D_SIZE_U { width: (rc.right - rc.left) as u32, height: (rc.bottom - rc.top) as u32 },
                    ..Default::default()
                };
                let rt = self.d2d.CreateHwndRenderTarget(&props, &hp).unwrap();
                self.brush = Some(rt.CreateSolidColorBrush(&D2D1_COLOR_F { r: 0.1, g: 0.1, b: 0.1, a: 1.0 }, None).unwrap());
                self.rt = Some(rt);
            }
            let (rt, brush) = (self.rt.as_ref().unwrap(), self.brush.as_ref().unwrap());
            rt.BeginDraw();
            rt.Clear(Some(&D2D1_COLOR_F { r: 1.0, g: 1.0, b: 1.0, a: 1.0 }));

            let first = self.tops.partition_point(|&t| t <= self.offset).saturating_sub(1);
            let bottom = self.offset + self.viewport_h();
            for i in first..self.msgs.len() {
                if self.tops[i] > bottom {
                    break;
                }
                let y = HEADER_H + self.tops[i] - self.offset;
                let (author, body) = &self.msgs[i];
                let a = self.dw.CreateTextLayout(&utf16(author), &self.bold_fmt, self.width, AUTHOR_H).unwrap();
                rt.DrawTextLayout(Vector2 { x: PAD, y: y }, &a, brush, D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT);
                let b = self.dw.CreateTextLayout(body, &self.body_fmt, (self.width - 2.0 * PAD).max(50.0), 1e6).unwrap();
                rt.DrawTextLayout(Vector2 { x: PAD, y: y + AUTHOR_H }, &b, brush, D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT);
            }
            // Cover list overflow, then draw the header (text-shaping check) and leave the composer to RichEdit.
            let white = rt.CreateSolidColorBrush(&D2D1_COLOR_F { r: 1.0, g: 1.0, b: 1.0, a: 1.0 }, None).unwrap();
            rt.FillRectangle(&D2D_RECT_F { left: 0.0, top: 0.0, right: self.width, bottom: HEADER_H }, &white);
            let head = utf16("👍🏽 🇯🇵 日本語のテスト مرحبا بالعالم e\u{0301} ñ");
            let h = self.dw.CreateTextLayout(&head, &self.body_fmt, self.width, HEADER_H).unwrap();
            rt.DrawTextLayout(Vector2 { x: PAD, y: 8.0 }, &h, brush, D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT);
            if rt.EndDraw(None, None).is_err() {
                self.rt = None; // device lost: recreate on next paint
                self.brush = None;
            }
            self.frames += 1;
        }
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        let redraw = || {
            let _ = InvalidateRect(Some(hwnd), None, false);
        };
        match msg {
            WM_PAINT => {
                ST.with(|s| s.borrow_mut().as_mut().map(|s| s.paint(hwnd)));
                let _ = ValidateRect(Some(hwnd), None);
                LRESULT(0)
            }
            WM_ERASEBKGND => LRESULT(1),
            WM_SIZE => {
                ST.with(|s| {
                    if let Some(s) = s.borrow_mut().as_mut() {
                        let dpi = GetDpiForWindow(hwnd) as f32;
                        let (pw, ph) = ((lp.0 & 0xffff) as u32, ((lp.0 >> 16) & 0xffff) as u32);
                        s.width = pw as f32 * 96.0 / dpi;
                        s.height = ph as f32 * 96.0 / dpi;
                        if let Some(rt) = &s.rt {
                            let _ = rt.Resize(&D2D_SIZE_U { width: pw, height: ph });
                        }
                        let ch = (COMPOSER_H * dpi / 96.0) as i32;
                        let _ = MoveWindow(s.edit, 0, ph as i32 - ch, pw as i32, ch, true);
                        s.relayout();
                    }
                });
                redraw();
                LRESULT(0)
            }
            WM_MOUSEWHEEL => {
                let delta = ((wp.0 >> 16) & 0xffff) as u16 as i16 as f32;
                ST.with(|s| {
                    if let Some(s) = s.borrow_mut().as_mut() {
                        s.offset = (s.offset - delta / 120.0 * 48.0).clamp(0.0, s.max_offset());
                    }
                });
                redraw();
                LRESULT(0)
            }
            WM_TIMER => {
                let done = ST.with(|s| {
                    let mut s = s.borrow_mut();
                    let s = s.as_mut().unwrap();
                    s.offset = (s.offset + 12.0).min(s.max_offset());
                    s.scroll_until.is_some_and(|t| Instant::now() > t)
                });
                if done {
                    let _ = KillTimer(Some(hwnd), 1);
                }
                redraw();
                LRESULT(0)
            }
            WM_NEW_MESSAGE => {
                ST.with(|s| {
                    if let Some(s) = s.borrow_mut().as_mut() {
                        // Append only: re-measuring all 10k rows per message costs ~0.1 s of CPU.
                        let body = utf16("new message");
                        let end = s.tops.last().copied().unwrap_or(0.0) + AUTHOR_H + s.body_height(&body) + PAD;
                        s.msgs.push(("live".into(), body));
                        s.tops.push(end);
                    }
                });
                redraw();
                LRESULT(0)
            }
            WM_DESTROY => {
                ST.with(|s| println!("FRAMES: {}", s.borrow().as_ref().map_or(0, |s| s.frames)));
                PostQuitMessage(0);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}

fn main() {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let args: Vec<String> = std::env::args().collect();
        let d2d: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None).unwrap();
        let dw: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED).unwrap();
        let fmt = |weight| {
            dw.CreateTextFormat(w!("Segoe UI"), None, weight, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_STRETCH_NORMAL, 14.0 * 96.0 / 72.0 * 0.75, w!("en-us")).unwrap()
        };
        let (body_fmt, bold_fmt) = (fmt(DWRITE_FONT_WEIGHT_NORMAL), fmt(DWRITE_FONT_WEIGHT_BOLD));

        let hi = GetModuleHandleW(None).unwrap();
        let class = w!("ProtoWin32");
        RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: hi.into(),
            lpszClassName: class,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap(),
            ..Default::default()
        });
        let _ = LoadLibraryW(w!("Msftedit.dll"));

        let msgs = (0..10_000u32)
            .map(|i| {
                let body = "lorem ipsum dolor sit amet ".repeat(1 + (i.wrapping_mul(2654435761) >> 29) as usize);
                (format!("user{}", i % 37), utf16(&body))
            })
            .collect();
        let hwnd = CreateWindowExW(WINDOW_EX_STYLE(0), class, w!("proto-win32"), WS_OVERLAPPEDWINDOW | WS_VISIBLE, 100, 100, 900, 700, None, None, Some(hi.into()), None).unwrap();
        let edit = CreateWindowExW(WS_EX_CLIENTEDGE, w!("RICHEDIT50W"), PCWSTR::null(), WS_CHILD | WS_VISIBLE, 0, 0, 10, 10, Some(hwnd), None, Some(hi.into()), None).unwrap();
        let _ = SetForegroundWindow(hwnd);
        if !args.iter().any(|a| a == "--unfocused") {
            let _ = SetFocus(Some(edit));
        }
        let scroll = args.iter().any(|a| a == "--scroll-test");
        ST.with(|s| {
            *s.borrow_mut() = Some(State {
                d2d, dw, body_fmt, bold_fmt, rt: None, brush: None, msgs, tops: vec![], width: 900.0, height: 700.0,
                offset: 0.0, frames: 0, edit, scroll_until: scroll.then(|| Instant::now() + Duration::from_secs(5)),
            })
        });
        let mut rc = RECT::default();
        let _ = GetClientRect(hwnd, &mut rc);
        let _ = SendMessageW(hwnd, WM_SIZE, None, Some(LPARAM(((rc.bottom as isize) << 16) | rc.right as isize)));
        if scroll {
            SetTimer(Some(hwnd), 1, 16, None);
        }
        // Worker thread -> UI: the real wake path the architecture uses (one diff every 10 s).
        let raw = hwnd.0 as isize;
        std::thread::spawn(move || loop {
            std::thread::sleep(Duration::from_secs(10));
            if PostMessageW(Some(HWND(raw as _)), WM_NEW_MESSAGE, WPARAM(0), LPARAM(0)).is_err() {
                break;
            }
        });

        let mut m = MSG::default();
        while GetMessageW(&mut m, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&m);
            DispatchMessageW(&m);
        }
    }
}

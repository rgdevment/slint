// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: MIT

use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

const ALL_PASSED: i32 = 0;
const FAILED: i32 = 1;
const PASSED_WITHOUT_SCREEN_CAPTURE: i32 = 2;

slint::slint! {
    #[edition = "1.20"]
    export component Behind inherits Window {
        no-frame: true;
        background: #00ff00;
        width: 320px;
        height: 200px;
    }

    export component Probe inherits Window {
        no-frame: true;
        always-on-top: true;
        background: transparent;
        width: 200px;
        height: 100px;
        Rectangle {
            x: 100px;
            width: 100px;
            background: #ff000080;
        }
    }
}

fn main() {
    unsafe { std::env::set_var("SLINT_BACKEND", "winit-skia-software") };

    let behind = Behind::new().unwrap();
    let probe = Probe::new().unwrap();
    behind.window().set_position(slint::LogicalPosition::new(100., 100.));
    probe.window().set_position(slint::LogicalPosition::new(160., 150.));
    behind.show().unwrap();
    probe.show().unwrap();

    #[cfg(target_os = "macos")]
    {
        let probe_weak = probe.as_weak();
        slint::Timer::single_shot(Duration::from_millis(500), move || {
            mac::remove_shadow(probe_weak.unwrap().window());
        });
    }

    let exit_code = Rc::new(Cell::new(FAILED));
    let probe_weak = probe.as_weak();
    let code = exit_code.clone();
    slint::Timer::single_shot(Duration::from_secs(3), move || {
        let probe = probe_weak.unwrap();
        code.set(check(probe.window()));
        slint::quit_event_loop().unwrap();
    });
    slint::run_event_loop_until_quit().unwrap();
    drop((behind, probe));
    std::process::exit(exit_code.get());
}

#[cfg(not(target_os = "macos"))]
fn check(_window: &slint::Window) -> i32 {
    eprintln!("this check only runs on macOS");
    FAILED
}

#[cfg(target_os = "macos")]
fn check(window: &slint::Window) -> i32 {
    let in_process = mac::check_in_process(window);
    match mac::check_on_screen(window) {
        Some(on_screen) if in_process && on_screen => ALL_PASSED,
        None if in_process => PASSED_WITHOUT_SCREEN_CAPTURE,
        _ => FAILED,
    }
}

#[cfg(target_os = "macos")]
mod mac {
    use objc2::rc::Retained;
    use objc2::runtime::AnyObject;
    use objc2_app_kit::{NSView, NSWindow};
    use objc2_core_graphics::{CGDataProvider, CGImage, CGImageAlphaInfo};
    use objc2_quartz_core::CALayer;
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};

    type Rgba = (u8, u8, u8, u8);

    fn ns_view(window: &slint::Window) -> Retained<NSView> {
        let handle = window.window_handle();
        let RawWindowHandle::AppKit(handle) = handle.window_handle().unwrap().as_raw() else {
            panic!("not an AppKit window");
        };
        unsafe { Retained::retain(handle.ns_view.as_ptr().cast::<NSView>()) }.unwrap()
    }

    fn ns_window(window: &slint::Window) -> Retained<NSWindow> {
        ns_view(window).window().expect("the view is in a window")
    }

    fn softbuffer_layer(view: &NSView) -> Option<(Retained<CALayer>, Retained<AnyObject>)> {
        let sublayers = unsafe { view.layer()?.sublayers()? };
        sublayers.iter().find_map(|layer| {
            let contents = unsafe { layer.contents()? };
            Some((layer, contents))
        })
    }

    fn report(name: &str, ok: bool, detail: impl std::fmt::Display) -> bool {
        println!("{} {name}: {detail}", if ok { "PASS" } else { "FAIL" });
        ok
    }

    fn is_near(p: Rgba, (r, g, b): (u8, u8, u8)) -> bool {
        p.0.abs_diff(r) <= 12 && p.1.abs_diff(g) <= 12 && p.2.abs_diff(b) <= 12
    }

    pub fn remove_shadow(window: &slint::Window) {
        ns_window(window).setHasShadow(false);
    }

    pub fn check_in_process(window: &slint::Window) -> bool {
        let view = ns_view(window);
        let opaque = ns_window(window).isOpaque();
        let mut ok = report("NSWindow.isOpaque is false", !opaque, opaque);

        let Some((layer, contents)) = softbuffer_layer(&view) else {
            return report("softbuffer layer with contents", false, "none found");
        };
        ok &= report("CALayer.isOpaque is false", !layer.isOpaque(), layer.isOpaque());

        let image = unsafe { &*Retained::as_ptr(&contents).cast::<CGImage>() };
        let alpha_info = CGImage::alpha_info(Some(image));
        ok &= report(
            "CGImage alpha info is kCGImageAlphaFirst",
            alpha_info == CGImageAlphaInfo::First,
            format!("{alpha_info:?}"),
        );

        let width = CGImage::width(Some(image));
        let height = CGImage::height(Some(image));
        let bytes_per_row = CGImage::bytes_per_row(Some(image));
        let provider = CGImage::data_provider(Some(image)).expect("image has a data provider");
        let bytes = CGDataProvider::data(Some(&provider)).expect("provider has data").to_vec();
        let bgra_pixel = |x: usize, y: usize| -> Rgba {
            let i = y * bytes_per_row + x * 4;
            (bytes[i + 2], bytes[i + 1], bytes[i], bytes[i + 3])
        };
        let clear = bgra_pixel(width / 4, height / 2);
        let red = bgra_pixel(width * 3 / 4, height / 2);
        ok &= report("buffer is clear on the left", clear.3 == 0, format!("{clear:?}"));
        ok &= report(
            "buffer is straight 50% red on the right",
            red.0 == 255 && red.1 == 0 && red.2 == 0 && red.3.abs_diff(0x80) <= 1,
            format!("{red:?}"),
        );
        ok
    }

    pub fn check_on_screen(window: &slint::Window) -> Option<bool> {
        let ns_window = ns_window(window);
        let frame = ns_window.frame();
        let screen_height = ns_window.screen()?.frame().size.height;
        let (x, w, h) = (frame.origin.x, frame.size.width, frame.size.height);
        let y = screen_height - frame.origin.y - h;
        let path = std::env::temp_dir().join("macos-transparency-check.png");
        let status = std::process::Command::new("screencapture")
            .args(["-x", "-R", &format!("{x},{y},{w},{h}")])
            .arg(&path)
            .status()
            .ok()?;
        if !status.success() {
            println!("SKIP screen capture: screencapture exited with {status}");
            return None;
        }
        println!("screen capture saved to {}", path.display());

        let file = std::io::BufReader::new(std::fs::File::open(&path).ok()?);
        let mut reader = png::Decoder::new(file).read_info().ok()?;
        let mut buf = vec![0; reader.output_buffer_size()?];
        let info = reader.next_frame(&mut buf).ok()?;
        let channels = info.color_type.samples();
        let pixel = |x: usize, y: usize| -> Rgba {
            let i = y * info.line_size + x * channels;
            let a = if channels == 4 { buf[i + 3] } else { 255 };
            (buf[i], buf[i + 1], buf[i + 2], a)
        };
        let (width, height) = (info.width as usize, info.height as usize);
        let left = pixel(width / 4, height / 2);
        let right = pixel(width * 3 / 4, height / 2);
        let mut ok = report(
            "screen shows green on the left",
            is_near(left, (0, 255, 0)),
            format!("{left:?}"),
        );
        ok &= report(
            "screen shows red over green on the right",
            is_near(right, (128, 127, 0)),
            format!("{right:?}"),
        );
        Some(ok)
    }
}

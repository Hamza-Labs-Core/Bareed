// SPDX-License-Identifier: MPL-2.0
//! Keep the software backend and bundled language selection in their own process.
use i_slint_backend_testing::{ElementHandle, TestingBackend, TestingBackendOptions};
use maktab_kit::graphic::{check_cover, inks};
use slint::{
    platform::WindowEvent, ComponentHandle, Image, LogicalSize, Rgba8Pixel, SharedPixelBuffer,
};
use std::{path::Path, time::Duration};

slint::include_modules!();

const SCALES: [usize; 5] = [100, 125, 150, 175, 200];

fn cloth(dark: bool, percent: usize) -> Image {
    let theme = if dark { "dark" } else { "light" };
    let file = format!("cashmere/bareed-{theme}-{percent}.jpg");
    Image::load_from_path(&Path::new(env!("MAKTAB_KIT_UI_DIR")).join(file)).unwrap()
}

#[test]
fn every_picture_meets_wcag_contrast() {
    for dark in [false, true] {
        for percent in SCALES {
            let least = check_cover(&cloth(dark, percent), dark)
                .unwrap_or_else(|e| panic!("dark {dark}, {percent}%: {e}"));
            assert!(least.text >= 4.5 && least.marks >= 3., "{least:?}");
        }
    }
}

fn drawn(ui: &Desktop) -> SharedPixelBuffer<Rgba8Pixel> {
    i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(1));
    ui.window().take_snapshot().unwrap()
}

#[test]
fn desktop_draws_the_matching_picture_from_the_reading_edge() {
    slint::platform::set_platform(Box::new(TestingBackend::new(TestingBackendOptions {
        mock_time: true,
        threading: false,
        renderer_name: Some("software".into()),
    })))
    .unwrap();
    let ui = Desktop::new().unwrap();
    ui.set_profile_loaded(true);
    ui.set_has_account(true);
    ui.set_available("1.0".into());
    assert!(ui.get_bar_graphics());
    ui.global::<Colors>().set_high_contrast(true);
    assert!(!ui.get_bar_graphics());
    ui.global::<Colors>().set_high_contrast(false);
    ui.show().unwrap();
    let window = ui.window();
    let size = LogicalSize::new(1440., 560.);
    for percent in SCALES {
        let scale_factor = percent as f32 / 100.;
        window.dispatch_event(WindowEvent::ScaleFactorChanged { scale_factor });
        window.set_size(size.to_physical(scale_factor));
        window.dispatch_event(WindowEvent::Resized { size });
        for rtl in [false, true] {
            slint::select_bundled_translation(if rtl { "ar" } else { "" }).unwrap();
            ui.set_rtl(rtl);
            ui.set_sync_state(if rtl { "متصل" } else { "Connected" }.into());
            for dark in [false, true] {
                let case = format!("rtl {rtl}, dark {dark}, {percent}%");
                ui.set_dark(dark);
                ui.set_bar_graphics(false);
                let plain = drawn(&ui);
                ui.set_bar_graphics(true);
                let shot = drawn(&ui);
                let wide = shot.width() as usize;
                assert_eq!(wide, 1440 * percent / 100, "{case}");
                let picture = cloth(dark, percent).to_rgba8().unwrap();
                let stride = picture.width() as usize;
                let from = if rtl { stride - wide } else { 0 };

                // Above the controls, every pixel must come from the selected JPEG.
                let paper = plain.as_slice()[wide / 2];
                let mut changed = 0;
                let rows = 2 * percent / 100;
                for y in 0..rows {
                    for x in 0..wide {
                        let at = y * wide + x;
                        assert_eq!(plain.as_slice()[at], paper, "{case}: plain at {x},{y}");
                        let p = shot.as_slice()[at];
                        let q = picture.as_slice()[y * stride + from + x];
                        assert!(
                            p.r.abs_diff(q.r) <= 2
                                && p.g.abs_diff(q.g) <= 2
                                && p.b.abs_diff(q.b) <= 2,
                            "{case}: {p:?} vs {q:?} at {x},{y}"
                        );
                        changed += usize::from(p != paper);
                    }
                }
                assert!(changed * 10 > rows * wide * 9, "{case}");
                let below = (38 * percent).div_ceil(100) * wide..percent * wide;
                assert!(
                    plain.as_slice()[below.clone()] == shot.as_slice()[below],
                    "{case}: below bar"
                );

                if percent == 200 {
                    // Allow for antialiasing on the small status text.
                    let [r, g, b] = inks(dark).ink;
                    let label = ElementHandle::find_by_accessible_label(&ui, &ui.get_sync_state())
                        .next()
                        .expect("sync status");
                    let pos = label.absolute_position();
                    let size = label.size();
                    let left = (pos.x * scale_factor) as usize;
                    let right = ((pos.x + size.width) * scale_factor) as usize;
                    let mut rows = (pos.y * scale_factor) as usize
                        ..((pos.y + size.height) * scale_factor) as usize;
                    assert!(
                        rows.any(|y| shot.as_slice()[y * wide + left..y * wide + right]
                            .iter()
                            .any(|p| p.r.abs_diff(r) <= 8
                                && p.g.abs_diff(g) <= 8
                                && p.b.abs_diff(b) <= 8)),
                        "{case}: sync status"
                    );

                    // Native Snap Layouts hover draws the Kit's one-pixel outline.
                    let b = ui.get_maximize_bounds();
                    let x = ((b.x + b.width / 2.) * scale_factor) as usize;
                    let y = (b.y * scale_factor).round() as usize;
                    ui.set_maximize_hovered(true);
                    let hover = drawn(&ui);
                    for row in y..y + 2 {
                        let p = hover.as_slice()[row * wide + x];
                        assert_eq!([p.r, p.g, p.b], inks(dark).ink, "{case}: maximize");
                    }
                    ui.set_maximize_hovered(false);
                }
            }
        }
    }
}

// Host parser check for the exact user-space FFFONT2 implementation.
// Compiled by scripts/ui_font_check.py with:
//   rustc --edition 2021 -O scripts/ui_font_parser_harness.rs
// It includes user/src/ui/ui_font.rs unchanged, parses the valid blob, draws
// clipped and out-of-bounds text safely, and requires every malformed fixture
// to fail with the documented reason.

#[path = "../user/src/ui/draw.rs"]
mod draw;
#[path = "../user/src/ui/ui_font.rs"]
mod ui_font;

use std::env;
use std::fs;

fn main() {
    let args: Vec<String> = env::args().collect();
    if args.len() != 3 {
        eprintln!("usage: ui_font_parser_harness <blob> <fixtures-dir>");
        std::process::exit(2);
    }
    let blob = fs::read(&args[1]).expect("read valid FFFONT2 blob");
    let font = ui_font::UiFont::parse(&blob).expect("valid FFFONT2 blob must parse");
    println!(
        "valid bytes={} atlases={} glyphs={} sizes={} styles={}",
        font.byte_len(),
        font.atlas_count(),
        font.glyph_count(),
        font.size_count(),
        font.style_count()
    );
    assert_eq!(font.find_size_index(12), Some(0));
    assert_eq!(font.atlas_index(14, 400), Some(2));
    assert_eq!(font.atlas_index(14, 600), Some(3));
    assert_eq!(font.atlas_index(56, 600), Some(27));
    assert_eq!(font.atlas_index(13, 400), None);
    let info = font.atlas_info(2).expect("body regular atlas");
    println!(
        "atlas body regular px={} ascent={} descent={} line={} kern={}",
        info.pixel_size, info.ascent, info.descent, info.line_height, info.kerning_count
    );
    assert_eq!(info.pixel_size, 14);
    assert_eq!(info.weight, 400);
    assert!(info.kerning_count > 100);

    // Kerning must make AV narrower than A + V separately at 28 px.
    let title_regular = font.atlas_index(28, 400).expect("28 px regular");
    let a_w = font.text_width(title_regular, b"A");
    let v_w = font.text_width(title_regular, b"V");
    let av_w = font.text_width(title_regular, b"AV");
    println!("kern AV={} vs A+V={}", av_w, a_w + v_w);
    assert!(av_w < a_w + v_w, "AV should kern narrower");

    // UTF-8, Latin-1 and fallback glyph drawing.
    let mut pixels = vec![0u32; 420 * 90];
    let mut canvas = draw::Canvas::new(&mut pixels, 420, 90);
    let w = font.draw_text_top(&mut canvas, 2, 10, 10, "Forgeframe àéîöü".as_bytes(), 0x00e8ebf1);
    let lit = pixels.iter().filter(|&&p| p != 0).count();
    println!("draw width={} lit={}", w, lit);
    assert!(w > 90 && lit > 200);

    // Clipping and off-canvas drawing must be safe and write nothing outside.
    let mut clip_pixels = vec![0u32; 40 * 20];
    let mut clip_canvas = draw::Canvas::new(&mut clip_pixels, 40, 20);
    clip_canvas.set_clip(draw::Rect::new(5, 4, 10, 8));
    font.draw_text_top(&mut clip_canvas, 16, -50, -30, b"Off canvas text", 0x00ff_ffff);
    let mut any_outside = false;
    for y in 0..20i64 {
        for x in 0..40i64 {
            if clip_pixels[(y * 40 + x) as usize] != 0 && !(x >= 5 && x < 15 && y >= 4 && y < 12) {
                any_outside = true;
            }
        }
    }
    assert!(!any_outside, "pixels escaped the active clip");

    // Gamma-corrected coverage blending, no RGB subpixel colour: white text
    // on black must produce only neutral grays, including intermediate shades.
    assert_eq!(ui_font::GAMMA_COVERAGE[0], 0);
    assert_eq!(ui_font::GAMMA_COVERAGE[128], 64);
    assert_eq!(ui_font::GAMMA_COVERAGE[255], 255);
    assert_eq!(ui_font::GAMMA_ENCODE[0], 0);
    assert_eq!(ui_font::GAMMA_ENCODE[64], 128);
    assert_eq!(ui_font::GAMMA_ENCODE[255], 255);
    let mut aa_pixels = vec![0u32; 260 * 60];
    let mut aa_canvas = draw::Canvas::new(&mut aa_pixels, 260, 60);
    aa_canvas.clear(0x0000_0000);
    font.draw_text_top(&mut aa_canvas, 2, 8, 8, b"Forgeframe sans", 0x00ff_ffff);
    drop(aa_canvas);
    let mut mid = 0usize;
    let mut coloured = 0usize;
    for &p in &aa_pixels {
        if p == 0 || p == 0x00ff_ffff {
            continue;
        }
        let r = (p >> 16) & 0xff;
        let g = (p >> 8) & 0xff;
        let b = p & 0xff;
        if r != g || g != b {
            coloured += 1;
        }
        if r > 0 && r < 255 {
            mid += 1;
        }
    }
    println!("gamma AA mid={} coloured={}", mid, coloured);
    assert!(mid > 40, "coverage blending must produce intermediate grays");
    assert_eq!(coloured, 0, "no RGB subpixel colour");
    let mut one = [0u32; 1];
    let mut one_canvas = draw::Canvas::new(&mut one, 1, 1);
    one_canvas.clear(0x0000_0000);
    ui_font::blend_pixel(&mut one_canvas, 0, 0, 0x00ff_ffff, 128);
    drop(one_canvas);
    assert_eq!(one[0], 0x0080_8080, "gamma 2.0 half coverage on black");
    let mut one_canvas = draw::Canvas::new(&mut one, 1, 1);
    ui_font::blend_pixel(&mut one_canvas, 0, 0, 0x00ff_ffff, 255);
    drop(one_canvas);
    assert_eq!(one[0], 0x00ff_ffff, "full coverage is the source colour");

    // Fallback font draws a safe replacement glyph and stays invalid.
    let fallback = ui_font::UiFont::from_blob(&blob[..20]);
    assert!(!fallback.is_valid());
    assert_eq!(fallback.reason(), "font2-truncated");
    let mut fb_pixels = [0u32; 16 * 16];
    let mut fb_canvas = draw::Canvas::new(&mut fb_pixels, 16, 16);
    fallback.draw_text_top(&mut fb_canvas, 0, 0, 0, b"A", 0x00ff_ffff);
    assert!(fb_pixels.iter().all(|&p| p == 0));

    let mut fixtures = 0usize;
    let manifest = fs::read_to_string(format!("{}/manifest.txt", &args[2]))
        .expect("fixture manifest");
    for line in manifest.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let parts: Vec<&str> = line.split('|').collect();
        assert!(parts.len() >= 2, "bad fixture manifest line");
        let data = fs::read(format!("{}/{}", &args[2], parts[0])).expect("fixture file");
        let parsed = ui_font::UiFont::from_blob(&data);
        let ok = !parsed.is_valid() && parsed.reason() == parts[1];
        println!(
            "fixture name={} expected={} actual={} pass={}",
            parts[0],
            parts[1],
            parsed.reason(),
            if ok { "yes" } else { "no" }
        );
        assert!(
            ok,
            "fixture {} expected {} got {}",
            parts[0],
            parts[1],
            parsed.reason()
        );
        fixtures += 1;
    }
    assert!(fixtures >= 20, "expected at least 20 malformed fixtures");
    println!("fixtures={} pass=yes", fixtures);
}

//! Ova client — M1 image demo.
//!
//! On a real terminal it enters full-screen mode and shows a procedurally
//! generated image at the best quality the terminal supports — kitty, sixel or
//! iTerm2 graphics when available, truecolor half-blocks otherwise — with the
//! discreet compatibility banner (only if images are unavailable) and a
//! permanent status line. It quits on `q`/`Esc`/`Ctrl-C` and restores the
//! terminal cleanly (also on panic). When stdin/stdout are not a TTY (CI, a
//! pipe) it prints a capability report and an ASCII preview instead of hanging.
//!
//! This is deliberately a thin harness over `ova-term` and `ova-ui`; it grows
//! into the real client from M2.
#![forbid(unsafe_code)]

use std::f32::consts::PI;
use std::time::Duration;

use ova_term::{
    Attrs, Capabilities, Cell, CellMetrics, Color, Event, Key, KeyCode, Modifiers, Rect, Rgb,
    RgbImage, Surface, Terminal,
};
use ova_ui::{
    compat_note, draw_banner, draw_centered, draw_status_bar, place_image, ImagePlacement, Theme,
};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let img = demo_image(512, 512);
    let mut term = Terminal::new()?;
    if term.is_interactive() {
        run_interactive(&mut term, &img)?;
    } else {
        run_smoke(&term, &img);
    }
    Ok(())
}

/// The interactive full-screen demo loop.
fn run_interactive(term: &mut Terminal, img: &RgbImage) -> ova_core::Result<()> {
    term.enter()?;
    let theme = Theme::dark();
    let caps = *term.capabilities();
    let metrics = term.cell_metrics();

    let mut dirty = true;
    loop {
        if term.poll_resize().is_some() {
            dirty = true;
        }
        if dirty {
            draw_frame(term, &theme, &caps, metrics, img)?;
            dirty = false;
        }
        if let Some(Event::Key(k)) = term.read_event(Some(Duration::from_millis(100)))? {
            if is_quit(&k) {
                break;
            }
        }
    }

    term.leave()?;
    // Printed on the restored (normal) screen — proof the terminal came back.
    println!(
        "Ova — terminal restauré proprement. Palier image : {} · vidéo : {} · cellule : {}×{}px.",
        caps.image.label(),
        if caps.video { "oui" } else { "non" },
        metrics.w,
        metrics.h,
    );
    Ok(())
}

/// Compose and present one frame, then overlay any out-of-band graphics.
fn draw_frame(
    term: &mut Terminal,
    theme: &Theme,
    caps: &Capabilities,
    metrics: CellMetrics,
    img: &RgbImage,
) -> ova_core::Result<()> {
    let size = term.size();
    let mut surf = Surface::new(size);

    // Themed background.
    let bg = Cell::styled(' ', Color::Rgb(theme.fg), Color::Rgb(theme.bg), Attrs::NONE);
    surf.fill(surf.area(), &bg);

    // Title.
    draw_banner(&mut surf, theme, "Ova — démo M1 · images HD", 0);

    // Discreet compatibility banner (only when images are unavailable).
    if let Some(note) = compat_note(caps) {
        draw_centered(
            &mut surf,
            note.as_str(),
            1,
            Color::Rgb(theme.warn),
            Color::Rgb(theme.bg),
            Attrs::NONE,
        );
    }

    // Image area between the title and the two reserved bottom rows.
    let top = 2u16;
    let reserved = 2u16; // hint row + status bar
    let mut placement = ImagePlacement::Cells {
        area: Rect::new(0, top, 0, 0),
    };
    if size.h > top + reserved && size.w > 0 {
        let area = Rect::new(0, top, size.w, size.h - top - reserved);
        placement = place_image(&mut surf, caps, metrics, img, area);
        if !placement.is_shown() {
            draw_centered(
                &mut surf,
                "[ image non disponible dans ce terminal ]",
                area.y + area.h / 2,
                Color::Rgb(theme.dim),
                Color::Rgb(theme.bg),
                Attrs::NONE,
            );
        }
    }

    // Hint row, then the permanent status bar.
    if size.h >= 2 {
        draw_centered(
            &mut surf,
            "q / Échap / Ctrl-C : quitter",
            size.h - 2,
            Color::Rgb(theme.dim),
            Color::Rgb(theme.bg),
            Attrs::NONE,
        );
    }
    draw_status_bar(&mut surf, theme, caps, Some("Ova"));

    term.present(&surf)?;

    // Out-of-band graphics are drawn over the grid, after the cell frame.
    if let ImagePlacement::Graphics {
        at, clear, bytes, ..
    } = placement
    {
        let mut combined = clear;
        combined.extend_from_slice(&bytes);
        term.write_graphics(at, &combined)?;
    }
    Ok(())
}

/// Non-interactive fallback: report capabilities and show an ASCII preview.
fn run_smoke(term: &Terminal, img: &RgbImage) {
    let caps = term.capabilities();
    let metrics = term.cell_metrics();
    let yn = |b: bool| if b { "oui" } else { "non" };
    let model = match caps.image {
        ova_term::ImageTier::Kitty | ova_term::ImageTier::Iterm2 | ova_term::ImageTier::Sixel => {
            "protocole graphique (hors bande)"
        }
        ova_term::ImageTier::HalfBlock => "demi-blocs truecolor (dans la grille)",
        ova_term::ImageTier::None => "aucune (mode texte)",
    };

    println!("Ova — démo M1 (environnement non interactif → aperçu texte)\n");
    println!("  Terminal interactif : non (stdin/stdout ne sont pas un TTY)");
    println!("  Palier image        : {} → {}", caps.image.label(), model);
    println!("  Vidéo inline        : {}", yn(caps.video));
    println!("  Truecolor           : {}", yn(caps.truecolor));
    println!("  Souris              : {}", yn(caps.mouse));
    println!("  Synchronized output : {}", yn(caps.sync_output));
    println!(
        "  Taille de cellule   : {}×{} px (défaut si non sondé)",
        metrics.w, metrics.h
    );
    println!(
        "\n  Aperçu ASCII de l'image de démonstration ({}×{} px) :\n",
        img.width(),
        img.height()
    );
    print_ascii_preview(img, 72, 30);
    println!(
        "\n  Dans un terminal réel : image à la meilleure qualité possible (kitty/sixel/iTerm2,"
    );
    println!("  sinon demi-blocs), ligne d'état permanente, et restauration propre à la sortie.");
}

/// Render `img` as a small luminance-ramp ASCII picture.
fn print_ascii_preview(img: &RgbImage, cols: u32, rows: u32) {
    const RAMP: &[u8] = b" .:-=+*#%@";
    if img.is_empty() || cols == 0 || rows == 0 {
        return;
    }
    for ry in 0..rows {
        let mut line = String::with_capacity(cols as usize);
        for rx in 0..cols {
            let sx = (rx * img.width() / cols).min(img.width() - 1);
            let sy = (ry * img.height() / rows).min(img.height() - 1);
            let l = img.pixel(sx, sy).luma().clamp(0.0, 1.0);
            let idx = (l * (RAMP.len() - 1) as f32).round() as usize;
            line.push(char::from(RAMP[idx]));
        }
        println!("  {line}");
    }
}

fn is_quit(k: &Key) -> bool {
    matches!(k.code, KeyCode::Esc)
        || (k.code == KeyCode::Char('q') && k.mods.is_empty())
        || (k.code == KeyCode::Char('c') && k.mods.contains(Modifiers::CTRL))
}

/// A procedurally generated demo image: a rainbow ring ("O" for Ova) on a soft
/// vertical gradient. Exercises truecolor gradients and sharp edges.
fn demo_image(w: u32, h: u32) -> RgbImage {
    let cx = w as f32 / 2.0;
    let cy = h as f32 / 2.0;
    let maxr = cx.min(cy);
    let r_outer = maxr * 0.82;
    let r_inner = maxr * 0.58;
    let top = Rgb::from_u32(0x0a_0f_1e);
    let bottom = Rgb::from_u32(0x02_03_0a);

    RgbImage::from_fn(w, h, |x, y| {
        let fx = x as f32;
        let fy = y as f32;
        let bg = top.lerp(bottom, fy / h as f32);

        let dx = fx - cx;
        let dy = fy - cy;
        let dist = dx.hypot(dy);

        if (r_inner..=r_outer).contains(&dist) {
            let hue = (dy.atan2(dx) / (2.0 * PI)) + 0.5;
            hsv_to_rgb(hue, 0.85, 1.0)
        } else if dist < r_inner {
            let glow = 1.0 - dist / r_inner;
            Rgb::from_u32(0x10_18_26).lerp(Rgb::from_u32(0x1b_3a_5b), glow)
        } else {
            let v = ((dist - r_outer) / maxr).clamp(0.0, 1.0);
            bg.lerp(Rgb::BLACK, v * 0.6)
        }
    })
}

/// HSV (all in `0.0..=1.0`) to RGB.
fn hsv_to_rgb(h: f32, s: f32, v: f32) -> Rgb {
    let h6 = (h.fract() + 1.0).fract() * 6.0;
    let i = h6.floor() as i32;
    let f = h6 - i as f32;
    let p = v * (1.0 - s);
    let q = v * (1.0 - s * f);
    let t = v * (1.0 - s * (1.0 - f));
    let (r, g, b) = match i.rem_euclid(6) {
        0 => (v, t, p),
        1 => (q, v, p),
        2 => (p, v, t),
        3 => (p, q, v),
        4 => (t, p, v),
        _ => (v, p, q),
    };
    let to = |c: f32| (c.clamp(0.0, 1.0) * 255.0).round() as u8;
    Rgb::new(to(r), to(g), to(b))
}

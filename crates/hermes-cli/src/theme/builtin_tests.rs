//! Check the resolved built-in colours, including the fallback status fields.

use super::{Color, Theme};
use crate::skin_engine::{resolve_theme, BUILTIN_SKINS};

fn luminance(colour: Color) -> f64 {
    let Color::Rgb(r, g, b) = colour else {
        panic!("built-in colour must be explicit: {colour:?}");
    };
    // Red is for strokes only. It cannot be a text or background colour.
    assert!(
        matches!(
            u32::from_be_bytes([0, r, g, b]),
            0x000000
                | 0xE5E4E2
                | 0xFFD32A
                | 0x9B7735
                | 0x005EB8
                | 0x66023C
                | 0x990024
                | 0x0F4B32
                | 0x2A2727
                | 0x5B5B63
                | 0xA8A8B4
                | 0x702963
                | 0x602F6B
        ),
        "off-palette colour: {colour:?}"
    );
    let linear = |channel: u8| {
        let c = f64::from(channel) / 255.0;
        if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * linear(r) + 0.7152 * linear(g) + 0.0722 * linear(b)
}

fn check(theme: &Theme, text: Color, fill: Color) {
    let (a, b) = (luminance(text), luminance(fill));
    let contrast = (a.max(b) + 0.05) / (a.min(b) + 0.05);
    assert!(
        contrast >= 4.5,
        "{}: {text:?} on {fill:?} gives {contrast:.2}:1",
        theme.name
    );
}

#[test]
fn every_skin_has_distinct_readable_styles() {
    let mut seen = Vec::new();
    for &(name, _) in BUILTIN_SKINS {
        let theme = resolve_theme(name);
        assert_eq!(theme.name, name);
        let c = theme.colors.to_ratatui_colors();
        luminance(c.primary);
        for text in [
            c.foreground,
            c.secondary,
            c.accent,
            c.error,
            c.warning,
            c.success,
        ] {
            check(&theme, text, c.background);
        }
        for text in [
            c.status_bar_text,
            c.status_bar_strong,
            c.status_bar_dim,
            c.status_bar_good,
            c.status_bar_warn,
            c.status_bar_bad,
            c.status_bar_critical,
        ] {
            check(&theme, text, c.status_bar_bg);
            check(&theme, text, c.background);
        }
        let s = theme.resolved_styles();
        for style in [
            s.user_input,
            s.assistant_response,
            s.system_message,
            s.tool_call,
            s.tool_result,
            s.error,
        ] {
            check(
                &theme,
                style.fg.unwrap_or(c.foreground),
                style.bg.unwrap_or(c.background),
            );
        }
        // The assistant label keeps its fill, but its body uses the canvas.
        check(&theme, s.assistant_response.fg.unwrap(), c.background);
        let rendering = (c, theme.styles);
        assert!(
            !seen.contains(&rendering),
            "{name} duplicates an earlier skin"
        );
        seen.push(rendering);
    }
}

#[test]
fn default_skin_uses_the_external_source_colour_and_keeps_text_off_red() {
    let theme = resolve_theme("reformation");
    let styles = theme.resolved_styles();
    assert_eq!(styles.tool_call.bg, Some(Color::Rgb(0, 94, 184)));
    assert_eq!(styles.error.bg, Some(Color::Rgb(153, 0, 36)));
    assert_eq!(styles.error.fg, Some(Color::Rgb(229, 228, 226)));
}

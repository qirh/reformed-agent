//! Check the resolved built-in colours, including the fallback status fields.

use super::{Color, Theme};
use crate::skin_engine::{resolve_theme, BUILTIN_SKINS};
use ratatui::style::Modifier;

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
    super::luminance(r, g, b)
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
fn palette_contrast_matches_reference_srgb_ratios() {
    let platinum = super::luminance(229, 228, 226);
    for ((r, g, b), ratio) in [
        ((0, 0, 0), 16.5272),
        ((0, 94, 184), 5.0185),
        ((102, 2, 60), 10.0844),
    ] {
        let actual = (platinum + 0.05) / (super::luminance(r, g, b) + 0.05);
        assert!((actual - ratio).abs() < 0.0001, "{r},{g},{b}: {actual}");
    }
}

#[test]
fn selection_ink_changes_at_equal_contrast() {
    let platinum = super::luminance(229, 228, 226);
    let tie = (0.05 * (platinum + 0.05)).sqrt() - 0.05;
    let black_contrast = (tie + 0.05) / 0.05;
    let platinum_contrast = (platinum + 0.05) / (tie + 0.05);
    assert!((black_contrast - platinum_contrast).abs() < 1e-12);
    assert!(super::prefers_platinum(tie.next_down()));
    assert!(!super::prefers_platinum(tie));
    assert!(!super::prefers_platinum(tie.next_up()));
}

#[test]
fn every_skin_has_distinct_readable_styles() {
    let mut seen = Vec::new();
    for &(name, _) in BUILTIN_SKINS {
        let theme = resolve_theme(name);
        assert_eq!(theme.name, name);
        let c = theme.colors.to_ratatui_colors();
        luminance(c.primary);
        let selection = c.selection_style();
        check(&theme, selection.fg.unwrap(), selection.bg.unwrap());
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
        assert!(s.error.add_modifier.contains(Modifier::BOLD), "{name}");
        assert!(s.user_input.add_modifier.contains(Modifier::BOLD), "{name}");
        assert!(
            s.system_message.add_modifier.contains(Modifier::ITALIC),
            "{name}"
        );
        for style in [
            s.user_input,
            s.assistant_response,
            s.assistant_label,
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
        assert_eq!(s.assistant_response.bg, Some(c.background));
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
    assert_eq!(styles.assistant_label.bg, Some(Color::Rgb(102, 2, 60)));
    assert_eq!(styles.error.bg, Some(Color::Rgb(153, 0, 36)));
    assert_eq!(styles.error.fg, Some(Color::Rgb(229, 228, 226)));
}

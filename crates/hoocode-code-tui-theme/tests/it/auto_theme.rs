//! `"theme": "auto"` follows the OS appearance: parsing, resolution and the
//! `set_theme` hook that keeps the current name concrete.

use hoocode_code_tui_theme::*;

use super::global_theme_lock;

#[test]
fn auto_values_are_detected() {
    assert!(is_auto_theme("auto"));
    assert!(is_auto_theme("auto:light:dark"));
    assert!(!is_auto_theme("dark"));
    assert!(!is_auto_theme("autumn"));
    assert!(!is_auto_theme(""));
}

#[test]
fn non_auto_values_pass_through() {
    assert_eq!(resolve_auto_theme("dark"), "dark");
    assert_eq!(resolve_auto_theme("light"), "light");
}

#[test]
fn custom_pair_sides_are_honored_when_known() {
    // Both sides the same known theme: the OS reading cannot matter.
    assert_eq!(resolve_auto_theme("auto:dark:dark"), "dark");
    assert_eq!(resolve_auto_theme("auto:light:light"), "light");
}

#[test]
fn unknown_sides_fall_back_to_the_builtin_pair() {
    // Either OS side must land on a bundled theme, never the bogus names.
    let resolved = resolve_auto_theme("auto:bogus-light:bogus-dark");
    assert!(
        resolved == AUTO_LIGHT_THEME || resolved == AUTO_DARK_THEME,
        "unexpected resolution: {resolved}"
    );
}

#[test]
fn auto_resolves_to_a_concrete_bundled_theme() {
    let resolved = resolve_auto_theme("auto");
    assert!(
        resolved == AUTO_LIGHT_THEME || resolved == AUTO_DARK_THEME,
        "unexpected resolution: {resolved}"
    );
}

#[test]
fn set_theme_with_auto_leaves_a_concrete_current_name() {
    let _guard = global_theme_lock();
    set_theme("auto", false).expect("auto resolves to a loadable theme");
    let current = current_theme_name().expect("a theme is current");
    assert!(
        current == AUTO_LIGHT_THEME || current == AUTO_DARK_THEME,
        "current theme is not concrete: {current}"
    );
}

#[test]
fn gsettings_color_scheme_parsing() {
    assert_eq!(parse_gsettings_color_scheme("'prefer-dark'\n"), Some(true));
    assert_eq!(
        parse_gsettings_color_scheme("'prefer-light'\n"),
        Some(false)
    );
    assert_eq!(parse_gsettings_color_scheme("'default'\n"), Some(false));
    assert_eq!(parse_gsettings_color_scheme(""), None);
}

#[test]
fn gtk_theme_parsing() {
    assert_eq!(parse_gtk_theme("'Adwaita-dark'\n"), Some(true));
    assert_eq!(parse_gtk_theme("'Adwaita'\n"), Some(false));
    assert_eq!(parse_gtk_theme(""), None);
}

#[test]
fn portal_color_scheme_parsing() {
    // `busctl` and `gdbus` replies: 1 is dark, 2 is light, 0 no preference.
    assert_eq!(parse_portal_color_scheme("v v u 1"), Some(true));
    assert_eq!(parse_portal_color_scheme("v v u 2"), Some(false));
    assert_eq!(parse_portal_color_scheme("v v u 0"), None);
    assert_eq!(parse_portal_color_scheme("(<<uint32 1>>,)\n"), Some(true));
    assert_eq!(parse_portal_color_scheme("(<<uint32 2>>,)\n"), Some(false));
    assert_eq!(parse_portal_color_scheme(""), None);
}

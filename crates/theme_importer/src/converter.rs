use collections::{HashMap, IndexMap};
use gpui::{Hsla, Rgba};
use settings::{
    PlayerColorContent, StatusColorsContent, ThemeColor, ThemeColorsContent, ThemeStyleContent,
    WindowBackgroundContent,
};
use theme::{AppearanceContent, try_parse_color};
use theme_settings::ThemeContent;

use crate::VsCodeTheme;
use crate::syntax::convert_syntax;

/// The least contrast between text and its background that is still easy to read.
const MIN_CONTRAST: f32 = 3.;

/// The background decides unless it is in between, as some extensions declare black themes
/// as light ones, or the other way around.
pub fn appearance(
    colors: &HashMap<String, String>,
    declared: Option<AppearanceContent>,
) -> AppearanceContent {
    let background = colors
        .get("editor.background")
        .and_then(|color| try_parse_color(color).ok())
        .map(luminance);
    match background {
        Some(luminance) if luminance > 0.5 => AppearanceContent::Light,
        Some(luminance) if luminance < 0.1 => AppearanceContent::Dark,
        _ => declared.unwrap_or(AppearanceContent::Dark),
    }
}

pub fn convert(theme: VsCodeTheme, name: String, appearance: AppearanceContent) -> ThemeContent {
    let palette = Palette {
        colors: &theme.colors,
        is_light: appearance == AppearanceContent::Light,
    };
    let token_foreground = theme
        .token_colors
        .iter()
        .rev()
        .filter(|token_color| token_color.scope.is_none())
        .find_map(|token_color| token_color.settings.foreground.as_deref())
        .and_then(|color| try_parse_color(color).ok());

    ThemeContent {
        name,
        appearance,
        style: ThemeStyleContent {
            window_background_appearance: Some(WindowBackgroundContent::Opaque),
            accents: Vec::new(),
            colors: convert_colors(&palette, token_foreground),
            status: convert_status_colors(&palette),
            players: vec![convert_local_player(&palette)],
            syntax: convert_syntax(&theme.token_colors)
                .into_iter()
                .collect::<IndexMap<_, _>>(),
        },
    }
}

struct Palette<'a> {
    colors: &'a HashMap<String, String>,
    is_light: bool,
}

impl Palette<'_> {
    /// The color of the first of the given keys that the theme has.
    fn find(&self, keys: &[&str]) -> Option<Hsla> {
        keys.iter()
            .find_map(|key| try_parse_color(self.colors.get(*key)?).ok())
    }

    /// Like [`Self::find`], but with the default of VS Code. Without it, a color that
    /// the theme leaves out would be the one of an unrelated theme.
    fn get(&self, keys: &[&str], default_dark: u32, default_light: u32) -> Hsla {
        self.find(keys).unwrap_or_else(|| {
            gpui::rgba(if self.is_light {
                default_light
            } else {
                default_dark
            })
            .into()
        })
    }
}

fn convert_colors(palette: &Palette, token_foreground: Option<Hsla>) -> ThemeColorsContent {
    let editor_background = palette
        .get(&["editor.background"], 0x1e1e1eff, 0xffffffff)
        .alpha(1.);
    let editor_foreground = palette
        .find(&["editor.foreground"])
        .or(token_foreground)
        .unwrap_or_else(|| palette.get(&["foreground"], 0xbbbbbbff, 0x333333ff));
    // Something behind a panel or a menu would be visible through a transparent background.
    let opaque = |color: Hsla| editor_background.blend(color);
    let panel_background = opaque(palette.get(&["sideBar.background"], 0x252526ff, 0xf3f3f3ff));
    let elevated_background = opaque(palette.get(
        &["editorWidget.background", "dropdown.background"],
        0x252526ff,
        0xf3f3f3ff,
    ));

    let text_candidates = [
        palette.find(&["foreground"]),
        palette.find(&["sideBar.foreground"]),
        token_foreground,
        Some(editor_foreground),
    ];
    let text = text_candidates
        .iter()
        .flatten()
        .copied()
        .find(|color| contrast(*color, panel_background) >= MIN_CONTRAST)
        .or_else(|| palette.find(&["foreground"]))
        .unwrap_or_else(|| palette.get(&[], 0xccccccff, 0x616161ff));

    // VS Code has a text color for each of these, but here they all have the same text.
    let readable = |background: Hsla, fallback: Hsla| {
        if contrast(text, panel_background.blend(background)) >= MIN_CONTRAST {
            background
        } else {
            fallback
        }
    };
    let status_bar_background = readable(
        opaque(palette.get(&["statusBar.background"], 0x007accff, 0x007accff)),
        panel_background,
    );
    let title_bar_background = readable(
        opaque(palette.get(&["titleBar.activeBackground"], 0x3c3c3cff, 0xddddddff)),
        panel_background,
    );
    let title_bar_inactive_background = readable(
        opaque(
            palette
                .find(&["titleBar.inactiveBackground"])
                .unwrap_or(title_bar_background),
        ),
        title_bar_background,
    );
    let hover = readable(
        palette.get(&["list.hoverBackground"], 0x2a2d2eff, 0xe8e8e8ff),
        text.opacity(0.08),
    );
    let inactive_selection = readable(
        palette.get(
            &["list.inactiveSelectionBackground"],
            0x37373dff,
            0xe4e6f1ff,
        ),
        text.opacity(0.14),
    );
    let selected = readable(
        palette.get(&["list.activeSelectionBackground"], 0x04395eff, 0x0060c0ff),
        inactive_selection,
    );
    let element_background = readable(
        palette
            .find(&["button.secondaryBackground", "input.background"])
            .unwrap_or(inactive_selection),
        inactive_selection,
    );

    let muted = |keys: &[&str]| {
        palette
            .find(keys)
            .filter(|color| *color != text && contrast(*color, panel_background) >= MIN_CONTRAST)
            .or_else(|| {
                let faded = text.opacity(0.7);
                (contrast(faded, panel_background) >= MIN_CONTRAST).then_some(faded)
            })
            .unwrap_or(text)
    };
    let text_muted = muted(&[
        "descriptionForeground",
        "sideBar.foreground",
        "tab.inactiveForeground",
    ]);
    let text_placeholder = palette.get(&["input.placeholderForeground"], 0xa6a6a6ff, 0x767676ff);
    let text_disabled = palette
        .find(&["disabledForeground"])
        .unwrap_or_else(|| text.opacity(0.45));
    let accent = palette.get(&["textLink.foreground"], 0x3794ffff, 0x006ab1ff);
    let icon = palette
        .find(&["icon.foreground"])
        .filter(|color| contrast(*color, panel_background) >= MIN_CONTRAST)
        .unwrap_or(text);

    let border = palette.get(
        &[
            "panel.border",
            "sideBar.border",
            "editorGroup.border",
            "contrastBorder",
        ],
        0x80808059,
        0x80808059,
    );
    let focus_border = palette.get(&["focusBorder"], 0x007fd4ff, 0x0090f1ff);
    let transparent = editor_background.alpha(0.);

    let scrollbar = palette.get(&["scrollbarSlider.background"], 0x79797966, 0x64646466);
    let scrollbar_hover = palette.get(&["scrollbarSlider.hoverBackground"], 0x646464b3, 0x646464b3);
    let scrollbar_active = palette.get(
        &["scrollbarSlider.activeBackground"],
        0xbfbfbf66,
        0x00000099,
    );

    let tab_active_background = palette
        .find(&["tab.activeBackground"])
        .map_or(editor_background, opaque);
    let tab_bar_background = opaque(palette.get(
        &["editorGroupHeader.tabsBackground"],
        0x252526ff,
        0xf3f3f3ff,
    ));
    let line_number = palette.get(&["editorLineNumber.foreground"], 0x858585ff, 0x237893ff);
    let indent_guide = palette.get(
        &[
            "editorIndentGuide.background1",
            "editorIndentGuide.background",
        ],
        0x404040ff,
        0xd3d3d3ff,
    );
    let indent_guide_active = palette.get(
        &[
            "editorIndentGuide.activeBackground1",
            "editorIndentGuide.activeBackground",
        ],
        0x707070ff,
        0x939393ff,
    );
    let ruler = palette
        .find(&["editorRuler.foreground"])
        .unwrap_or(indent_guide);
    let highlight = palette.get(&["editor.wordHighlightBackground"], 0x575757b8, 0x57575740);
    let bracket_match = palette.get(&["editorBracketMatch.background"], 0x0064001a, 0x0064001a);
    let find_match = palette.get(&["editor.findMatchBackground"], 0x515c6aff, 0xa8ac94ff);
    let find_match_highlight = palette.get(
        &["editor.findMatchHighlightBackground"],
        0xea5c0055,
        0xea5c0055,
    );
    let terminal_background = palette
        .find(&["terminal.background", "panel.background"])
        .map_or(editor_background, opaque);
    let terminal_foreground = palette.get(&["terminal.foreground"], 0xccccccff, 0x333333ff);
    let ansi = |name: &str, default_dark: u32, default_light: u32| {
        Some(to_theme_color(palette.get(
            &[&format!("terminal.ansi{name}")],
            default_dark,
            default_light,
        )))
    };
    let color = |color: Hsla| Some(to_theme_color(color));
    // Diffs use these colors at a low opacity, which would hide an already transparent one.
    let gutter = |key: &str, default_dark, default_light| {
        color(palette.get(&[key], default_dark, default_light).alpha(1.))
    };

    ThemeColorsContent {
        version_control_added: gutter("editorGutter.addedBackground", 0x2ea043ff, 0x2ea043ff),
        version_control_deleted: gutter("editorGutter.deletedBackground", 0xf85149ff, 0xf85149ff),
        version_control_modified: gutter("editorGutter.modifiedBackground", 0x0078d4ff, 0x005fb8ff),
        border: color(border),
        border_variant: color(border),
        border_focused: color(focus_border),
        border_selected: color(focus_border),
        border_transparent: color(transparent),
        border_disabled: color(border),
        elevated_surface_background: color(elevated_background),
        surface_background: color(panel_background),
        background: color(panel_background),
        element_background: color(element_background),
        element_hover: color(hover),
        element_active: color(inactive_selection),
        element_selected: color(selected),
        element_disabled: color(inactive_selection.opacity(0.5)),
        drop_target_background: color(
            palette
                .get(&["list.dropBackground"], 0x062f4aff, 0xd6ebffff)
                .opacity(0.5),
        ),
        ghost_element_background: color(transparent),
        ghost_element_hover: color(hover),
        ghost_element_active: color(inactive_selection),
        ghost_element_selected: color(selected),
        ghost_element_disabled: color(transparent),
        text: color(text),
        text_muted: color(text_muted),
        text_placeholder: color(text_placeholder),
        text_disabled: color(text_disabled),
        text_accent: color(accent),
        icon: color(icon),
        icon_muted: color(text_muted),
        icon_disabled: color(text_disabled),
        icon_placeholder: color(text_placeholder),
        icon_accent: color(accent),
        status_bar_background: color(status_bar_background),
        title_bar_background: color(title_bar_background),
        title_bar_inactive_background: color(title_bar_inactive_background),
        toolbar_background: color(
            palette
                .find(&["breadcrumb.background"])
                .map_or(editor_background, opaque),
        ),
        tab_bar_background: color(tab_bar_background),
        tab_inactive_background: color(
            palette
                .find(&["tab.inactiveBackground"])
                .map_or(tab_bar_background, opaque),
        ),
        tab_active_background: color(tab_active_background),
        search_match_background: color(find_match_highlight),
        search_active_match_background: color(find_match),
        panel_background: color(panel_background),
        panel_focused_border: color(focus_border),
        panel_indent_guide: color(indent_guide),
        panel_indent_guide_hover: color(indent_guide_active),
        panel_indent_guide_active: color(indent_guide_active),
        panel_overlay_background: color(panel_background),
        panel_overlay_hover: color(panel_background.blend(hover)),
        pane_group_border: color(border),
        scrollbar_thumb_background: color(scrollbar),
        scrollbar_thumb_hover_background: color(scrollbar_hover),
        scrollbar_thumb_active_background: color(scrollbar_active),
        scrollbar_thumb_border: color(transparent),
        scrollbar_track_background: color(transparent),
        scrollbar_track_border: color(
            palette
                .find(&["editorOverviewRuler.border"])
                .unwrap_or(transparent),
        ),
        minimap_thumb_background: color(
            palette
                .find(&["minimapSlider.background"])
                .unwrap_or(scrollbar.opacity(0.5)),
        ),
        minimap_thumb_hover_background: color(
            palette
                .find(&["minimapSlider.hoverBackground"])
                .unwrap_or(scrollbar_hover.opacity(0.5)),
        ),
        minimap_thumb_active_background: color(
            palette
                .find(&["minimapSlider.activeBackground"])
                .unwrap_or(scrollbar_active.opacity(0.5)),
        ),
        minimap_thumb_border: color(transparent),
        editor_foreground: color(editor_foreground),
        editor_background: color(editor_background),
        editor_gutter_background: color(
            palette
                .find(&["editorGutter.background"])
                .map_or(editor_background, opaque),
        ),
        editor_subheader_background: color(elevated_background),
        editor_active_line_background: color(
            palette
                .find(&["editor.lineHighlightBackground"])
                .unwrap_or(transparent),
        ),
        editor_highlighted_line_background: color(palette.get(
            &["editor.rangeHighlightBackground"],
            0xffffff0b,
            0xfdff0033,
        )),
        editor_line_number: color(line_number),
        editor_active_line_number: color(palette.get(
            &["editorLineNumber.activeForeground"],
            0xc6c6c6ff,
            0x0b216fff,
        )),
        editor_hover_line_number: color(text),
        editor_invisible: color(palette.get(
            &["editorWhitespace.foreground"],
            0xe3e4e229,
            0x33333333,
        )),
        editor_wrap_guide: color(ruler),
        editor_active_wrap_guide: color(ruler),
        editor_indent_guide: color(indent_guide),
        editor_indent_guide_active: color(indent_guide_active),
        editor_document_highlight_read_background: color(highlight),
        editor_document_highlight_write_background: color(
            palette
                .find(&["editor.wordHighlightStrongBackground"])
                .unwrap_or(highlight),
        ),
        editor_document_highlight_bracket_background: color(bracket_match),
        terminal_background: color(terminal_background),
        terminal_ansi_background: color(terminal_background),
        terminal_foreground: color(terminal_foreground),
        terminal_bright_foreground: color(terminal_foreground),
        terminal_dim_foreground: color(terminal_foreground.opacity(0.6)),
        terminal_ansi_black: ansi("Black", 0x000000ff, 0x000000ff),
        terminal_ansi_bright_black: ansi("BrightBlack", 0x666666ff, 0x666666ff),
        terminal_ansi_red: ansi("Red", 0xcd3131ff, 0xcd3131ff),
        terminal_ansi_bright_red: ansi("BrightRed", 0xf14c4cff, 0xcd3131ff),
        terminal_ansi_green: ansi("Green", 0x0dbc79ff, 0x107c10ff),
        terminal_ansi_bright_green: ansi("BrightGreen", 0x23d18bff, 0x14ce14ff),
        terminal_ansi_yellow: ansi("Yellow", 0xe5e510ff, 0x949800ff),
        terminal_ansi_bright_yellow: ansi("BrightYellow", 0xf5f543ff, 0xb5ba00ff),
        terminal_ansi_blue: ansi("Blue", 0x2472c8ff, 0x0451a5ff),
        terminal_ansi_bright_blue: ansi("BrightBlue", 0x3b8eeaff, 0x0451a5ff),
        terminal_ansi_magenta: ansi("Magenta", 0xbc3fbcff, 0xbc05bcff),
        terminal_ansi_bright_magenta: ansi("BrightMagenta", 0xd670d6ff, 0xbc05bcff),
        terminal_ansi_cyan: ansi("Cyan", 0x11a8cdff, 0x0598bcff),
        terminal_ansi_bright_cyan: ansi("BrightCyan", 0x29b8dbff, 0x0598bcff),
        terminal_ansi_white: ansi("White", 0xe5e5e5ff, 0x555555ff),
        terminal_ansi_bright_white: ansi("BrightWhite", 0xe5e5e5ff, 0xa5a5a5ff),
        link_text_hover: color(
            palette
                .find(&["textLink.activeForeground"])
                .unwrap_or(accent),
        ),
        ..Default::default()
    }
}

fn convert_status_colors(palette: &Palette) -> StatusColorsContent {
    let color = |color: Hsla| Some(to_theme_color(color));
    // VS Code has no such colors. Without them the solid colors of the fallback theme are
    // used, which hide the text and the icons on top of them.
    let background = |color: Hsla| Some(to_theme_color(color.alpha(0.1)));
    let border = |key: Option<&str>, color: Hsla| {
        let border = key.and_then(|key| palette.find(&[key]));
        Some(to_theme_color(border.unwrap_or(color.alpha(0.3))))
    };

    let conflict = palette.get(
        &["gitDecoration.conflictingResourceForeground"],
        0xe4676bff,
        0xad0707ff,
    );
    let created = palette.get(
        &["gitDecoration.addedResourceForeground"],
        0x81b88bff,
        0x587c0cff,
    );
    let deleted = palette.get(
        &["gitDecoration.deletedResourceForeground"],
        0xc74e39ff,
        0xad0707ff,
    );
    let modified = palette.get(
        &["gitDecoration.modifiedResourceForeground"],
        0xe2c08dff,
        0x895503ff,
    );
    let renamed = palette.get(
        &["gitDecoration.renamedResourceForeground"],
        0x73c991ff,
        0x007100ff,
    );
    let ignored = palette.get(
        &["gitDecoration.ignoredResourceForeground"],
        0x8c8c8cff,
        0x8e8e90ff,
    );
    let error = palette.get(&["editorError.foreground"], 0xf14c4cff, 0xe51400ff);
    let warning = palette.get(&["editorWarning.foreground"], 0xcca700ff, 0xbf8803ff);
    let info = palette.get(&["editorInfo.foreground"], 0x3794ffff, 0x1a85ffff);
    let hint = palette.get(&["editorInlayHint.foreground"], 0x969696ff, 0x969696ff);
    let predictive = palette.get(&["editorGhostText.foreground"], 0xffffff56, 0x00000077);

    StatusColorsContent {
        conflict: color(conflict),
        conflict_background: background(conflict),
        conflict_border: border(None, conflict),
        created: color(created),
        created_background: background(created),
        created_border: border(None, created),
        deleted: color(deleted),
        deleted_background: background(deleted),
        deleted_border: border(None, deleted),
        error: color(error),
        error_background: background(error),
        error_border: border(Some("editorError.border"), error),
        hidden: color(ignored),
        hidden_background: background(ignored),
        hidden_border: border(None, ignored),
        hint: color(hint),
        hint_background: background(hint),
        hint_border: border(None, hint),
        ignored: color(ignored),
        ignored_background: background(ignored),
        ignored_border: border(None, ignored),
        info: color(info),
        info_background: background(info),
        info_border: border(Some("editorInfo.border"), info),
        modified: color(modified),
        modified_background: background(modified),
        modified_border: border(None, modified),
        predictive: color(predictive),
        predictive_background: background(predictive),
        predictive_border: border(None, predictive),
        renamed: color(renamed),
        renamed_background: background(renamed),
        renamed_border: border(None, renamed),
        success: color(created),
        success_background: background(created),
        success_border: border(None, created),
        unreachable: color(ignored),
        unreachable_background: background(ignored),
        unreachable_border: border(None, ignored),
        warning: color(warning),
        warning_background: background(warning),
        warning_border: border(Some("editorWarning.border"), warning),
    }
}

/// The colors of the cursor and the selection are those of the local player.
fn convert_local_player(palette: &Palette) -> PlayerColorContent {
    let cursor = to_theme_color(palette.get(&["editorCursor.foreground"], 0xaeafadff, 0x000000ff));
    PlayerColorContent {
        cursor: Some(cursor.clone()),
        background: Some(cursor),
        selection: Some(to_theme_color(palette.get(
            &["editor.selectionBackground"],
            0x264f78ff,
            0xadd6ffff,
        ))),
    }
}

pub fn to_theme_color(color: Hsla) -> ThemeColor {
    let color = Rgba::from(color);
    // Converting to a number would round down, and change most colors by one step.
    let [red, green, blue, alpha] = [color.r, color.g, color.b, color.a]
        .map(|channel| (channel.clamp(0., 1.) * 255.).round() as u8);
    format!("#{red:02x}{green:02x}{blue:02x}{alpha:02x}").into()
}

fn luminance(color: Hsla) -> f32 {
    let color = Rgba::from(color);
    let linear = |channel: f32| {
        if channel <= 0.04045 {
            channel / 12.92
        } else {
            ((channel + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * linear(color.r) + 0.7152 * linear(color.g) + 0.0722 * linear(color.b)
}

/// The contrast ratio of the Web Content Accessibility Guidelines.
fn contrast(foreground: Hsla, background: Hsla) -> f32 {
    let foreground = luminance(background.blend(foreground));
    let background = luminance(background);
    (foreground.max(background) + 0.05) / (foreground.min(background) + 0.05)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_unreadable_backgrounds_are_replaced() {
        let theme = VsCodeTheme {
            colors: HashMap::from_iter([
                ("foreground".to_string(), "#333333".to_string()),
                (
                    "list.activeSelectionBackground".to_string(),
                    "#0060c0".to_string(),
                ),
                ("statusBar.background".to_string(), "#222222".to_string()),
                (
                    "titleBar.activeBackground".to_string(),
                    "#eeeeee".to_string(),
                ),
            ]),
            ..Default::default()
        };
        let colors = convert(theme, "Test".to_string(), AppearanceContent::Light)
            .style
            .colors;

        assert_eq!(colors.element_selected, Some("#e4e6f1ff".into()));
        assert_eq!(colors.status_bar_background, Some("#f3f3f3ff".into()));
        assert_eq!(colors.title_bar_background, Some("#eeeeeeff".into()));
    }

    #[test]
    fn test_wrong_appearance_is_corrected() {
        let appearance_of = |background: &str, declared| {
            let colors =
                HashMap::from_iter([("editor.background".to_string(), background.to_string())]);
            appearance(&colors, Some(declared))
        };
        use AppearanceContent::{Dark, Light};
        assert_eq!(appearance_of("#000000", Light), Dark);
        assert_eq!(appearance_of("#f5f8fc", Dark), Light);
        assert_eq!(appearance_of("#808080", Light), Light);
        assert_eq!(appearance_of("#808080", Dark), Dark);
        assert_eq!(appearance(&HashMap::default(), Some(Light)), Light);
        assert_eq!(appearance(&HashMap::default(), None), Dark);
    }

    #[test]
    fn test_unreadable_text_is_replaced() {
        let theme = VsCodeTheme {
            colors: HashMap::from_iter([
                ("sideBar.background".to_string(), "#202020".to_string()),
                ("foreground".to_string(), "#404040".to_string()),
                ("editor.foreground".to_string(), "#dddddd".to_string()),
            ]),
            ..Default::default()
        };
        let colors = convert(theme, "Test".to_string(), AppearanceContent::Dark)
            .style
            .colors;
        assert_eq!(colors.text, Some("#ddddddff".into()));
    }

    #[test]
    fn test_status_backgrounds_leave_text_readable() {
        for appearance in [AppearanceContent::Light, AppearanceContent::Dark] {
            let status = convert(VsCodeTheme::default(), "Test".to_string(), appearance)
                .style
                .status;
            for background in [
                status.info_background,
                status.success_background,
                status.warning_background,
                status.error_background,
            ] {
                let background = background.map(String::from).unwrap();
                assert!(background.ends_with("1a"), "{background} is not a tint");
            }
        }
    }

    #[test]
    fn test_colors_keep_their_exact_value() {
        for color in [
            "#011627ff",
            "#c792eaff",
            "#5f7e9780",
            "#fdf6e3ff",
            "#637777ff",
        ] {
            let converted = to_theme_color(try_parse_color(color).unwrap());
            assert_eq!(String::from(converted), color);
        }
    }

    #[test]
    fn test_transparent_panels_become_opaque() {
        let theme = VsCodeTheme {
            colors: HashMap::from_iter([
                ("editor.background".to_string(), "#000000".to_string()),
                ("sideBar.background".to_string(), "#ffffff80".to_string()),
            ]),
            ..Default::default()
        };
        let colors = convert(theme, "Test".to_string(), AppearanceContent::Dark)
            .style
            .colors;
        let background = colors.panel_background.map(String::from);
        assert!(background.is_some_and(|color| color.ends_with("ff") && color != "#ffffffff"));
    }
}

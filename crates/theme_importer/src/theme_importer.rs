//! Converts Visual Studio Code color themes into themes of this app.

mod converter;
pub mod open_vsx;
mod syntax;

use anyhow::{Context as _, Result, bail};
use collections::HashMap;
use fs::Fs;
use futures::{FutureExt as _, future::BoxFuture};
use serde::Deserialize;
use serde_json::Value;
use std::path::{Path, PathBuf};
use theme::AppearanceContent;
use theme_settings::ThemeContent;

use crate::syntax::VsCodeTokenColor;

/// Reads a file of an extension, from the disk or from the store.
type ReadFile<'a> = dyn Fn(PathBuf) -> BoxFuture<'a, Result<String>> + Send + Sync + 'a;

/// Themes include at most two or three others. The limit stops themes that include each other.
const MAX_INCLUDED_THEMES: usize = 16;

#[derive(Default)]
struct VsCodeTheme {
    name: Option<String>,
    appearance: Option<AppearanceContent>,
    colors: HashMap<String, String>,
    token_colors: Vec<VsCodeTokenColor>,
}

#[derive(Deserialize)]
struct ThemeFile {
    name: Option<String>,
    #[serde(rename = "type")]
    kind: Option<String>,
    include: Option<String>,
    #[serde(default)]
    colors: HashMap<String, Value>,
    #[serde(rename = "tokenColors")]
    token_colors: Option<Value>,
}

/// Reads the VS Code theme at the given path, and the themes it includes, and converts it.
pub async fn import_theme(fs: &dyn Fs, path: &Path) -> Result<ThemeContent> {
    let theme = load_theme(path, &|path| async move { fs.load(&path).await }.boxed()).await?;
    convert_theme(theme, path, None, None)
}

/// The name and the appearance come from the extension of the theme, if there is one.
fn convert_theme(
    theme: VsCodeTheme,
    path: &Path,
    name: Option<String>,
    appearance: Option<AppearanceContent>,
) -> Result<ThemeContent> {
    if theme.colors.is_empty() && theme.token_colors.is_empty() {
        bail!(
            "{} has no colors, so it isn't a VS Code theme",
            path.display()
        );
    }

    let name = [name, theme.name.clone()]
        .into_iter()
        .flatten()
        .map(|name| name.trim().to_string())
        .find(|name| !name.is_empty())
        .or_else(|| Some(path.file_stem()?.to_string_lossy().into_owned()))
        .context("the theme has no name")?;
    let appearance = converter::appearance(&theme.colors, appearance.or(theme.appearance));
    Ok(converter::convert(theme, name, appearance))
}

async fn load_theme(path: &Path, read: &ReadFile<'_>) -> Result<VsCodeTheme> {
    let mut files = Vec::new();
    let mut next_path = Some(path.to_path_buf());
    while let Some(path) = next_path.take() {
        if files.len() == MAX_INCLUDED_THEMES {
            bail!("the theme includes too many other themes");
        }
        let text = read(path.clone())
            .await
            .with_context(|| format!("reading {}", path.display()))?;
        if text.trim_start().starts_with("<?xml") {
            bail!("the theme is in the old TextMate format, which can't be imported");
        }
        let file = parse_theme_file(&text)
            .with_context(|| format!("{} isn't a VS Code theme", path.display()))?;
        next_path = file
            .include
            .as_deref()
            .map(|include| resolve_path(path.parent().unwrap_or(Path::new("")), include));
        files.push(file);
    }

    let mut theme = VsCodeTheme::default();
    // The included themes come first, so that a theme overrides what it includes.
    for file in files.into_iter().rev() {
        theme.name = file.name;
        theme.appearance = file
            .kind
            .as_deref()
            .and_then(parse_appearance)
            .or(theme.appearance);
        for (key, value) in file.colors {
            // Themes set a color to null, or to an empty text, to get the default of VS Code.
            match value {
                Value::String(color) if !color.is_empty() => {
                    theme.colors.insert(key, color);
                }
                _ => {
                    theme.colors.remove(&key);
                }
            }
        }
        match file.token_colors {
            Some(Value::Array(token_colors)) => {
                for token_color in token_colors {
                    match serde_json::from_value(token_color) {
                        Ok(token_color) => theme.token_colors.push(token_color),
                        Err(error) => log::warn!("skipping a token color of the theme: {error}"),
                    }
                }
            }
            Some(Value::String(_)) => {
                bail!("the theme keeps its colors in a TextMate file, which can't be imported")
            }
            _ => {}
        }
    }
    Ok(theme)
}

fn parse_theme_file(text: &str) -> Result<ThemeFile> {
    // Going through `Value` allows a key to be there twice, which happens in real themes.
    let value: Value = serde_json_lenient::from_str(text.trim_start_matches('\u{feff}'))?;
    Ok(serde_json::from_value(value)?)
}

fn parse_appearance(kind: &str) -> Option<AppearanceContent> {
    match kind {
        "light" | "vs" | "hcLight" | "hc-light" => Some(AppearanceContent::Light),
        "dark" | "vs-dark" | "hc" | "hcDark" | "hc-black" => Some(AppearanceContent::Dark),
        _ => None,
    }
}

/// Resolves the relative paths with forward slashes that extensions use on every platform.
fn resolve_path(directory: &Path, relative_path: &str) -> PathBuf {
    let mut path = directory.to_path_buf();
    for component in relative_path.split(['/', '\\']) {
        match component {
            "" | "." => {}
            ".." => {
                path.pop();
            }
            component => path.push(component),
        }
    }
    path
}

#[cfg(test)]
mod tests {
    use super::*;
    use fs::FakeFs;
    use gpui::TestAppContext;
    use serde_json::json;
    use theme_settings::ThemeFamilyContent;
    use util::path;

    fn color(color: &Option<settings::ThemeColor>) -> &str {
        color.as_ref().map_or("", |color| color.as_ref())
    }

    #[gpui::test]
    async fn test_import_theme_with_include_and_comments(cx: &mut TestAppContext) {
        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(
            path!("/extension"),
            json!({
                "base.json": r##"{
                    "name": "Base",
                    "type": "dark",
                    "colors": { "editor.background": "#000000", "sideBar.background": "#111111" },
                    "tokenColors": [
                        { "settings": { "foreground": "#eeeeee" } },
                        { "scope": "comment", "settings": { "foreground": "#010101" } },
                        { "scope": ["keyword", "storage"], "settings": { "foreground": "#020202" } }
                    ]
                }"##,
                "themes": {
                    "child.json": r##"{
                        // Comments and trailing commas are allowed.
                        "name": "Child",
                        "include": "../base.json",
                        "colors": {
                            "editor.background": "#222222",
                            "sideBar.background": null,
                            "editor.selectionBackground": "#333333",
                        },
                        "tokenColors": [
                            { "scope": "comment", "settings": { "foreground": "#030303" } },
                            { "scope": "comment, string.quoted", "settings": { "fontStyle": "italic" } },
                        ],
                    }"##,
                },
            }),
        )
        .await;

        let theme = import_theme(
            fs.as_ref(),
            Path::new(path!("/extension/themes/child.json")),
        )
        .await
        .unwrap();

        assert_eq!(theme.name, "Child");
        assert_eq!(theme.appearance, AppearanceContent::Dark);
        assert_eq!(color(&theme.style.colors.editor_background), "#222222ff");
        // The default of VS Code, not the one of the included theme.
        assert_eq!(color(&theme.style.colors.panel_background), "#252526ff");
        assert_eq!(color(&theme.style.players[0].selection), "#333333ff");

        let comment = &theme.style.syntax["comment"];
        assert_eq!(color(&comment.color), "#030303ff");
        assert_eq!(comment.font_style, Some(settings::FontStyleContent::Italic));
        assert_eq!(color(&theme.style.syntax["keyword"].color), "#020202ff");
    }

    #[gpui::test]
    async fn test_imported_theme_can_be_loaded(cx: &mut TestAppContext) {
        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(
            path!("/themes"),
            json!({ "light.json": r##"{
                "colors": { "editor.background": "#fafafa", "editor.foreground": "#222" }
            }"## }),
        )
        .await;

        let theme = import_theme(fs.as_ref(), Path::new(path!("/themes/light.json")))
            .await
            .unwrap();
        assert_eq!(theme.name, "light");
        assert_eq!(theme.appearance, AppearanceContent::Light);

        let family = ThemeFamilyContent {
            name: theme.name.clone(),
            author: String::new(),
            themes: vec![theme],
        };
        let bytes = serde_json::to_vec(&family).unwrap();
        let family = theme_settings::deserialize_user_theme(&bytes).unwrap();
        let theme = theme_settings::refine_theme(&family.themes[0]);
        assert_eq!(
            theme.styles.colors.editor_background,
            theme::try_parse_color("#fafafaff").unwrap()
        );
        assert_eq!(
            theme.styles.colors.editor_foreground,
            theme::try_parse_color("#222222ff").unwrap()
        );
    }

    #[gpui::test]
    async fn test_import_reports_files_that_are_not_themes(cx: &mut TestAppContext) {
        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(
            path!("/themes"),
            json!({
                "empty.json": "{}",
                "broken.json": "not json",
                "textmate.json": r##"{ "colors": { "foreground": "#fff" }, "tokenColors": "./a.tmTheme" }"##,
                "old.tmTheme": "<?xml version=\"1.0\"?><plist></plist>",
                "loop.json": r#"{ "include": "./loop.json" }"#,
            }),
        )
        .await;

        for (file, message) in [
            ("empty.json", "has no colors"),
            ("broken.json", "isn't a VS Code theme"),
            ("textmate.json", "TextMate"),
            ("old.tmTheme", "TextMate"),
            ("loop.json", "too many"),
            ("missing.json", "reading"),
        ] {
            let path = Path::new(path!("/themes")).join(file);
            let error = import_theme(fs.as_ref(), &path)
                .await
                .unwrap_err()
                .to_string();
            assert!(error.contains(message), "{file}: {error}");
        }
    }
}

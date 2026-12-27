//! Finds color themes for VS Code on Open VSX, the store that any editor can use, and
//! downloads them. Only the files with the colors are downloaded, never code.

use anyhow::{Context as _, Result, bail};
use futures::{AsyncReadExt as _, FutureExt as _, StreamExt as _, stream};
use http_client::{AsyncBody, HttpClient};
use serde::Deserialize;
use serde_json::{Map, Value};
use std::collections::HashSet;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use theme_settings::ThemeContent;
use url::Url;
use util::ResultExt as _;

use crate::{convert_theme, load_theme, parse_appearance, resolve_path};

const OPEN_VSX_URL: &str = "https://open-vsx.org";
/// The extensions that come with VS Code. The store lists them but doesn't serve their files.
const BUILT_IN_NAMESPACE: &str = "vscode";
const MAX_SEARCH_RESULTS: usize = 50;
/// Real themes are much smaller. This keeps a broken one from filling the memory.
const MAX_FILE_SIZE: u64 = 8 * 1024 * 1024;
const MAX_CONCURRENT_DOWNLOADS: usize = 6;

/// An extension in the "Themes" category of Open VSX.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OpenVsxExtension {
    pub namespace: String,
    pub name: String,
    pub version: String,
    #[serde(default)]
    display_name: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub download_count: u64,
    #[serde(default)]
    deprecated: bool,
}

impl OpenVsxExtension {
    pub fn id(&self) -> String {
        format!("{}.{}", self.namespace, self.name).to_lowercase()
    }

    pub fn title(&self) -> &str {
        self.display_name
            .as_deref()
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .unwrap_or(&self.name)
    }

    /// Icon themes are in the same category, and the search doesn't tell them apart.
    fn is_icon_theme(&self) -> bool {
        [self.title(), &self.name]
            .iter()
            .any(|name| name.to_lowercase().contains("icon"))
    }
}

#[derive(Deserialize)]
struct SearchResponse {
    #[serde(default)]
    extensions: Vec<Value>,
}

#[derive(Default, Deserialize)]
struct PackageJson {
    #[serde(default)]
    contributes: Contributions,
}

#[derive(Default, Deserialize)]
struct Contributions {
    #[serde(default)]
    themes: Vec<ThemeContribution>,
}

#[derive(Deserialize)]
struct ThemeContribution {
    id: Option<String>,
    label: Option<String>,
    #[serde(rename = "uiTheme")]
    ui_theme: Option<String>,
    path: String,
}

/// Returns the most popular themes if there is nothing to search for.
pub async fn search(http_client: &dyn HttpClient, query: &str) -> Result<Vec<OpenVsxExtension>> {
    let query = query.trim();
    let mut url = Url::parse(OPEN_VSX_URL)?.join("/api/-/search")?;
    url.query_pairs_mut()
        .append_pair("category", "Themes")
        .append_pair("size", &MAX_SEARCH_RESULTS.to_string());
    if query.is_empty() {
        url.query_pairs_mut()
            .append_pair("sortBy", "downloadCount")
            .append_pair("sortOrder", "desc");
    } else {
        url.query_pairs_mut().append_pair("query", query);
    }

    let response: SearchResponse = serde_json::from_str(&download(http_client, url).await?)
        .context("reading the search results of Open VSX")?;
    let mut extensions = response
        .extensions
        .into_iter()
        .filter_map(|extension| serde_json::from_value::<OpenVsxExtension>(extension).log_err())
        .filter(|extension| {
            !extension.deprecated
                && !extension.is_icon_theme()
                && extension.namespace != BUILT_IN_NAMESPACE
        })
        .collect::<Vec<_>>();
    rank(&mut extensions, query);
    Ok(extensions)
}

/// Open VSX also finds what is only a little similar, and can put the original theme below
/// its copies. The themes with the searched name come first, the most popular one on top.
fn rank(extensions: &mut [OpenVsxExtension], query: &str) {
    let query = query.to_lowercase();
    let words = query.split_whitespace().collect::<Vec<_>>();
    if words.is_empty() {
        return;
    }
    extensions.sort_by_cached_key(|extension| {
        let name = format!("{} {}", extension.title(), extension.id()).to_lowercase();
        if words.iter().all(|word| name.contains(word)) {
            (false, std::cmp::Reverse(extension.download_count))
        } else {
            // The sort is stable, so these stay in the order of Open VSX.
            (true, std::cmp::Reverse(0))
        }
    });
}

/// Downloads and converts all color themes of an extension.
pub async fn download_themes(
    http_client: Arc<dyn HttpClient>,
    extension: &OpenVsxExtension,
) -> Result<Vec<ThemeContent>> {
    let read = |path: PathBuf| {
        let url = file_url(extension, &path);
        let http_client = http_client.clone();
        async move { download(http_client.as_ref(), url?).await }.boxed()
    };

    let package = read("package.json".into()).await?;
    let package: PackageJson = serde_json_lenient::from_str(&package)
        .with_context(|| format!("reading the description of {}", extension.title()))?;
    let contributions = package.contributes.themes;
    if contributions.is_empty() {
        bail!("{} has no color themes", extension.title());
    }

    let is_translated = |theme: &ThemeContribution| {
        theme
            .label
            .as_ref()
            .is_some_and(|label| label.starts_with('%'))
    };
    let translations = if contributions.iter().any(is_translated) {
        read("package.nls.json".into())
            .await
            .and_then(|text| Ok(serde_json_lenient::from_str::<Map<String, Value>>(&text)?))
            .log_err()
            .unwrap_or_default()
    } else {
        Map::default()
    };

    let theme_count = contributions.len();
    let results = stream::iter(contributions.into_iter().map(|theme| {
        let name = theme
            .label
            .as_deref()
            .and_then(|label| translate(label, &translations))
            .or(theme.id);
        let appearance = theme.ui_theme.as_deref().and_then(parse_appearance);
        let path = resolve_path(Path::new(""), &theme.path);
        let read = &read;
        async move {
            let theme = load_theme(&path, read).await?;
            convert_theme(theme, &path, name, appearance)
        }
    }))
    .buffered(MAX_CONCURRENT_DOWNLOADS)
    .collect::<Vec<_>>()
    .await;

    let mut themes = Vec::new();
    let mut names = HashSet::new();
    let mut first_error = None;
    for result in results {
        match result {
            // Some extensions list a theme twice.
            Ok(theme) => {
                if names.insert(theme.name.clone()) {
                    themes.push(theme);
                }
            }
            Err(error) => {
                log::warn!("skipping a theme of {}: {error:#}", extension.title());
                first_error.get_or_insert(error);
            }
        }
    }
    match first_error {
        Some(error) if themes.is_empty() => Err(error),
        Some(_) => {
            log::warn!(
                "installing {} of the {theme_count} themes of {}",
                themes.len(),
                extension.title()
            );
            Ok(themes)
        }
        None => Ok(themes),
    }
}

/// Texts like `%themeLabel%` stand for one in `package.nls.json`.
fn translate(text: &str, translations: &Map<String, Value>) -> Option<String> {
    let Some(key) = text
        .strip_prefix('%')
        .and_then(|text| text.strip_suffix('%'))
    else {
        return Some(text.to_string());
    };
    let translation = translations.get(key)?;
    translation
        .as_str()
        .or_else(|| translation.get("message")?.as_str())
        .map(str::to_string)
}

fn file_url(extension: &OpenVsxExtension, path: &Path) -> Result<Url> {
    let mut url = Url::parse(OPEN_VSX_URL)?;
    {
        let Ok(mut segments) = url.path_segments_mut() else {
            bail!("the address of Open VSX can't have a path");
        };
        segments.extend(["vscode", "unpkg"]).extend([
            &extension.namespace,
            &extension.name,
            &extension.version,
        ]);
        segments.push("extension");
        for component in path.components() {
            if let Component::Normal(component) = component {
                segments.push(&component.to_string_lossy());
            }
        }
    }
    Ok(url)
}

async fn download(http_client: &dyn HttpClient, url: Url) -> Result<String> {
    let mut response = http_client
        .get(url.as_str(), AsyncBody::empty(), true)
        .await
        .with_context(|| format!("downloading {url}"))?;
    if !response.status().is_success() {
        bail!("downloading {url}: status {}", response.status().as_u16());
    }
    let mut body = Vec::new();
    response
        .body_mut()
        .take(MAX_FILE_SIZE + 1)
        .read_to_end(&mut body)
        .await
        .with_context(|| format!("downloading {url}"))?;
    if body.len() as u64 > MAX_FILE_SIZE {
        bail!("{url} is too large");
    }
    String::from_utf8(body).with_context(|| format!("{url} isn't a text"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use http_client::{FakeHttpClient, Response};
    use serde_json::json;
    use theme::AppearanceContent;

    fn extension(name: &str, title: &str, download_count: u64) -> OpenVsxExtension {
        OpenVsxExtension {
            namespace: "Someone".to_string(),
            name: name.to_string(),
            version: "1.0.0".to_string(),
            display_name: Some(title.to_string()),
            description: None,
            download_count,
            deprecated: false,
        }
    }

    fn serve(files: Vec<(&'static str, String)>) -> Arc<dyn HttpClient> {
        FakeHttpClient::create(move |request| {
            let path = request.uri().path().to_string();
            let body = files
                .iter()
                .find_map(|(file, text)| (*file == path).then(|| text.clone()));
            async move {
                Ok(match body {
                    Some(body) => Response::builder().status(200).body(body.into())?,
                    None => Response::builder().status(404).body(Default::default())?,
                })
            }
        })
    }

    #[test]
    fn test_rank() {
        let mut extensions = vec![
            extension("copy", "Dracula Copy", 5),
            extension("other", "Vampire", 900),
            extension("another", "Bats", 1000),
            extension("theme-dracula", "Official", 500),
        ];
        rank(&mut extensions, " Dracula ");
        let titles = extensions.iter().map(|extension| extension.title());
        assert_eq!(
            titles.collect::<Vec<_>>(),
            ["Official", "Dracula Copy", "Vampire", "Bats"]
        );
    }

    #[test]
    fn test_file_url_stays_inside_of_the_extension() {
        let extension = extension("owl", "Owl", 0);
        let url = |path: &str| {
            file_url(&extension, &resolve_path(Path::new(""), path))
                .unwrap()
                .to_string()
        };
        let base = "https://open-vsx.org/vscode/unpkg/Someone/owl/1.0.0/extension";
        assert_eq!(
            url("./themes/Night Owl #1.json"),
            format!("{base}/themes/Night%20Owl%20%231.json")
        );
        assert_eq!(url("../../../a.json"), format!("{base}/a.json"));
    }

    #[gpui::test]
    async fn test_search_leaves_out_what_cannot_be_installed() {
        let result = |namespace: &str, name: &str, deprecated: bool| {
            json!({
                "namespace": namespace, "name": name, "version": "1.0.0",
                "deprecated": deprecated, "downloadCount": 3,
            })
        };
        let http_client = serve(vec![(
            "/api/-/search",
            json!({ "extensions": [
                result("someone", "owl-icons", false), result("someone", "old-owl", true),
                { "name": "broken" }, result("vscode", "built-in-owl", false),
                result("someone", "owl", false),
            ]})
            .to_string(),
        )]);

        let extensions = search(http_client.as_ref(), "owl").await.unwrap();
        let names = extensions.iter().map(|extension| extension.title());
        assert_eq!(names.collect::<Vec<_>>(), ["owl"]);

        assert!(search(serve(Vec::new()).as_ref(), "").await.is_err());
    }

    #[gpui::test]
    async fn test_download_themes() {
        let package = json!({ "contributes": { "themes": [
            { "label": "%owl%", "uiTheme": "vs", "path": "./themes/owl.json" },
            { "label": "Night Owl", "uiTheme": "vs-dark", "path": "themes/night owl.json" },
            { "label": "Night Owl", "uiTheme": "vs-dark", "path": "themes/night owl.json" },
            { "label": "Gone", "uiTheme": "vs-dark", "path": "./themes/gone.json" },
        ]}});
        let base = r##"{ "colors": { "editor.background": "#123456" } }"##;
        let http_client = serve(vec![
            (
                "/vscode/unpkg/Someone/owl/1.0.0/extension/package.json",
                package.to_string(),
            ),
            (
                "/vscode/unpkg/Someone/owl/1.0.0/extension/package.nls.json",
                json!({ "owl": { "message": "Snowy Owl" } }).to_string(),
            ),
            (
                "/vscode/unpkg/Someone/owl/1.0.0/extension/themes/owl.json",
                r##"{ "colors": { "editor.background": "#fedcba" } }"##.to_string(),
            ),
            (
                "/vscode/unpkg/Someone/owl/1.0.0/extension/themes/night%20owl.json",
                r#"{ "include": "../base/dark.json" }"#.to_string(),
            ),
            (
                "/vscode/unpkg/Someone/owl/1.0.0/extension/base/dark.json",
                base.to_string(),
            ),
        ]);

        let themes = download_themes(http_client.clone(), &extension("owl", "Owl", 0))
            .await
            .unwrap();
        let themes = themes
            .iter()
            .map(|theme| {
                let background = theme.style.colors.editor_background.clone();
                (
                    theme.name.as_str(),
                    theme.appearance,
                    background.map(String::from).unwrap_or_default(),
                )
            })
            .collect::<Vec<_>>();
        assert_eq!(
            themes,
            [
                (
                    "Snowy Owl",
                    AppearanceContent::Light,
                    "#fedcbaff".to_string()
                ),
                (
                    "Night Owl",
                    AppearanceContent::Dark,
                    "#123456ff".to_string()
                ),
            ]
        );

        let error = download_themes(http_client, &extension("missing", "Missing", 0))
            .await
            .unwrap_err();
        assert!(error.to_string().contains("404"), "{error}");
    }

    #[gpui::test]
    async fn test_download_themes_of_extension_without_themes() {
        let http_client = serve(vec![(
            "/vscode/unpkg/Someone/owl/1.0.0/extension/package.json",
            "{}".to_string(),
        )]);
        let error = download_themes(http_client, &extension("owl", "Owl", 0))
            .await
            .unwrap_err();
        assert_eq!(error.to_string(), "Owl has no color themes");
    }
}

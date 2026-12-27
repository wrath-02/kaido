use std::sync::Arc;

use anyhow::{Context as _, Result, bail};
use cloud_api_types::{ExtensionMetadata, ExtensionProvides};
use extension_host::{ExtensionManifest, ExtensionStore};
use futures::AsyncReadExt as _;
use git::GitHostingProviderRegistry;
use gpui::{
    App, ClipboardItem, Context, Entity, EventEmitter, FocusHandle, Focusable, ImageSource, Render,
    ScrollHandle, Subscription, Task, Window,
};
use http_client::{AsyncBody, HttpClient, StatusCode};
use markdown::{Markdown, MarkdownElement, MarkdownFont, MarkdownOptions, MarkdownStyle};
use ui::{
    Chip, CommonAnimationExt, Divider, ToggleButtonGroup, ToggleButtonGroupStyle,
    ToggleButtonSimple, Tooltip, WithScrollbar, prelude::*, utils::format_number_with_commas,
};
use url::Url;
use util::ResultExt as _;
use workspace::{
    Workspace,
    item::{Item, ItemEvent},
};

use crate::components::{ExtensionCard, provided_feature_labels};
use crate::repository_icon;

const README_NAMES: &[&str] = &["README.md", "readme.md", "Readme.md", "README.markdown"];
const CHANGELOG_NAMES: &[&str] = &["CHANGELOG.md", "changelog.md", "Changelog.md", "CHANGES.md"];

#[derive(Clone, Copy, PartialEq, Eq)]
enum DocumentKind {
    Readme,
    Changelog,
}

impl DocumentKind {
    fn file_names(self) -> &'static [&'static str] {
        match self {
            Self::Readme => README_NAMES,
            Self::Changelog => CHANGELOG_NAMES,
        }
    }
}

enum Document {
    NotRequested,
    Loading(#[expect(unused, reason = "dropping the task cancels it")] Task<()>),
    Loaded {
        markdown: Entity<Markdown>,
        location: RepositoryFolder,
    },
    Missing,
    Failed,
}

/// A page about one extension, with the README and the changelog of its repository.
pub struct ExtensionDetailsPage {
    extension_id: Arc<str>,
    extension_store: Entity<ExtensionStore>,
    provider_registry: Arc<GitHostingProviderRegistry>,
    /// The published extension. It is missing while it loads, without a connection,
    /// and for extensions that were never published.
    metadata: Option<ExtensionMetadata>,
    /// Kept so that the page still has something to show after uninstalling.
    manifest: Option<Arc<ExtensionManifest>>,
    selected_document: DocumentKind,
    readme: Document,
    changelog: Document,
    focus_handle: FocusHandle,
    scroll_handle: ScrollHandle,
    _fetch_metadata: Option<Task<()>>,
    _subscription: Subscription,
}

impl ExtensionDetailsPage {
    pub fn open(
        extension_id: Arc<str>,
        metadata: Option<ExtensionMetadata>,
        workspace: &mut Workspace,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) {
        let existing = workspace
            .active_pane()
            .read(cx)
            .items()
            .filter_map(|item| item.downcast::<Self>())
            .find(|page| page.read(cx).extension_id == extension_id);
        if let Some(existing) = existing {
            workspace.activate_item(&existing, true, true, window, cx);
            return;
        }

        let page = cx.new(|cx| Self::new(extension_id, metadata, cx));
        workspace.add_item_to_active_pane(Box::new(page), None, true, window, cx);
    }

    fn new(
        extension_id: Arc<str>,
        metadata: Option<ExtensionMetadata>,
        cx: &mut Context<Self>,
    ) -> Self {
        let extension_store = ExtensionStore::global(cx);
        let manifest = extension_store
            .read(cx)
            .extension_manifest_for_id(&extension_id)
            .cloned();
        let is_dev = extension_store.read(cx).is_dev_extension(&extension_id);
        let subscription = cx.observe(&extension_store, |this: &mut Self, store, cx| {
            if let Some(manifest) = store
                .read(cx)
                .extension_manifest_for_id(&this.extension_id)
                .cloned()
            {
                this.manifest = Some(manifest);
            }
            cx.notify();
        });

        let mut this = Self {
            extension_id,
            extension_store,
            provider_registry: GitHostingProviderRegistry::default_global(cx),
            metadata,
            manifest,
            selected_document: DocumentKind::Readme,
            readme: Document::NotRequested,
            changelog: Document::NotRequested,
            focus_handle: cx.focus_handle(),
            scroll_handle: ScrollHandle::new(),
            _fetch_metadata: None,
            _subscription: subscription,
        };
        if this.metadata.is_none() && !is_dev {
            this.fetch_metadata(cx);
        }
        this.load_selected_document(cx);
        this
    }

    fn fetch_metadata(&mut self, cx: &mut Context<Self>) {
        let versions = self.extension_store.update(cx, |store, cx| {
            store.fetch_extension_versions(&self.extension_id, cx)
        });
        self._fetch_metadata = Some(cx.spawn(async move |this, cx| {
            let latest = versions
                .await
                .log_err()
                .and_then(|versions| versions.into_iter().max_by_key(|it| it.published_at));
            this.update(cx, |this, cx| {
                this.metadata = latest;
                cx.notify();
            })
            .log_err();
        }));
    }

    fn name(&self) -> SharedString {
        match (&self.metadata, &self.manifest) {
            (Some(metadata), _) => metadata.manifest.name.clone().into(),
            (None, Some(manifest)) => manifest.name.clone().into(),
            (None, None) => self.extension_id.clone().into(),
        }
    }

    fn repository_url(&self) -> Option<SharedString> {
        self.metadata
            .as_ref()
            .map(|metadata| metadata.manifest.repository.clone())
            .or_else(|| self.manifest.as_ref()?.repository.clone())
            .filter(|url| !url.is_empty())
            .map(Into::into)
    }

    fn document(&self, kind: DocumentKind) -> &Document {
        match kind {
            DocumentKind::Readme => &self.readme,
            DocumentKind::Changelog => &self.changelog,
        }
    }

    fn set_document(&mut self, kind: DocumentKind, document: Document) {
        match kind {
            DocumentKind::Readme => self.readme = document,
            DocumentKind::Changelog => self.changelog = document,
        }
    }

    fn select_document(&mut self, kind: DocumentKind, cx: &mut Context<Self>) {
        self.selected_document = kind;
        self.scroll_handle.set_offset(gpui::point(px(0.), px(0.)));
        self.load_selected_document(cx);
        cx.notify();
    }

    fn load_selected_document(&mut self, cx: &mut Context<Self>) {
        let kind = self.selected_document;
        if !matches!(
            self.document(kind),
            Document::NotRequested | Document::Failed
        ) {
            return;
        }

        let folders = self
            .repository_url()
            .map(|url| RepositoryFolder::candidates(&url, &self.extension_id))
            .unwrap_or_default();
        let http_client = cx.http_client();
        let task = cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    fetch_document(http_client.as_ref(), folders, kind.file_names()).await
                })
                .await;
            this.update(cx, |this, cx| {
                let document = match result {
                    Ok(Some((text, location))) => Document::Loaded {
                        markdown: cx.new(|cx| {
                            Markdown::new_with_options(
                                text.into(),
                                None,
                                None,
                                MarkdownOptions {
                                    parse_html: true,
                                    parse_heading_slugs: true,
                                    ..Default::default()
                                },
                                cx,
                            )
                        }),
                        location,
                    },
                    Ok(None) => Document::Missing,
                    Err(error) => {
                        log::error!("failed to load the details of an extension: {error:#}");
                        Document::Failed
                    }
                };
                this.set_document(kind, document);
                cx.notify();
            })
            .log_err();
        });
        self.set_document(kind, Document::Loading(task));
    }

    fn card(&self, cx: &App) -> Option<ExtensionCard> {
        let store = self.extension_store.read(cx);
        if store.is_dev_extension(&self.extension_id) {
            Some(ExtensionCard::for_dev(self.manifest.clone()?, store))
        } else if let Some(metadata) = &self.metadata {
            Some(ExtensionCard::for_remote(metadata, store, cx))
        } else {
            store
                .installed_extensions()
                .contains_key(&self.extension_id)
                .then(|| self.manifest.clone())
                .flatten()
                .map(|manifest| ExtensionCard::for_installed(manifest, store))
        }
    }

    fn render_header(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let store = self.extension_store.read(cx);
        let installed = store.installed_extensions().get(&self.extension_id);
        let installed_version = installed.map(|extension| extension.manifest.version.clone());
        let themes = store
            .extension_themes(&self.extension_id)
            .map(|name| name.to_string())
            .collect::<Vec<_>>();

        let (version, description, authors) = match (&self.metadata, &self.manifest) {
            (Some(metadata), _) => (
                Some(metadata.manifest.version.clone()),
                metadata.manifest.description.clone(),
                metadata.manifest.authors.join(", "),
            ),
            (None, Some(manifest)) => (
                Some(manifest.version.clone()),
                manifest.description.clone(),
                manifest.authors.join(", "),
            ),
            (None, None) => (None, None, String::new()),
        };
        let provides = match (&self.metadata, &self.manifest) {
            (Some(metadata), _) => metadata.manifest.provides.iter().copied().collect(),
            (None, Some(manifest)) => manifest.provides().into_iter().collect(),
            (None, None) => Vec::<ExtensionProvides>::new(),
        };
        let other_installed_version = installed_version
            .as_ref()
            .filter(|installed_version| version.as_ref() != Some(*installed_version))
            .map(|installed_version| format!("v{installed_version} installed"));
        let is_up_to_date = installed_version.is_some() && other_installed_version.is_none();
        let extension_id = SharedString::from(self.extension_id.clone());

        v_flex()
            .w_full()
            .gap_2()
            .child(
                h_flex()
                    .w_full()
                    .flex_wrap()
                    .justify_between()
                    .gap_2()
                    .child(
                        h_flex()
                            .min_w_0()
                            .flex_wrap()
                            .gap_2()
                            .child(Headline::new(self.name()).size(HeadlineSize::Large))
                            .children(version.map(|version| {
                                Label::new(format!("v{version}")).color(Color::Muted)
                            }))
                            .children(
                                other_installed_version
                                    .map(|text| Label::new(text).color(Color::Accent)),
                            )
                            .when(is_up_to_date, |this| {
                                this.child(
                                    h_flex()
                                        .gap_1()
                                        .child(
                                            Icon::new(IconName::Check)
                                                .size(IconSize::Small)
                                                .color(Color::Success),
                                        )
                                        .child(Label::new("Installed").color(Color::Muted)),
                                )
                            }),
                    )
                    .child(
                        h_flex()
                            .flex_shrink_0()
                            .gap_1()
                            .when(!themes.is_empty(), |this| {
                                this.child(
                                    Button::new("set-extension-theme", "Set Theme")
                                        .style(ButtonStyle::OutlinedGhost)
                                        .on_click(move |_, window, cx| {
                                            window.dispatch_action(
                                                Box::new(zed_actions::theme_selector::Toggle {
                                                    themes_filter: Some(themes.clone()),
                                                }),
                                                cx,
                                            );
                                        }),
                                )
                            })
                            .children(self.card(cx).into_iter().flat_map(ExtensionCard::actions)),
                    ),
            )
            .children(description.map(Label::new))
            .child(
                h_flex()
                    .w_full()
                    .flex_wrap()
                    .gap_x_4()
                    .gap_y_1()
                    .when(!authors.is_empty(), |this| {
                        this.child(detail(IconName::Person, authors))
                    })
                    .when_some(self.metadata.as_ref(), |this, metadata| {
                        this.child(detail(
                            IconName::Download,
                            format!(
                                "{} downloads",
                                format_number_with_commas(u128::from(metadata.download_count))
                            ),
                        ))
                        .child(detail(
                            IconName::Clock,
                            format!("Updated {}", metadata.published_at.format("%-d %B %Y")),
                        ))
                    })
                    .children(self.repository_url().map(|url| {
                        Button::new("extension-repository", "Repository")
                            .label_size(LabelSize::Small)
                            .start_icon(
                                Icon::new(repository_icon(&self.provider_registry, &url))
                                    .size(IconSize::Small)
                                    .color(Color::Muted),
                            )
                            .tooltip(Tooltip::text(url.clone()))
                            .on_click(move |_, _, cx| open_web_url(&url, cx))
                    }))
                    .child(
                        Button::new("copy-extension-id", extension_id.clone())
                            .label_size(LabelSize::Small)
                            .color(Color::Muted)
                            .tooltip(Tooltip::text("Copy Extension ID"))
                            .on_click(move |_, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(
                                    extension_id.to_string(),
                                ));
                            }),
                    ),
            )
            .child(
                h_flex()
                    .flex_wrap()
                    .gap_1()
                    .children(provided_feature_labels(provides).into_iter().map(Chip::new)),
            )
    }

    fn render_document(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let kind = self.selected_document;
        let message = match self.document(kind) {
            Document::Loaded { markdown, location } => {
                return render_markdown(markdown, location, window, cx).into_any_element();
            }
            Document::NotRequested | Document::Loading(_) => {
                return h_flex()
                    .gap_1p5()
                    .child(
                        Icon::new(IconName::LoadCircle)
                            .size(IconSize::Small)
                            .color(Color::Muted)
                            .with_rotate_animation(2),
                    )
                    .child(Label::new("Loading…").color(Color::Muted))
                    .into_any_element();
            }
            Document::Missing => match kind {
                DocumentKind::Readme => "This extension has no README.",
                DocumentKind::Changelog => "This extension has no changelog.",
            },
            Document::Failed => "Failed to load. Check your connection and try again.",
        };

        v_flex()
            .items_start()
            .gap_2()
            .child(Label::new(message).color(Color::Muted))
            .when(matches!(self.document(kind), Document::Failed), |this| {
                this.child(
                    Button::new("retry-extension-document", "Retry")
                        .style(ButtonStyle::Outlined)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.load_selected_document(cx);
                            cx.notify();
                        })),
                )
            })
            .into_any_element()
    }
}

fn detail(icon: IconName, text: impl Into<SharedString>) -> impl IntoElement {
    h_flex()
        .gap_1()
        .child(Icon::new(icon).size(IconSize::Small).color(Color::Muted))
        .child(
            Label::new(text.into())
                .size(LabelSize::Small)
                .color(Color::Muted),
        )
}

fn render_markdown(
    markdown: &Entity<Markdown>,
    location: &RepositoryFolder,
    window: &Window,
    cx: &App,
) -> MarkdownElement {
    MarkdownElement::new(
        markdown.clone(),
        MarkdownStyle::themed(MarkdownFont::Preview, window, cx),
    )
    .image_resolver({
        let location = location.clone();
        move |url, _| Some(ImageSource::from(location.image_url(url)?))
    })
    .on_url_click({
        let location = location.clone();
        let markdown = markdown.downgrade();
        move |url, _, cx| {
            if let Some(slug) = url.strip_prefix('#') {
                markdown
                    .update(cx, |markdown, cx| markdown.scroll_to_heading(slug, cx))
                    .log_err();
            } else if let Some(url) = location.link_url(&url) {
                open_web_url(&url, cx);
            }
        }
    })
}

/// The links come from the author of the extension, so they can only open web pages.
fn open_web_url(url: &str, cx: &mut App) {
    if url.starts_with("https://") || url.starts_with("http://") {
        cx.open_url(url);
    }
}

/// A folder of the repository of an extension, on the website and as plain files.
#[derive(Clone, Debug, PartialEq)]
struct RepositoryFolder {
    page_url: Url,
    raw_url: Url,
}

impl RepositoryFolder {
    /// The folders where the README can be, the best one first.
    fn candidates(repository_url: &str, extension_id: &str) -> Vec<Self> {
        let Some(url) = Url::parse(repository_url).log_err() else {
            return Vec::new();
        };
        let segments = url
            .path_segments()
            .into_iter()
            .flatten()
            .filter(|segment| !segment.is_empty())
            .collect::<Vec<_>>();
        let [owner, repository, rest @ ..] = segments.as_slice() else {
            return Vec::new();
        };
        let repository = repository.strip_suffix(".git").unwrap_or(repository);

        let (reference, folder) = match rest {
            ["tree" | "blob", reference, folder @ ..] => (*reference, folder.join("/")),
            ["-", "tree" | "blob", reference, folder @ ..] => (*reference, folder.join("/")),
            ["src", "branch", reference, folder @ ..] => (*reference, folder.join("/")),
            _ => ("HEAD", String::new()),
        };
        let folders = if owner.eq_ignore_ascii_case("zed-industries") && repository == "zed" {
            // Its own README is about the editor, not about the extension.
            vec![format!("extensions/{extension_id}")]
        } else if folder.is_empty() {
            vec![folder]
        } else {
            vec![folder, String::new()]
        };

        folders
            .into_iter()
            .filter_map(|folder| {
                let folder = if folder.is_empty() {
                    folder
                } else {
                    format!("{folder}/")
                };
                let path = format!("{owner}/{repository}");
                let (page_url, raw_url) = match url.host_str()? {
                    "github.com" | "www.github.com" => (
                        format!("https://github.com/{path}/blob/{reference}/{folder}"),
                        format!("https://raw.githubusercontent.com/{path}/{reference}/{folder}"),
                    ),
                    "gitlab.com" => (
                        format!("https://gitlab.com/{path}/-/blob/{reference}/{folder}"),
                        format!("https://gitlab.com/{path}/-/raw/{reference}/{folder}"),
                    ),
                    "codeberg.org" => (
                        format!("https://codeberg.org/{path}/src/{reference}/{folder}"),
                        format!("https://codeberg.org/{path}/raw/{reference}/{folder}"),
                    ),
                    _ => return None,
                };
                Some(Self {
                    page_url: Url::parse(&page_url).log_err()?,
                    raw_url: Url::parse(&raw_url).log_err()?,
                })
            })
            .collect()
    }

    fn link_url(&self, link: &str) -> Option<String> {
        Some(self.page_url.join(link).ok()?.to_string())
    }

    fn image_url(&self, link: &str) -> Option<SharedString> {
        let mut url = self.raw_url.join(link).ok()?;
        // These addresses are pages about the image, not the image.
        if url.host_str() == Some("github.com") && url.path().contains("/blob/") {
            url.set_path(&url.path().replacen("/blob/", "/raw/", 1));
        }
        matches!(url.scheme(), "https" | "http").then(|| url.to_string().into())
    }
}

/// Returns `None` if none of the folders has a file with one of the names.
async fn fetch_document(
    http_client: &dyn HttpClient,
    folders: Vec<RepositoryFolder>,
    file_names: &[&str],
) -> Result<Option<(String, RepositoryFolder)>> {
    for folder in folders {
        for file_name in file_names {
            let url = folder.raw_url.join(file_name)?;
            let mut response = http_client
                .get(url.as_str(), AsyncBody::empty(), true)
                .await
                .with_context(|| format!("fetching {url}"))?;
            if response.status() == StatusCode::NOT_FOUND {
                continue;
            }
            if !response.status().is_success() {
                bail!("fetching {url}: status {}", response.status().as_u16());
            }
            let mut body = Vec::new();
            response
                .body_mut()
                .read_to_end(&mut body)
                .await
                .with_context(|| format!("reading {url}"))?;
            return Ok(Some((String::from_utf8_lossy(&body).into_owned(), folder)));
        }
    }
    Ok(None)
}

impl Render for ExtensionDetailsPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let header = self.render_header(cx).into_any_element();
        let document = self.render_document(window, cx);

        div()
            .size_full()
            .bg(cx.theme().colors().editor_background)
            .track_focus(&self.focus_handle)
            .child(
                v_flex()
                    .id("extension-details")
                    .size_full()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll_handle)
                    .child(
                        v_flex()
                            .w_full()
                            .max_w(rems(60.))
                            .mx_auto()
                            .p_6()
                            .gap_4()
                            .child(header)
                            .child(
                                h_flex().child(
                                    ToggleButtonGroup::single_row(
                                        "extension-documents",
                                        [
                                            ToggleButtonSimple::new(
                                                "Details",
                                                cx.listener(|this, _, _, cx| {
                                                    this.select_document(DocumentKind::Readme, cx)
                                                }),
                                            ),
                                            ToggleButtonSimple::new(
                                                "Changelog",
                                                cx.listener(|this, _, _, cx| {
                                                    this.select_document(
                                                        DocumentKind::Changelog,
                                                        cx,
                                                    )
                                                }),
                                            ),
                                        ],
                                    )
                                    .style(ToggleButtonGroupStyle::Outlined)
                                    .auto_width()
                                    .selected_index(match self.selected_document {
                                        DocumentKind::Readme => 0,
                                        DocumentKind::Changelog => 1,
                                    }),
                                ),
                            )
                            .child(Divider::horizontal())
                            .child(document),
                    ),
            )
            .vertical_scrollbar_for(&self.scroll_handle, window, cx)
    }
}

impl EventEmitter<ItemEvent> for ExtensionDetailsPage {}

impl Focusable for ExtensionDetailsPage {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Item for ExtensionDetailsPage {
    type Event = ItemEvent;

    fn tab_content_text(&self, _detail: usize, _cx: &App) -> SharedString {
        self.name()
    }

    fn tab_icon(&self, _window: &Window, _cx: &App) -> Option<Icon> {
        Some(Icon::new(IconName::Blocks))
    }

    fn show_toolbar(&self) -> bool {
        false
    }

    fn to_item_events(event: &Self::Event, f: &mut dyn FnMut(ItemEvent)) {
        f(*event)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cloud_api_types::ExtensionApiManifest;
    use gpui::TestAppContext;
    use http_client::{FakeHttpClient, Response};
    use project::Project;
    use workspace::MultiWorkspace;

    #[gpui::test]
    async fn test_details_open_in_one_tab_for_each_extension(cx: &mut TestAppContext) {
        let app_state = crate::extension_suggestions::tests::init_test(cx);
        cx.update(|cx| {
            cx.set_http_client(FakeHttpClient::create(|request| async move {
                let (status, body) = match request.uri().path() {
                    "/someone/owl/HEAD/README.md" => (200, "# Owl\n\n![](a.png) [Docs](docs.md)"),
                    _ => (404, ""),
                };
                Ok(Response::builder().status(status).body(body.into())?)
            }));
        });
        let project = Project::test(app_state.fs.clone(), [], cx).await;
        let (multi_workspace, cx) =
            cx.add_window_view(|window, cx| MultiWorkspace::test_new(project, window, cx));
        let workspace =
            multi_workspace.read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone());
        let metadata = |id: &str| ExtensionMetadata {
            id: id.into(),
            manifest: ExtensionApiManifest {
                name: format!("The {id}"),
                version: "1.2.3".into(),
                description: Some("A theme.".to_string()),
                authors: vec!["Someone".to_string()],
                repository: format!("https://github.com/someone/{id}"),
                schema_version: Some(1),
                wasm_api_version: None,
                provides: [ExtensionProvides::Themes].into_iter().collect(),
            },
            published_at: Default::default(),
            download_count: 1234,
        };

        for id in ["owl", "cat", "owl"] {
            workspace.update_in(cx, |workspace, window, cx| {
                ExtensionDetailsPage::open(id.into(), Some(metadata(id)), workspace, window, cx);
            });
            cx.run_until_parked();
        }

        let pages = workspace.read_with(cx, |workspace, cx| {
            workspace
                .items_of_type::<ExtensionDetailsPage>(cx)
                .collect::<Vec<_>>()
        });
        assert_eq!(pages.len(), 2);
        let active = workspace.read_with(cx, |workspace, cx| {
            workspace
                .active_item_as::<ExtensionDetailsPage>(cx)
                .unwrap()
        });
        active.update(cx, |page, cx| {
            assert_eq!(page.name(), "The owl");
            let Document::Loaded { markdown, .. } = &page.readme else {
                panic!("the README is not loaded");
            };
            assert!(markdown.read(cx).source().starts_with("# Owl"));

            page.select_document(DocumentKind::Changelog, cx);
        });
        cx.run_until_parked();
        active.read_with(cx, |page, _| {
            assert!(matches!(page.changelog, Document::Missing));
        });
    }

    fn raw_urls(repository_url: &str, extension_id: &str) -> Vec<String> {
        RepositoryFolder::candidates(repository_url, extension_id)
            .into_iter()
            .map(|folder| folder.raw_url.to_string())
            .collect()
    }

    #[test]
    fn test_repository_folders() {
        assert_eq!(
            raw_urls("https://github.com/someone/owl.git", "owl"),
            ["https://raw.githubusercontent.com/someone/owl/HEAD/"]
        );
        assert_eq!(
            raw_urls(
                "https://github.com/someone/owl/tree/main/editors/zed",
                "owl"
            ),
            [
                "https://raw.githubusercontent.com/someone/owl/main/editors/zed/",
                "https://raw.githubusercontent.com/someone/owl/main/"
            ]
        );
        assert_eq!(
            raw_urls("https://github.com/zed-industries/zed", "html"),
            ["https://raw.githubusercontent.com/zed-industries/zed/HEAD/extensions/html/"]
        );
        assert_eq!(
            raw_urls("https://codeberg.org/someone/owl", "owl"),
            ["https://codeberg.org/someone/owl/raw/HEAD/"]
        );
        assert!(raw_urls("https://example.com/someone/owl", "owl").is_empty());
        assert!(raw_urls("https://github.com/someone", "owl").is_empty());
        assert!(raw_urls("not a url", "owl").is_empty());
    }

    #[test]
    fn test_links_and_images() {
        let folder = RepositoryFolder::candidates("https://github.com/someone/owl", "owl")
            .pop()
            .unwrap();
        let image = |url| folder.image_url(url).map(|url| url.to_string());

        assert_eq!(
            folder.link_url("docs/a.md").unwrap(),
            "https://github.com/someone/owl/blob/HEAD/docs/a.md"
        );
        assert_eq!(
            image("./images/a.png").unwrap(),
            "https://raw.githubusercontent.com/someone/owl/HEAD/images/a.png"
        );
        assert_eq!(
            image("https://github.com/someone/owl/blob/main/a.png?raw=true").unwrap(),
            "https://github.com/someone/owl/raw/main/a.png?raw=true"
        );
        assert_eq!(image("file:///etc/passwd"), None);
    }

    #[gpui::test]
    async fn test_fetch_document(cx: &mut TestAppContext) {
        let http_client = FakeHttpClient::create(|request| async move {
            let (status, body) = match request.uri().path() {
                "/someone/owl/HEAD/readme.md" => (200, "# Owl"),
                "/someone/broken/HEAD/README.md" => (500, ""),
                _ => (404, ""),
            };
            Ok(Response::builder().status(status).body(body.into())?)
        });
        let fetch = |repository: &str| {
            let folders = RepositoryFolder::candidates(
                &format!("https://github.com/someone/{repository}"),
                repository,
            );
            let http_client = http_client.clone();
            cx.background_executor.spawn(async move {
                fetch_document(http_client.as_ref(), folders, README_NAMES).await
            })
        };

        let (text, _) = fetch("owl").await.unwrap().unwrap();
        assert_eq!(text, "# Owl");
        assert!(fetch("empty").await.unwrap().is_none());
        assert!(fetch("broken").await.is_err());
    }
}

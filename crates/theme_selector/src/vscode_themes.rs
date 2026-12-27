use anyhow::{Context as _, Result, bail};
use collections::HashSet;
use fs::{Fs, RemoveOptions};
use futures::StreamExt as _;
use gpui::{
    AnyElement, App, AsyncWindowContext, Context, DismissEvent, Entity, EventEmitter, Focusable,
    PathPromptOptions, Render, Task, WeakEntity, Window,
};
use picker::{Picker, PickerDelegate};
use project::DirectoryLister;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use theme::ThemeRegistry;
use theme_importer::open_vsx::{self, OpenVsxExtension};
use theme_settings::{ThemeContent, ThemeFamilyContent};
use ui::{
    CommonAnimationExt as _, ListItem, ListItemSpacing, Tooltip, prelude::*,
    utils::format_number_with_commas, v_flex,
};
use util::ResultExt as _;
use workspace::{ModalView, OpenPathPromptMode, Workspace};

const SEARCH_DEBOUNCE: Duration = Duration::from_millis(250);
const FILE_PREFIX: &str = "vscode-";

/// Searches Open VSX for color themes and installs them.
pub struct VsCodeThemes {
    picker: Entity<Picker<VsCodeThemesDelegate>>,
    _find_installed: Task<()>,
}

impl VsCodeThemes {
    pub fn new(
        fs: Arc<dyn Fs>,
        workspace: WeakEntity<Workspace>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let delegate = VsCodeThemesDelegate {
            fs: fs.clone(),
            workspace,
            modal: cx.weak_entity(),
            extensions: Vec::new(),
            selected_index: 0,
            installed: HashSet::default(),
            search_state: SearchState::Searching,
            operation: None,
        };
        let picker =
            cx.new(|cx| Picker::uniform_list(delegate, window, cx).initial_width(rems(40.)));

        let find_installed = cx.spawn({
            let picker = picker.downgrade();
            async move |_, cx| {
                let installed = cx
                    .background_spawn(async move { installed_extensions(fs.as_ref()).await })
                    .await;
                picker
                    .update(cx, |picker, cx| {
                        picker.delegate.installed.extend(installed);
                        cx.notify();
                    })
                    .log_err();
            }
        });

        Self {
            picker,
            _find_installed: find_installed,
        }
    }
}

impl ModalView for VsCodeThemes {}

impl EventEmitter<DismissEvent> for VsCodeThemes {}

impl Focusable for VsCodeThemes {
    fn focus_handle(&self, cx: &App) -> gpui::FocusHandle {
        self.picker.focus_handle(cx)
    }
}

impl Render for VsCodeThemes {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .key_context("VsCodeThemes")
            .child(self.picker.clone())
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SearchState {
    Searching,
    Done,
    Failed,
}

/// Dropping it, for example by closing the window with the themes, cancels the operation.
struct Operation {
    extension_id: String,
    _task: Task<()>,
}

struct VsCodeThemesDelegate {
    fs: Arc<dyn Fs>,
    workspace: WeakEntity<Workspace>,
    modal: WeakEntity<VsCodeThemes>,
    extensions: Vec<OpenVsxExtension>,
    selected_index: usize,
    installed: HashSet<String>,
    search_state: SearchState,
    operation: Option<Operation>,
}

impl VsCodeThemesDelegate {
    fn install(
        &mut self,
        extension: OpenVsxExtension,
        window: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) {
        if self.operation.is_some() {
            return;
        }
        let extension_id = extension.id();
        let fs = self.fs.clone();
        let http_client = cx.http_client();
        let task = cx.spawn_in(window, async move |picker, cx| {
            let result = async {
                let themes = cx
                    .background_spawn({
                        let extension = extension.clone();
                        async move { open_vsx::download_themes(http_client, &extension).await }
                    })
                    .await?;
                let source = ThemeSource {
                    id: extension.id(),
                    title: extension.title().to_string(),
                    author: format!("{}, from Open VSX", extension.namespace),
                };
                save_themes(fs, source, themes, cx).await
            }
            .await;
            picker
                .update_in(cx, |picker, window, cx| {
                    picker.delegate.operation = None;
                    match result {
                        Ok(names) => picker.delegate.show_in_theme_selector(names, window, cx),
                        Err(error) => picker.delegate.show_error(
                            format!("Failed to install {}", extension.title()),
                            error,
                            cx,
                        ),
                    }
                    cx.notify();
                })
                .log_err();
        });
        self.operation = Some(Operation {
            extension_id,
            _task: task,
        });
        cx.notify();
    }

    fn uninstall(
        &mut self,
        extension: OpenVsxExtension,
        window: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) {
        if self.operation.is_some() {
            return;
        }
        let extension_id = extension.id();
        let fs = self.fs.clone();
        let task = cx.spawn_in(window, {
            let extension_id = extension_id.clone();
            async move |picker, cx| {
                let result = remove_themes(fs, &extension_id, cx).await;
                picker
                    .update(cx, |picker, cx| {
                        picker.delegate.operation = None;
                        match result {
                            Ok(()) => {
                                picker.delegate.installed.remove(&extension_id);
                            }
                            Err(error) => picker.delegate.show_error(
                                format!("Failed to uninstall {}", extension.title()),
                                error,
                                cx,
                            ),
                        }
                        cx.notify();
                    })
                    .log_err();
            }
        });
        self.operation = Some(Operation {
            extension_id,
            _task: task,
        });
        cx.notify();
    }

    fn choose_file(&self, window: &mut Window, cx: &mut Context<Picker<Self>>) {
        let workspace = self.workspace.clone();
        let fs = self.fs.clone();
        self.dismiss(cx);
        window
            .spawn(cx, async move |cx| {
                let prompt = workspace.update_in(cx, |workspace, window, cx| {
                    let lister = DirectoryLister::Local(workspace.project().clone(), fs.clone());
                    workspace.prompt_for_open_path(
                        PathPromptOptions {
                            files: true,
                            directories: false,
                            multiple: false,
                            prompt: Some("Import".into()),
                        },
                        lister,
                        OpenPathPromptMode::SelectPath,
                        window,
                        cx,
                    )
                })?;
                // The prompt is dropped when the window closes.
                let Ok(Some(mut result)) = prompt.await else {
                    return anyhow::Ok(());
                };
                let Some(path) = result.paths.pop() else {
                    return Ok(());
                };
                match import_file(fs, &path, cx).await {
                    Ok(names) => cx.update(|window, cx| open_theme_selector(names, window, cx)),
                    Err(error) => {
                        log::error!("failed to import a VS Code theme: {error:#}");
                        workspace.update(cx, |workspace, cx| {
                            workspace
                                .show_error(format!("Failed to import the theme: {error:#}"), cx);
                        })
                    }
                }
            })
            .detach_and_log_err(cx);
    }

    fn show_in_theme_selector(&self, names: Vec<String>, window: &mut Window, cx: &mut App) {
        self.dismiss(cx);
        window.defer(cx, move |window, cx| {
            open_theme_selector(names, window, cx);
        });
    }

    fn show_error(&self, message: String, error: anyhow::Error, cx: &mut App) {
        log::error!("{message}: {error:#}");
        let workspace = self.workspace.clone();
        // The workspace is being updated when this is called while it closes a modal.
        cx.defer(move |cx| {
            workspace
                .update(cx, |workspace, cx| {
                    workspace.show_error(format!("{message}: {error:#}"), cx);
                })
                .log_err();
        });
    }

    fn dismiss(&self, cx: &mut App) {
        self.modal.update(cx, |_, cx| cx.emit(DismissEvent)).ok();
    }
}

/// Lets the user preview the themes, and choose one or go back to the current theme.
fn open_theme_selector(names: Vec<String>, window: &mut Window, cx: &mut App) {
    window.dispatch_action(
        Box::new(zed_actions::theme_selector::Toggle {
            themes_filter: Some(names),
        }),
        cx,
    );
}

struct ThemeSource {
    id: String,
    title: String,
    author: String,
}

async fn import_file(
    fs: Arc<dyn Fs>,
    path: &Path,
    cx: &mut AsyncWindowContext,
) -> Result<Vec<String>> {
    let theme = theme_importer::import_theme(fs.as_ref(), path).await?;
    let source = ThemeSource {
        id: format!("file-{}", theme.name),
        title: "File".to_string(),
        author: "Imported from a file".to_string(),
    };
    save_themes(fs, source, vec![theme], cx).await
}

/// Saves the themes of one extension in one file, and returns their final names.
async fn save_themes(
    fs: Arc<dyn Fs>,
    source: ThemeSource,
    mut themes: Vec<ThemeContent>,
    cx: &mut AsyncWindowContext,
) -> Result<Vec<String>> {
    let registry = cx.update(|_, cx| ThemeRegistry::global(cx))?;
    let path = themes_file(&source.id)?;
    let previous_names = saved_theme_names(fs.as_ref(), &path).await?;

    // Themes are found by their name, so one with the name of another theme would replace it.
    let mut taken_names = registry
        .list_names()
        .into_iter()
        .filter(|name| !previous_names.contains(name))
        .map(|name| name.to_string())
        .collect::<HashSet<_>>();
    for theme in &mut themes {
        let name = [
            theme.name.clone(),
            format!("{} ({})", theme.name, source.title),
            format!("{} ({})", theme.name, source.id),
        ]
        .into_iter()
        .find(|name| !taken_names.contains(name))
        .with_context(|| format!("there is already a theme called {}", theme.name))?;
        taken_names.insert(name.clone());
        theme.name = name;
    }

    let names = themes
        .iter()
        .map(|theme| theme.name.clone())
        .collect::<Vec<_>>();
    let json = serde_json::to_string_pretty(&ThemeFamilyContent {
        name: source.title,
        author: source.author,
        themes,
    })?;
    fs.create_dir(paths::themes_dir())
        .await
        .context("creating the themes folder")?;
    fs.atomic_write(path, json.clone())
        .await
        .context("saving the themes")?;

    registry.remove_user_themes(&previous_names);
    theme_settings::load_user_theme(&registry, json.as_bytes())?;
    cx.update(|_, cx| theme_settings::reload_theme(cx))?;
    Ok(names)
}

async fn remove_themes(
    fs: Arc<dyn Fs>,
    extension_id: &str,
    cx: &mut AsyncWindowContext,
) -> Result<()> {
    let path = themes_file(extension_id)?;
    let names = saved_theme_names(fs.as_ref(), &path).await?;
    fs.remove_file(
        &path,
        RemoveOptions {
            recursive: false,
            ignore_if_not_exists: true,
        },
    )
    .await
    .context("deleting the themes")?;
    cx.update(|_, cx| {
        ThemeRegistry::global(cx).remove_user_themes(&names);
        theme_settings::reload_theme(cx);
    })
}

async fn saved_theme_names(fs: &dyn Fs, path: &Path) -> Result<Vec<SharedString>> {
    if !fs.is_file(path).await {
        return Ok(Vec::new());
    }
    let bytes = fs.load_bytes(path).await?;
    // A file that can't be read has no themes that could be in use.
    Ok(theme_settings::deserialize_user_theme(&bytes)
        .log_err()
        .map(|family| {
            family
                .themes
                .into_iter()
                .map(|theme| theme.name.into())
                .collect()
        })
        .unwrap_or_default())
}

async fn installed_extensions(fs: &dyn Fs) -> HashSet<String> {
    if !fs.is_dir(paths::themes_dir()).await {
        return HashSet::default();
    }
    let Some(mut entries) = fs.read_dir(paths::themes_dir()).await.log_err() else {
        return HashSet::default();
    };
    let mut installed = HashSet::default();
    while let Some(entry) = entries.next().await {
        if let Some(path) = entry.log_err()
            && let Some(id) = path
                .file_name()
                .and_then(|name| name.to_str())
                .and_then(|name| name.strip_prefix(FILE_PREFIX)?.strip_suffix(".json"))
        {
            installed.insert(id.to_string());
        }
    }
    installed
}

/// The id comes from the store or from a file, so it can't be used as a file name as it is.
fn themes_file(id: &str) -> Result<PathBuf> {
    let mut name = String::new();
    for character in id.to_lowercase().chars() {
        if character.is_alphanumeric() || matches!(character, '.' | '_' | '-') {
            name.push(character);
        } else if !name.ends_with('-') {
            name.push('-');
        }
    }
    if !name.chars().any(char::is_alphanumeric) {
        bail!("the theme has no name that can be used for a file");
    }
    Ok(paths::themes_dir().join(format!("{FILE_PREFIX}{name}.json")))
}

impl PickerDelegate for VsCodeThemesDelegate {
    type ListItem = ListItem;

    fn name() -> &'static str {
        "vscode themes"
    }

    fn placeholder_text(&self, _window: &mut Window, _cx: &mut App) -> Arc<str> {
        "Search VS Code themes on Open VSX...".into()
    }

    fn no_matches_text(&self, _window: &mut Window, _cx: &mut App) -> Option<SharedString> {
        Some(match self.search_state {
            SearchState::Searching => "Searching…".into(),
            SearchState::Done => "No themes found".into(),
            SearchState::Failed => {
                "Can't reach Open VSX. Check your connection and try again.".into()
            }
        })
    }

    fn match_count(&self) -> usize {
        self.extensions.len()
    }

    fn selected_index(&self) -> usize {
        self.selected_index
    }

    fn set_selected_index(
        &mut self,
        index: usize,
        _window: &mut Window,
        _cx: &mut Context<Picker<Self>>,
    ) {
        self.selected_index = index;
    }

    fn update_matches(
        &mut self,
        query: String,
        _window: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) -> Task<()> {
        self.search_state = SearchState::Searching;
        cx.notify();
        let http_client = cx.http_client();
        cx.spawn(async move |picker, cx| {
            if !query.trim().is_empty() {
                cx.background_executor().timer(SEARCH_DEBOUNCE).await;
            }
            let result = cx
                .background_spawn(
                    async move { open_vsx::search(http_client.as_ref(), &query).await },
                )
                .await;
            picker
                .update(cx, |picker, cx| {
                    let delegate = &mut picker.delegate;
                    delegate.selected_index = 0;
                    match result {
                        Ok(extensions) => {
                            delegate.extensions = extensions;
                            delegate.search_state = SearchState::Done;
                        }
                        Err(error) => {
                            log::error!("failed to search Open VSX: {error:#}");
                            delegate.extensions.clear();
                            delegate.search_state = SearchState::Failed;
                        }
                    }
                    cx.notify();
                })
                .log_err();
        })
    }

    fn confirm(&mut self, _secondary: bool, window: &mut Window, cx: &mut Context<Picker<Self>>) {
        // Until the search is done, the list still shows what was found before.
        if self.search_state != SearchState::Done {
            return;
        }
        if let Some(extension) = self.extensions.get(self.selected_index).cloned() {
            self.install(extension, window, cx);
        }
    }

    fn dismissed(&mut self, _window: &mut Window, cx: &mut Context<Picker<Self>>) {
        self.dismiss(cx);
    }

    fn render_match(
        &self,
        index: usize,
        selected: bool,
        _window: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) -> Option<Self::ListItem> {
        let extension = self.extensions.get(index)?;
        let id = extension.id();
        let is_busy = self
            .operation
            .as_ref()
            .is_some_and(|operation| operation.extension_id == id);
        let is_installed = self.installed.contains(&id);

        let status = if is_busy {
            Icon::new(IconName::LoadCircle)
                .size(IconSize::Small)
                .color(Color::Muted)
                .with_rotate_animation(2)
                .into_any_element()
        } else if is_installed {
            h_flex()
                .gap_1()
                .child(
                    Label::new("Installed")
                        .size(LabelSize::Small)
                        .color(Color::Muted),
                )
                .child(
                    IconButton::new(("uninstall-vscode-theme", index), IconName::Trash)
                        .icon_size(IconSize::Small)
                        .icon_color(Color::Muted)
                        .tooltip(Tooltip::text("Uninstall"))
                        .on_click(cx.listener({
                            let extension = extension.clone();
                            move |picker, _, window, cx| {
                                picker.delegate.uninstall(extension.clone(), window, cx)
                            }
                        })),
                )
                .into_any_element()
        } else {
            Label::new(format!(
                "{} downloads",
                format_number_with_commas(u128::from(extension.download_count))
            ))
            .size(LabelSize::Small)
            .color(Color::Muted)
            .into_any_element()
        };

        Some(
            ListItem::new(index)
                .inset(true)
                .spacing(ListItemSpacing::Sparse)
                .toggle_state(selected)
                .child(
                    v_flex()
                        .min_w_0()
                        .child(
                            h_flex()
                                .gap_2()
                                .child(Label::new(extension.title().to_string()).truncate())
                                .child(
                                    Label::new(extension.namespace.clone())
                                        .size(LabelSize::Small)
                                        .color(Color::Muted),
                                ),
                        )
                        .child(
                            // Every row of the list has to have the same height.
                            Label::new(
                                extension
                                    .description
                                    .as_deref()
                                    .and_then(|description| description.lines().next())
                                    .filter(|description| !description.trim().is_empty())
                                    .unwrap_or("No description")
                                    .to_string(),
                            )
                            .size(LabelSize::Small)
                            .color(Color::Muted)
                            .truncate(),
                        ),
                )
                .end_slot(status),
        )
    }

    fn render_footer(
        &self,
        _window: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) -> Option<AnyElement> {
        Some(
            h_flex()
                .p_2()
                .w_full()
                .justify_between()
                .gap_2()
                .border_t_1()
                .border_color(cx.theme().colors().border_variant)
                .child(
                    Label::new(if self.operation.is_some() {
                        "Working…"
                    } else {
                        "Installs the colors, not the icons"
                    })
                    .size(LabelSize::Small)
                    .color(Color::Muted),
                )
                .child(
                    h_flex()
                        .gap_2()
                        .when(self.search_state == SearchState::Failed, |this| {
                            this.child(Button::new("retry-theme-search", "Retry").on_click(
                                cx.listener(|picker, _, window, cx| picker.refresh(window, cx)),
                            ))
                        })
                        .child(Button::new("choose-theme-file", "Choose a File…").on_click(
                            cx.listener(|picker, _, window, cx| {
                                picker.delegate.choose_file(window, cx)
                            }),
                        )),
                )
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ThemeSelector;
    use gpui::{TestAppContext, VisualTestContext};
    use http_client::{FakeHttpClient, Response};
    use project::Project;
    use serde_json::{Value, json};
    use theme::Appearance;
    use workspace::{AppState, MultiWorkspace};

    const PACKAGE: &str = "/vscode/unpkg/someone/owl/1.0.0/extension";

    fn respond(path: &str, query: &str) -> (u16, String) {
        let result = |name: &str, title: &str| -> Value {
            json!({
                "namespace": "someone", "name": name, "version": "1.0.0", "displayName": title,
            })
        };
        let body = match path.strip_prefix(PACKAGE).unwrap_or(path) {
            "/api/-/search" if query.contains("query=offline") => return (500, String::new()),
            "/api/-/search" if query.contains("query=nothing") => json!({ "extensions": [] }),
            "/api/-/search" => json!({
                "extensions": [result("owl", "Owl"), result("broken", "Broken")]
            }),
            "/package.json" => json!({ "contributes": { "themes": [
                { "label": "Snowy Owl", "uiTheme": "vs", "path": "./light.json" },
                { "label": "One Dark", "uiTheme": "vs-dark", "path": "./dark.json" },
            ]}}),
            "/light.json" => json!({ "colors": { "editor.background": "#fedcba" } }),
            "/dark.json" => json!({ "colors": { "editor.background": "#123456" } }),
            _ => return (404, String::new()),
        };
        (200, body.to_string())
    }

    struct Test<'a> {
        app_state: Arc<AppState>,
        workspace: Entity<Workspace>,
        cx: &'a mut VisualTestContext,
    }

    impl<'a> Test<'a> {
        async fn new(cx: &'a mut TestAppContext) -> Self {
            let app_state = cx.update(|cx| {
                let app_state = AppState::test(cx);
                settings::init(cx);
                theme_settings::init(theme::LoadThemes::JustBase, cx);
                editor::init(cx);
                crate::init(cx);
                cx.set_http_client(FakeHttpClient::create(|request| async move {
                    let uri = request.uri();
                    let (status, body) = respond(uri.path(), uri.query().unwrap_or_default());
                    Ok(Response::builder().status(status).body(body.into())?)
                }));
                app_state
            });
            let project = Project::test(app_state.fs.clone(), [], cx).await;
            let (multi_workspace, cx) =
                cx.add_window_view(|window, cx| MultiWorkspace::test_new(project, window, cx));
            let workspace = multi_workspace
                .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone());
            Self {
                app_state,
                workspace,
                cx,
            }
        }

        fn open(&mut self) -> Entity<Picker<VsCodeThemesDelegate>> {
            self.cx
                .dispatch_action(zed_actions::theme_selector::InstallVsCodeTheme);
            self.cx.run_until_parked();
            self.workspace.update(self.cx, |workspace, cx| {
                let modal = workspace.active_modal::<VsCodeThemes>(cx).unwrap();
                modal.read(cx).picker.clone()
            })
        }

        fn install(&mut self, index: usize) -> Entity<Picker<VsCodeThemesDelegate>> {
            let picker = self.open();
            picker.update_in(self.cx, |picker, window, cx| {
                picker.delegate.set_selected_index(index, window, cx);
                picker.delegate.confirm(false, window, cx);
            });
            self.cx.run_until_parked();
            picker
        }

        fn search(&mut self, picker: &Entity<Picker<VsCodeThemesDelegate>>, query: &str) {
            picker.update_in(self.cx, |picker, window, cx| {
                picker.set_query(query, window, cx)
            });
            self.cx.executor().advance_clock(SEARCH_DEBOUNCE);
            self.cx.run_until_parked();
        }

        fn theme_names(&mut self) -> Vec<String> {
            self.cx.update(|_, cx| {
                let mut names = ThemeRegistry::global(cx)
                    .list_names()
                    .into_iter()
                    .map(|name| name.to_string())
                    .collect::<Vec<_>>();
                names.sort();
                names
            })
        }

        fn current_theme(&mut self) -> String {
            self.cx.update(|_, cx| cx.theme().name.to_string())
        }

        async fn saved_files(&self) -> Vec<String> {
            let mut files = installed_extensions(self.app_state.fs.as_ref())
                .await
                .into_iter()
                .collect::<Vec<_>>();
            files.sort();
            files
        }
    }

    #[gpui::test]
    async fn test_install_preview_and_choose(cx: &mut TestAppContext) {
        let mut test = Test::new(cx).await;
        let base_themes = test.theme_names();
        assert!(base_themes.contains(&"One Dark".to_string()));
        let original = test.current_theme();

        test.install(0);

        // The extension also has a "One Dark", which must not replace the one that is there.
        assert_eq!(test.saved_files().await, ["someone.owl"]);
        let names = test.theme_names();
        assert_eq!(names.len(), base_themes.len() + 2);
        assert!(names.contains(&"One Dark (Owl)".to_string()));
        test.workspace.update(test.cx, |workspace, cx| {
            assert!(workspace.active_modal::<VsCodeThemes>(cx).is_none());
            assert!(workspace.active_modal::<ThemeSelector>(cx).is_some());
        });
        let preview = test.current_theme();
        assert!(["Snowy Owl", "One Dark (Owl)"].contains(&preview.as_str()));

        test.cx.dispatch_action(menu::Cancel);
        test.cx.run_until_parked();
        assert_eq!(test.current_theme(), original);

        test.install(0);
        // Installing again replaces the themes instead of adding them a second time.
        assert_eq!(test.theme_names(), names);
        let preview = test.current_theme();
        test.cx.dispatch_action(menu::Confirm);
        test.cx.run_until_parked();
        assert_eq!(test.current_theme(), preview);
        let settings = test.app_state.fs.load(paths::settings_file()).await;
        assert!(settings.unwrap().contains(&preview));
    }

    #[gpui::test]
    async fn test_installed_theme_has_the_right_colors(cx: &mut TestAppContext) {
        let mut test = Test::new(cx).await;
        test.install(0);
        test.cx.update(|_, cx| {
            let theme = ThemeRegistry::global(cx).get("Snowy Owl").unwrap();
            assert_eq!(theme.appearance(), Appearance::Light);
            assert_eq!(
                theme.colors().editor_background,
                theme::try_parse_color("#fedcbaff").unwrap()
            );
        });
    }

    #[gpui::test]
    async fn test_uninstall(cx: &mut TestAppContext) {
        let mut test = Test::new(cx).await;
        let base_themes = test.theme_names();
        test.install(0);
        test.cx.dispatch_action(menu::Confirm);
        test.cx.run_until_parked();

        let picker = test.open();
        picker.update_in(test.cx, |picker, window, cx| {
            assert!(picker.delegate.installed.contains("someone.owl"));
            let extension = picker.delegate.extensions[0].clone();
            picker.delegate.uninstall(extension, window, cx);
        });
        test.cx.run_until_parked();

        assert!(test.saved_files().await.is_empty());
        assert_eq!(test.theme_names(), base_themes);
        // The chosen theme is gone, so the default one is used.
        assert!(base_themes.contains(&test.current_theme()));
        picker.read_with(test.cx, |picker, _| {
            assert!(picker.delegate.installed.is_empty());
        });
    }

    #[gpui::test]
    async fn test_failed_install_changes_nothing(cx: &mut TestAppContext) {
        let mut test = Test::new(cx).await;
        let base_themes = test.theme_names();

        let picker = test.install(1);

        assert!(test.saved_files().await.is_empty());
        assert_eq!(test.theme_names(), base_themes);
        test.workspace.update(test.cx, |workspace, cx| {
            assert!(workspace.active_modal::<VsCodeThemes>(cx).is_some());
            assert!(!workspace.notification_ids().is_empty());
        });
        // Another theme can still be installed.
        picker.read_with(test.cx, |picker, _| {
            assert!(picker.delegate.operation.is_none());
        });
    }

    #[gpui::test]
    async fn test_search_states(cx: &mut TestAppContext) {
        let mut test = Test::new(cx).await;
        let picker = test.open();
        let state = |test: &mut Test| {
            picker.read_with(test.cx, |picker, _| {
                (
                    picker.delegate.search_state == SearchState::Failed,
                    picker.delegate.extensions.len(),
                )
            })
        };
        assert_eq!(state(&mut test), (false, 2));
        test.search(&picker, "nothing");
        assert_eq!(state(&mut test), (false, 0));
        test.search(&picker, "offline");
        assert_eq!(state(&mut test), (true, 0));
        test.search(&picker, "owl");
        assert_eq!(state(&mut test), (false, 2));
    }

    #[test]
    fn test_themes_file_stays_in_the_themes_folder() {
        for id in ["../../evil", "a/b\\c", "someone.owl", "Ünï cödé"] {
            let path = themes_file(id).unwrap();
            assert_eq!(path.parent(), Some(paths::themes_dir().as_path()), "{id}");
        }
        assert!(themes_file("../..").is_err());
    }
}

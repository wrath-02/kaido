use super::about_window::{KAIDO_VERSION, app_icon};
use anyhow::{Context as _, Result};
use auto_update::kaido_release::{self, CAN_INSTALL, DOWNLOAD_PAGE_URL, KaidoRelease};
use db::kvp::KeyValueStore;
use futures::{
    StreamExt as _,
    channel::{mpsc, oneshot},
};
use gpui::{
    App, AppContext as _, AsyncApp, Context, Entity, FocusHandle, Focusable, FontWeight, Global,
    Image, SharedString, Task, TaskExt as _, TitlebarOptions, Window, WindowBounds, WindowKind,
    WindowOptions, img, point, px, size,
};
use markdown::{Markdown, MarkdownElement, MarkdownFont, MarkdownStyle};
use release_channel::ReleaseChannel;
use settings::{RegisterSetting, Settings};
use std::{sync::Arc, time::Duration};
use ui::{ProgressBar, prelude::*};
use util::ResultExt as _;

/// So that the window doesn't come up while Kaido is still starting.
const FIRST_CHECK_DELAY: Duration = Duration::from_secs(10);
const CHECK_INTERVAL: Duration = Duration::from_secs(24 * 60 * 60);
const SKIPPED_VERSION_KEY: &str = "kaido-skipped-version";
const WIDTH: Pixels = px(480.);
const HEIGHT_WITH_NOTES: Pixels = px(520.);
const HEIGHT_WITHOUT_NOTES: Pixels = px(200.);

#[derive(RegisterSetting)]
struct UpdateSettings {
    is_enabled: bool,
}

impl Settings for UpdateSettings {
    fn from_settings(content: &settings::SettingsContent) -> Self {
        Self {
            is_enabled: content.auto_update.unwrap(),
        }
    }
}

/// The version that starts next time, because it was installed while this one runs.
struct InstalledRelease(KaidoRelease);

impl Global for InstalledRelease {}

/// Looks for a new version now and then.
pub fn start_checking(cx: &mut App) {
    // Only an app that was installed can be updated.
    let is_installed = !cfg!(debug_assertions)
        && (cfg!(target_os = "windows")
            || cx
                .app_path()
                .is_ok_and(|path| path.extension().is_some_and(|extension| extension == "app")));
    if !is_installed || ReleaseChannel::global(cx) != ReleaseChannel::Dev {
        return;
    }
    cx.spawn(async move |cx| {
        cx.background_executor().timer(FIRST_CHECK_DELAY).await;
        loop {
            if cx.update(|cx| UpdateSettings::get_global(cx).is_enabled)
                && let Err(error) = check_automatically(cx).await
            {
                log::info!("Could not look for a new version of Kaido: {error:#}");
            }
            cx.background_executor().timer(CHECK_INTERVAL).await;
        }
    })
    .detach();
}

async fn check_automatically(cx: &mut AsyncApp) -> Result<()> {
    let Some(release) = find_new_release(cx).await? else {
        return Ok(());
    };
    let skipped_version =
        cx.update(|cx| KeyValueStore::global(cx).read_kvp(SKIPPED_VERSION_KEY))?;
    let is_installed = cx.update(|cx| {
        cx.try_global::<InstalledRelease>()
            .is_some_and(|installed| installed.0.version >= release.version)
    });
    if !is_installed && skipped_version != Some(release.version.to_string()) {
        // The user may be typing, so this must not take the focus.
        cx.update(|cx| open(Content::Release(release), false, cx));
    }
    Ok(())
}

async fn find_new_release(cx: &mut AsyncApp) -> Result<Option<KaidoRelease>> {
    let http_client = cx.update(|cx| cx.http_client());
    let release = cx
        .background_spawn(async move { kaido_release::latest(&*http_client).await })
        .await?;
    match release {
        Some(release) if release.is_newer_than(KAIDO_VERSION)? => Ok(Some(release)),
        _ => Ok(None),
    }
}

/// The user asked for it, so there is always an answer.
pub(super) fn check_now(cx: &mut App) {
    cx.spawn(async move |cx| {
        let content = match find_new_release(cx).await {
            Ok(Some(release)) => Content::Release(release),
            Ok(None) => Content::UpToDate,
            Err(error) => {
                log::error!("Could not look for a new version of Kaido: {error:#}");
                Content::CheckFailed(format!("{error:#}").into())
            }
        };
        cx.update(|cx| open(content, true, cx));
    })
    .detach();
}

enum Content {
    UpToDate,
    CheckFailed(SharedString),
    Release(KaidoRelease),
}

enum Stage {
    UpToDate,
    CheckFailed(SharedString),
    Available(KaidoRelease),
    Downloading {
        release: KaidoRelease,
        progress: f32,
    },
    Installing,
    Installed,
    InstallFailed(SharedString),
}

struct UpdateWindow {
    stage: Stage,
    /// The version that the window is about, and its notes.
    new_version: Option<(SharedString, Entity<Markdown>)>,
    app_icon: Arc<Image>,
    focus_handle: FocusHandle,
    update_task: Option<Task<()>>,
}

impl UpdateWindow {
    fn new(content: Content, cx: &mut Context<Self>) -> Self {
        let mut new_version = None;
        let stage = match content {
            Content::UpToDate => Stage::UpToDate,
            Content::CheckFailed(error) => Stage::CheckFailed(error),
            Content::Release(release) => {
                let notes =
                    cx.new(|cx| Markdown::new(release.notes.clone().into(), None, None, cx));
                new_version = Some((release.version.to_string().into(), notes));
                let is_installed = cx
                    .try_global::<InstalledRelease>()
                    .is_some_and(|installed| installed.0 == release);
                if is_installed {
                    Stage::Installed
                } else {
                    Stage::Available(release)
                }
            }
        };
        Self {
            stage,
            new_version,
            app_icon: app_icon(cx),
            focus_handle: cx.focus_handle(),
            update_task: None,
        }
    }

    fn skip(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Stage::Available(release) = &self.stage {
            let version = release.version.to_string();
            let store = KeyValueStore::global(cx);
            cx.background_spawn(async move {
                store
                    .write_kvp(SKIPPED_VERSION_KEY.to_string(), version)
                    .await
            })
            .detach_and_log_err(cx);
        }
        window.remove_window();
    }

    fn confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match &self.stage {
            Stage::Available(_) if CAN_INSTALL => self.update_now(cx),
            Stage::Available(_) | Stage::InstallFailed(_) => {
                cx.open_url(DOWNLOAD_PAGE_URL);
                window.remove_window();
            }
            Stage::Installed => workspace::reload(cx),
            Stage::UpToDate | Stage::CheckFailed(_) => window.remove_window(),
            Stage::Downloading { .. } | Stage::Installing => {}
        }
    }

    fn cancel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Stage::Downloading { release, .. } = &self.stage {
            self.stage = Stage::Available(release.clone());
            self.update_task = None;
            cx.notify();
        } else {
            window.remove_window();
        }
    }

    fn update_now(&mut self, cx: &mut Context<Self>) {
        let Stage::Available(release) = &self.stage else {
            return;
        };
        let release = release.clone();
        self.stage = Stage::Downloading {
            release: release.clone(),
            progress: 0.,
        };
        self.update_task = Some(cx.spawn(async move |this, cx| {
            let result = Self::update(release, &this, cx).await;
            this.update(cx, |this, cx| {
                this.stage = match result {
                    Ok(()) => Stage::Installed,
                    Err(error) => {
                        log::error!("Could not update Kaido: {error:#}");
                        Stage::InstallFailed(format!("{error:#}").into())
                    }
                };
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    async fn update(
        release: KaidoRelease,
        this: &gpui::WeakEntity<Self>,
        cx: &mut AsyncApp,
    ) -> Result<()> {
        let app_path = cx.update(|cx| cx.app_path())?;
        let http_client = cx.update(|cx| cx.http_client());
        let folder = kaido_release::download_folder()?;
        let installer = folder.path().join("Kaido.dmg");

        let (progress_sender, mut progress) = mpsc::unbounded();
        let download = cx.background_spawn({
            let release = release.clone();
            let installer = installer.clone();
            async move {
                release
                    .download(&*http_client, &installer, |fraction| {
                        progress_sender.unbounded_send(fraction).ok();
                    })
                    .await
            }
        });
        // Ends with the download, which owns the sender.
        while let Some(fraction) = progress.next().await {
            this.update(cx, |this, cx| {
                if let Stage::Downloading { progress, .. } = &mut this.stage {
                    *progress = fraction;
                    cx.notify();
                }
            })?;
        }
        download.await.context("Could not download the update")?;

        this.update(cx, |this, cx| {
            this.stage = Stage::Installing;
            cx.notify();
        })?;
        // Closing the window drops this task, but must not stop in the middle of the installation.
        let (sender, installed) = oneshot::channel();
        cx.spawn({
            let app_path = app_path.clone();
            async move |cx| {
                let result = cx
                    .background_spawn({
                        let release = release.clone();
                        async move {
                            let result = release.install(&installer, &app_path).await;
                            folder.close().log_err();
                            result.map(|()| app_path)
                        }
                    })
                    .await;
                let result = result.map(|app_path| {
                    cx.update(|cx| {
                        cx.set_restart_path(app_path);
                        cx.set_global(InstalledRelease(release));
                    })
                });
                if let Err(Err(error)) = sender.send(result) {
                    log::error!("Could not update Kaido: {error:#}");
                }
            }
        })
        .detach();
        installed.await?.context("Could not install the update")
    }

    fn render_header(&self) -> impl IntoElement {
        let installed_version = KAIDO_VERSION.trim();
        let (title, detail) = match (&self.stage, &self.new_version) {
            (Stage::CheckFailed(_), _) => (
                "Couldn’t look for updates".into(),
                format!("You have {installed_version}."),
            ),
            (Stage::Installed, Some((version, _))) => (
                format!("Kaido {version} is installed"),
                "Restart Kaido to use it.".into(),
            ),
            (_, Some((version, _))) => (
                format!("Kaido {version} is available"),
                format!("You have {installed_version}."),
            ),
            (_, None) => (
                "Kaido is up to date".into(),
                format!("You have {installed_version}, the newest version."),
            ),
        };
        h_flex()
            .gap_3()
            .child(img(self.app_icon.clone()).size(px(52.)).flex_none())
            .child(
                v_flex()
                    .child(
                        div()
                            .text_size(rems(1.125))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(title),
                    )
                    .child(Label::new(detail).color(Color::Muted)),
            )
    }

    fn render_footer(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let button = |id: &'static str, label: &'static str| {
            Button::new(id, label)
                .size(ButtonSize::Medium)
                .style(ButtonStyle::OutlinedGhost)
        };
        let close = |label| {
            button("close", label).on_click(cx.listener(|this, _, window, cx| {
                this.cancel(window, cx);
            }))
        };
        let confirm = |label| {
            Button::new("confirm", label)
                .size(ButtonSize::Medium)
                .style(ButtonStyle::Filled)
                .on_click(cx.listener(|this, _, window, cx| this.confirm(window, cx)))
        };
        let note = |text: SharedString| Label::new(text).size(LabelSize::Small);
        // The whole message is in the log.
        let error_message = |error: &SharedString| {
            div()
                .flex_1()
                .min_w_0()
                .text_ui_sm(cx)
                .text_color(Color::Error.color(cx))
                .line_clamp(3)
                .child(error.clone())
        };
        let row = || h_flex().w_full().gap_2();
        match &self.stage {
            Stage::UpToDate => row().justify_end().child(confirm("OK")),
            Stage::CheckFailed(error) => row().child(error_message(error)).child(confirm("OK")),
            Stage::Available(_) => row()
                .child(
                    button("skip", "Skip This Version")
                        .on_click(cx.listener(|this, _, window, cx| this.skip(window, cx))),
                )
                .child(div().flex_1())
                .child(close("Later"))
                .child(confirm(if CAN_INSTALL {
                    "Update Now"
                } else {
                    "Download"
                })),
            Stage::Downloading { progress, .. } => row()
                .gap_4()
                .child(
                    v_flex()
                        .flex_1()
                        .gap_1()
                        .child(
                            note(format!("Downloading… {:.0}%", progress * 100.).into())
                                .color(Color::Muted),
                        )
                        .child(ProgressBar::new("progress", *progress, 1., cx)),
                )
                .child(close("Cancel")),
            Stage::Installing => row().child(note("Installing…".into()).color(Color::Muted)),
            Stage::Installed => row()
                .child(
                    div().flex_1().min_w_0().child(
                        note("Running chats and terminals stop when Kaido restarts.".into())
                            .color(Color::Muted),
                    ),
                )
                .child(close("Later"))
                .child(confirm("Restart Now")),
            Stage::InstallFailed(error) => row()
                .child(error_message(error))
                .child(close("Close"))
                .child(confirm("Open Download Page")),
        }
    }
}

impl Focusable for UpdateWindow {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for UpdateWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.theme().colors().clone();
        let notes = self.new_version.as_ref().map(|(_, notes)| {
            div()
                .id("notes")
                .flex_1()
                .min_h_0()
                .p_3()
                .overflow_y_scroll()
                .rounded_md()
                .border_1()
                .border_color(colors.border_variant)
                .bg(colors.panel_background)
                .child(MarkdownElement::new(
                    notes.clone(),
                    MarkdownStyle::themed(MarkdownFont::Editor, window, cx),
                ))
        });
        v_flex()
            .id("update-window")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(|this, _: &menu::Confirm, window, cx| this.confirm(window, cx)))
            .on_action(cx.listener(|this, _: &menu::Cancel, window, cx| this.cancel(window, cx)))
            .font_ui(cx)
            .size_full()
            .px_5()
            .pb_4()
            .pt_10()
            .gap_4()
            .justify_between()
            .bg(colors.editor_background)
            .text_color(colors.text)
            .child(self.render_header())
            .children(notes)
            .child(
                div()
                    .debug_selector(|| "update-footer".into())
                    .child(self.render_footer(cx)),
            )
    }
}

fn open(content: Content, takes_focus: bool, cx: &mut App) {
    if let Some(existing) = cx
        .windows()
        .into_iter()
        .find_map(|window| window.downcast::<UpdateWindow>())
    {
        existing
            .update(cx, |this, window, cx| {
                // A download goes on, whatever was found meanwhile.
                if !matches!(this.stage, Stage::Downloading { .. } | Stage::Installing) {
                    *this = UpdateWindow::new(content, cx);
                    window.resize(window_size(this));
                    this.focus_handle.focus(window, cx);
                    cx.notify();
                }
                if takes_focus {
                    window.activate_window();
                }
            })
            .log_err();
        return;
    }

    let has_notes = matches!(content, Content::Release(_));
    let height = if has_notes {
        HEIGHT_WITH_NOTES
    } else {
        HEIGHT_WITHOUT_NOTES
    };
    let display_id = cx.active_display().map(|display| display.id());
    let open_window = cx.open_window(
        WindowOptions {
            titlebar: Some(TitlebarOptions {
                title: Some("Kaido Update".into()),
                appears_transparent: true,
                traffic_light_position: Some(point(px(12.), px(12.))),
            }),
            window_bounds: Some(WindowBounds::centered(display_id, size(WIDTH, height), cx)),
            display_id,
            focus: takes_focus,
            is_resizable: false,
            is_minimizable: false,
            kind: WindowKind::Floating,
            app_id: Some(ReleaseChannel::global(cx).app_id().to_owned()),
            ..Default::default()
        },
        move |window, cx| {
            let update_window = cx.new(|cx| UpdateWindow::new(content, cx));
            if takes_focus {
                window.activate_window();
            }
            update_window.focus_handle(cx).focus(window, cx);
            update_window
        },
    );
    cx.spawn(async move |_| open_window.await.map(|_| ()))
        .detach_and_log_err(cx);
}

fn window_size(update_window: &UpdateWindow) -> gpui::Size<Pixels> {
    let height = if update_window.new_version.is_some() {
        HEIGHT_WITH_NOTES
    } else {
        HEIGHT_WITHOUT_NOTES
    };
    size(WIDTH, height)
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{TestAppContext, WindowHandle};
    use http_client::{FakeHttpClient, Response};

    fn answer_with_version(version: &'static str, cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.set_http_client(FakeHttpClient::create(move |_| async move {
                let assets = ["Kaido-aarch64.dmg", "Kaido-x86_64.exe"].map(|name| {
                    serde_json::json!({
                        "name": name,
                        "browser_download_url": format!(
                            "https://github.com/wrath-02/kaido/releases/download/v{version}/{name}"
                        ),
                        "digest": "sha256:ab",
                    })
                });
                let release = serde_json::json!({
                    "tag_name": format!("v{version}"),
                    "body": format!("## New\n\n{}", "- Something\n".repeat(100)),
                    "assets": assets,
                });
                Ok(Response::new(release.to_string().into()))
            }));
        });
    }

    fn update_window(cx: &mut TestAppContext) -> Option<WindowHandle<UpdateWindow>> {
        cx.run_until_parked();
        cx.windows()
            .into_iter()
            .find_map(|window| window.downcast::<UpdateWindow>())
    }

    async fn check(cx: &mut TestAppContext) -> Option<WindowHandle<UpdateWindow>> {
        let mut async_cx = cx.to_async();
        check_automatically(&mut async_cx).await.unwrap();
        update_window(cx)
    }

    #[cfg(any(
        all(target_os = "macos", target_arch = "aarch64"),
        all(target_os = "windows", target_arch = "x86_64")
    ))]
    #[gpui::test]
    async fn test_offers_a_new_version_until_it_is_skipped(cx: &mut TestAppContext) {
        crate::zed::tests::init_test(cx);

        answer_with_version("0.0.1", cx);
        assert!(check(cx).await.is_none(), "it is older");

        answer_with_version("999.0.0", cx);
        let window = check(cx).await.expect("a window opens");
        window
            .update(cx, |this, window, cx| {
                assert!(matches!(this.stage, Stage::Available(_)));
                this.cancel(window, cx);
            })
            .unwrap();
        assert!(update_window(cx).is_none());

        let window = check(cx).await.expect("it is offered again");
        window
            .update(cx, |this, window, cx| this.skip(window, cx))
            .unwrap();
        cx.run_until_parked();
        assert!(check(cx).await.is_none(), "it was skipped");

        answer_with_version("999.0.1", cx);
        assert!(check(cx).await.is_some(), "only one version was skipped");
    }

    #[cfg(any(
        all(target_os = "macos", target_arch = "aarch64"),
        all(target_os = "windows", target_arch = "x86_64")
    ))]
    #[gpui::test]
    async fn test_the_footer_fits_at_every_stage(cx: &mut TestAppContext) {
        crate::zed::tests::init_test(cx);
        answer_with_version("999.0.0", cx);
        let release = find_new_release(&mut cx.to_async())
            .await
            .unwrap()
            .expect("it is newer");
        let error = SharedString::from("Permission denied (os error 13). ".repeat(20));
        let new_version = || Content::Release(release.clone());
        for (name, content, stage) in [
            ("up to date", Content::UpToDate, Stage::UpToDate),
            (
                "check failed",
                Content::UpToDate,
                Stage::CheckFailed(error.clone()),
            ),
            (
                "available",
                new_version(),
                Stage::Available(release.clone()),
            ),
            (
                "downloading",
                new_version(),
                Stage::Downloading {
                    release: release.clone(),
                    progress: 0.5,
                },
            ),
            ("installing", new_version(), Stage::Installing),
            ("installed", new_version(), Stage::Installed),
            ("install failed", new_version(), Stage::InstallFailed(error)),
        ] {
            cx.update(|cx| open(content, true, cx));
            let window = update_window(cx).expect("a window opens");
            window
                .update(cx, |this, _, cx| {
                    this.stage = stage;
                    cx.notify();
                })
                .unwrap();
            let mut visual_cx = gpui::VisualTestContext::from_window(window.into(), cx);
            visual_cx.run_until_parked();
            let footer = visual_cx
                .debug_bounds("update-footer")
                .expect("the footer is drawn");
            let window_size = visual_cx.update(|window, _| window.viewport_size());
            assert!(
                footer.right() <= window_size.width && footer.bottom() <= window_size.height,
                "{name}: {footer:?} is not inside {window_size:?}"
            );
            window
                .update(cx, |_, window, _| window.remove_window())
                .unwrap();
        }
    }

    #[gpui::test]
    async fn test_always_answers_when_the_user_asks(cx: &mut TestAppContext) {
        crate::zed::tests::init_test(cx);
        answer_with_version("0.0.1", cx);
        cx.update(check_now);
        let window = update_window(cx).expect("a window opens");
        window
            .update(cx, |this, _, _| {
                assert!(matches!(this.stage, Stage::UpToDate));
            })
            .unwrap();

        cx.update(|cx| cx.set_http_client(FakeHttpClient::with_404_response()));
        cx.update(check_now);
        let window = update_window(cx).expect("the window stays");
        window
            .update(cx, |this, _, _| {
                #[cfg(target_os = "macos")]
                assert!(matches!(this.stage, Stage::CheckFailed(_)));
                assert!(this.new_version.is_none());
            })
            .unwrap();
    }
}

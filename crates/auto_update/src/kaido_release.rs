//! Finds, downloads and installs new versions of Kaido, which come from its releases on GitHub.
//! The rest of this crate is Zed's own updater, which Kaido never uses for itself.

use anyhow::{Context as _, Result};
use http_client::{AsyncBody, HttpClient, HttpRequestExt as _, RedirectPolicy, Request};
use semver::Version;
use serde::Deserialize;
use sha2::{Digest as _, Sha256};
use smol::io::{AsyncReadExt as _, AsyncWriteExt as _};
use std::{path::Path, time::Duration};

const LATEST_RELEASE_URL: &str = "https://api.github.com/repos/wrath-02/kaido/releases/latest";
const DOWNLOAD_URL_PREFIX: &str = "https://github.com/wrath-02/kaido/releases/download/";
pub const DOWNLOAD_PAGE_URL: &str = "https://github.com/wrath-02/kaido/releases/latest";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(20);

/// Whether `install` works here. Elsewhere, the user has to run the installer.
pub const CAN_INSTALL: bool = cfg!(target_os = "macos");

/// The name of the file in each release that is for this computer.
const INSTALLER_NAME: Option<&str> = if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
    Some("Kaido-aarch64.dmg")
} else if cfg!(all(target_os = "windows", target_arch = "x86_64")) {
    Some("Kaido-x86_64.exe")
} else {
    None
};

#[derive(Clone, Debug, PartialEq)]
pub struct KaidoRelease {
    pub version: Version,
    /// Markdown.
    pub notes: String,
    installer_url: String,
    installer_sha256: String,
}

#[derive(Deserialize)]
struct ReleaseAnswer {
    tag_name: String,
    #[serde(default)]
    body: Option<String>,
    assets: Vec<AssetAnswer>,
}

#[derive(Deserialize)]
struct AssetAnswer {
    name: String,
    browser_download_url: String,
    digest: Option<String>,
}

/// Is deleted when it is dropped.
pub fn download_folder() -> Result<tempfile::TempDir> {
    tempfile::Builder::new()
        .prefix("kaido-update-")
        .tempdir()
        .context("could not create a folder for the download")
}

/// `None` if the latest release has no installer for this computer, or not yet.
pub async fn latest(http_client: &dyn HttpClient) -> Result<Option<KaidoRelease>> {
    let Some(installer_name) = INSTALLER_NAME else {
        return Ok(None);
    };
    let request = Request::get(LATEST_RELEASE_URL)
        .header("Accept", "application/vnd.github+json")
        .follow_redirects(RedirectPolicy::FollowAll)
        .timeout(REQUEST_TIMEOUT)
        .body(AsyncBody::default())?;
    let mut response = http_client
        .send(request)
        .await
        .context("could not reach GitHub")?;
    let mut body = Vec::new();
    response.body_mut().read_to_end(&mut body).await?;
    anyhow::ensure!(
        response.status().is_success(),
        "GitHub answered {}",
        response.status()
    );
    read_release(&body, installer_name)
}

fn read_release(body: &[u8], installer_name: &str) -> Result<Option<KaidoRelease>> {
    let release: ReleaseAnswer =
        serde_json::from_slice(body).context("could not read the release")?;
    let version = release
        .tag_name
        .trim_start_matches('v')
        .parse()
        .with_context(|| format!("{} is not a version", release.tag_name))?;
    let Some(asset) = release
        .assets
        .into_iter()
        .find(|asset| asset.name == installer_name)
    else {
        return Ok(None);
    };
    anyhow::ensure!(
        asset.browser_download_url.starts_with(DOWNLOAD_URL_PREFIX),
        "unexpected download address {}",
        asset.browser_download_url
    );
    let installer_sha256 = asset
        .digest
        .as_deref()
        .and_then(|digest| digest.strip_prefix("sha256:"))
        .context("the release has no checksum")?
        .to_string();
    Ok(Some(KaidoRelease {
        version,
        notes: release.body.unwrap_or_default(),
        installer_url: asset.browser_download_url,
        installer_sha256,
    }))
}

impl KaidoRelease {
    /// `installed` ends with a `+` if it was built between two releases.
    pub fn is_newer_than(&self, installed: &str) -> Result<bool> {
        let installed: Version = installed.trim().trim_end_matches('+').parse()?;
        Ok(self.version > installed)
    }

    /// Reports the progress from 0 to 1.
    pub async fn download(
        &self,
        http_client: &dyn HttpClient,
        destination: &Path,
        mut on_progress: impl FnMut(f32),
    ) -> Result<()> {
        let mut response = http_client
            .get(&self.installer_url, AsyncBody::default(), true)
            .await
            .context("could not reach GitHub")?;
        anyhow::ensure!(
            response.status().is_success(),
            "GitHub answered {}",
            response.status()
        );
        let total_bytes = response
            .headers()
            .get(http_client::http::header::CONTENT_LENGTH)
            .and_then(|length| length.to_str().ok()?.parse::<u64>().ok())
            .filter(|length| *length > 0);

        let mut file = smol::fs::File::create(destination).await?;
        let mut hasher = Sha256::new();
        let mut buffer = vec![0; 64 * 1024];
        let mut downloaded_bytes = 0;
        let mut reported_percent = 0;
        loop {
            let count = response
                .body_mut()
                .read(&mut buffer)
                .await
                .context("the download was interrupted")?;
            let Some(chunk) = buffer.get(..count).filter(|chunk| !chunk.is_empty()) else {
                break;
            };
            hasher.update(chunk);
            file.write_all(chunk).await?;
            downloaded_bytes += count as u64;
            if let Some(total_bytes) = total_bytes {
                let percent = (downloaded_bytes * 100 / total_bytes).min(100);
                if percent != reported_percent {
                    reported_percent = percent;
                    on_progress(percent as f32 / 100.);
                }
            }
        }
        file.flush().await?;
        file.sync_all().await?;

        let sha256 = format!("{:x}", hasher.finalize());
        anyhow::ensure!(
            sha256.eq_ignore_ascii_case(&self.installer_sha256),
            "the download is damaged"
        );
        Ok(())
    }

    /// Replaces the app with the one in the downloaded disk image. It can run meanwhile, and is the
    /// new version once it starts again.
    #[cfg(target_os = "macos")]
    pub async fn install(&self, disk_image: &Path, app: &Path) -> Result<()> {
        // The image can only be ejected if its folder is not deleted before.
        let mount_folder = tempfile::Builder::new()
            .prefix("kaido-update-image-")
            .tempdir()?;
        run("hdiutil", |command| {
            command
                .args(["attach", "-nobrowse", "-readonly", "-noautoopen"])
                .arg("-mountpoint")
                .arg(mount_folder.path())
                .arg(disk_image)
        })
        .await
        .context("could not open the disk image")?;
        let result = self
            .replace_app(&mount_folder.path().join("Kaido.app"), app)
            .await;
        crate::unmount_disk_image(mount_folder.path()).await;
        result
    }

    #[cfg(not(target_os = "macos"))]
    pub async fn install(&self, _: &Path, _: &Path) -> Result<()> {
        anyhow::bail!("Kaido can't update itself on this system")
    }

    #[cfg(target_os = "macos")]
    async fn replace_app(&self, new_app: &Path, app: &Path) -> Result<()> {
        let app = smol::fs::canonicalize(app).await?;
        anyhow::ensure!(
            app.extension().is_some_and(|extension| extension == "app"),
            "{} is not an app",
            app.display()
        );
        let parent = app.parent().context("the app is in no folder")?;
        // Next to the app, because only folders on the same disk can be swapped.
        let staging_folder = tempfile::Builder::new()
            .prefix(".kaido-update-")
            .tempdir_in(parent)
            .with_context(|| format!("Kaido is not allowed to change {}", parent.display()))?;
        let staged_app = staging_folder.path().join("Kaido.app");
        run("ditto", |command| command.arg(new_app).arg(&staged_app))
            .await
            .context("could not copy the new version")?;
        run("codesign", |command| {
            command
                .args(["--verify", "--deep", "--strict"])
                .arg(&staged_app)
        })
        .await
        .context("the new version is damaged")?;

        // Otherwise a release with a wrong version would be offered again after each update.
        let version = run("plutil", |command| {
            command
                .args(["-extract", "CFBundleShortVersionString", "raw"])
                .arg(staged_app.join("Contents/Info.plist"))
        })
        .await?;
        anyhow::ensure!(
            version.trim() == self.version.to_string(),
            "the release contains version {} instead of {}",
            version.trim(),
            self.version
        );

        swap(&staged_app, &app)
            .with_context(|| format!("Kaido is not allowed to replace {}", app.display()))?;
        log::info!("Installed Kaido {} at {}", self.version, app.display());
        if let Err(error) = staging_folder.close() {
            log::warn!("Could not delete the old version of Kaido: {error}");
        }
        Ok(())
    }
}

/// In one step, so that the app is never missing, not even if the Mac turns off.
#[cfg(target_os = "macos")]
fn swap(first: &Path, second: &Path) -> Result<()> {
    use std::{ffi::CString, os::unix::ffi::OsStrExt as _};

    let first = CString::new(first.as_os_str().as_bytes())?;
    let second = CString::new(second.as_os_str().as_bytes())?;
    // SAFETY: Both are strings that end with a zero, and live until the call returns.
    let result = unsafe { libc::renamex_np(first.as_ptr(), second.as_ptr(), libc::RENAME_SWAP) };
    if result != 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok(())
}

#[cfg(target_os = "macos")]
async fn run(
    program: &str,
    add_arguments: impl FnOnce(&mut util::command::Command) -> &mut util::command::Command,
) -> Result<String> {
    let mut command = util::command::new_command(program);
    add_arguments(&mut command);
    let output = command
        .output()
        .await
        .with_context(|| format!("could not run {program}"))?;
    anyhow::ensure!(
        output.status.success(),
        "{program} failed: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    );
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use http_client::{FakeHttpClient, Response};

    const BODY: &str = r#"{
        "tag_name": "v0.9.0",
        "body": "Notes",
        "assets": [
            {
                "name": "Kaido-aarch64.dmg",
                "browser_download_url": "https://github.com/wrath-02/kaido/releases/download/v0.9.0/Kaido-aarch64.dmg",
                "digest": "sha256:ab"
            },
            {
                "name": "Old.dmg",
                "browser_download_url": "https://github.com/wrath-02/kaido/releases/download/v0.9.0/Old.dmg",
                "digest": null
            },
            {
                "name": "Elsewhere.dmg",
                "browser_download_url": "https://example.com/Elsewhere.dmg",
                "digest": "sha256:ab"
            }
        ]
    }"#;

    fn release(contents: &[u8]) -> KaidoRelease {
        KaidoRelease {
            version: Version::new(0, 9, 0),
            notes: String::new(),
            installer_url: format!("{DOWNLOAD_URL_PREFIX}v0.9.0/Kaido-aarch64.dmg"),
            installer_sha256: format!("{:X}", Sha256::digest(contents)),
        }
    }

    #[test]
    fn test_reads_a_release() {
        let read = |name| read_release(BODY.as_bytes(), name);
        let release = read("Kaido-aarch64.dmg").unwrap().unwrap();
        assert_eq!(release.version, Version::new(0, 9, 0));
        assert_eq!(release.notes, "Notes");
        assert_eq!(release.installer_sha256, "ab");

        assert_eq!(read("Kaido-x86_64.exe").unwrap(), None, "not uploaded yet");
        assert!(read("Old.dmg").is_err(), "no checksum");
        assert!(read("Elsewhere.dmg").is_err(), "not from Kaido's releases");
    }

    #[test]
    fn test_compares_versions() {
        let release = release(b"");
        for (installed, is_newer) in [
            ("0.8.0\n", true),
            ("0.8.0+", true),
            ("0.9.0", false),
            ("0.9.0+\n", false),
            ("0.10.0", false),
        ] {
            assert_eq!(release.is_newer_than(installed).unwrap(), is_newer);
        }
        assert!(release.is_newer_than("dev").is_err());
    }

    #[gpui::test]
    async fn test_checks_what_was_downloaded(cx: &mut gpui::TestAppContext) {
        cx.background_executor.allow_parking();
        let http_client = FakeHttpClient::create(|_| async {
            Ok(Response::builder()
                .header("Content-Length", "5")
                .body("hello".into())?)
        });
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("Kaido.dmg");

        let mut progress = Vec::new();
        release(b"hello")
            .download(&*http_client, &file, |fraction| progress.push(fraction))
            .await
            .unwrap();
        assert_eq!(std::fs::read(&file).unwrap(), b"hello");
        assert_eq!(progress, [1.]);

        let error = release(b"other")
            .download(&*http_client, &file, |_| {})
            .await
            .unwrap_err();
        assert_eq!(error.to_string(), "the download is damaged");
    }

    #[cfg(target_os = "macos")]
    #[gpui::test]
    async fn test_replaces_the_app(cx: &mut gpui::TestAppContext) {
        cx.background_executor.allow_parking();
        let folder = tempfile::tempdir().unwrap();
        let create_app = |parent: &Path, version: &str| {
            let contents = parent.join("Kaido.app/Contents");
            std::fs::create_dir_all(contents.join("MacOS")).unwrap();
            std::fs::copy("/usr/bin/true", contents.join("MacOS/zed")).unwrap();
            std::fs::write(
                contents.join("Info.plist"),
                format!(
                    r#"<?xml version="1.0" encoding="UTF-8"?><plist version="1.0"><dict>
                    <key>CFBundleExecutable</key><string>zed</string>
                    <key>CFBundleIdentifier</key><string>test.kaido</string>
                    <key>CFBundleShortVersionString</key><string>{version}</string>
                    </dict></plist>"#
                ),
            )
            .unwrap();
        };
        let image_folder = folder.path().join("image");
        let applications = folder.path().join("Applications");
        create_app(&image_folder, "0.9.0");
        create_app(&applications, "0.8.0");
        std::fs::write(applications.join("Kaido.app/Contents/old"), "").unwrap();
        run("codesign", |command| {
            command
                .args(["--force", "--sign", "-"])
                .arg(image_folder.join("Kaido.app"))
        })
        .await
        .unwrap();
        let disk_image = folder.path().join("Kaido.dmg");
        run("hdiutil", |command| {
            command
                .args(["create", "-volname", "Kaido", "-srcfolder"])
                .arg(&image_folder)
                .arg(&disk_image)
        })
        .await
        .unwrap();

        let app = applications.join("Kaido.app");
        let installed_version =
            || std::fs::read_to_string(app.join("Contents/Info.plist")).unwrap();
        let mut wrong_release = release(b"");
        wrong_release.version = Version::new(1, 0, 0);
        assert!(wrong_release.install(&disk_image, &app).await.is_err());
        assert!(installed_version().contains("0.8.0"), "nothing has changed");

        release(b"").install(&disk_image, &app).await.unwrap();
        assert!(installed_version().contains("0.9.0"));
        assert!(!app.join("Contents/old").exists());
        assert_eq!(
            std::fs::read_dir(&applications).unwrap().count(),
            1,
            "nothing is left behind"
        );
    }
}

use std::io::Write as _;
use std::path::PathBuf;

use anyhow::Result;
use clap::Parser;
use theme_settings::ThemeFamilyContent;

#[derive(Parser)]
#[command(author, version, about, long_about = None)]
struct Args {
    /// The path to the theme to import.
    theme_path: PathBuf,

    /// The path to write the output to.
    #[arg(long, short)]
    output: Option<PathBuf>,
}

fn main() -> Result<()> {
    let args = Args::parse();
    let app = gpui_platform::headless();
    let fs = fs::RealFs::new(None, app.background_executor());
    let theme =
        futures::executor::block_on(theme_importer::import_theme(fs.as_ref(), &args.theme_path))?;
    let family = ThemeFamilyContent {
        name: theme.name.clone(),
        author: String::new(),
        themes: vec![theme],
    };
    let json = serde_json::to_string_pretty(&family)?;
    match args.output {
        Some(output) => std::fs::write(output, json)?,
        None => writeln!(std::io::stdout(), "{json}")?,
    }
    Ok(())
}

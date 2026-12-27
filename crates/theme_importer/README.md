# Theme Importer

Converts VS Code color themes. The command `theme selector: install vs code theme` uses it to install themes from [Open VSX](https://open-vsx.org), and it also works on its own:

```sh
cargo run -p theme_importer -- dark-plus-syntax-color-theme.json --output output-theme.json
```

# Pith

Pith is a minimal code editor for people who live in vim. It is a fork of [Zed](https://github.com/zed-industries/zed) (based on v1.33.0) with the AI, collaboration, calls and auto-update removed. Vim mode is on by default, and git and every editing feature are kept.

Pith is an independent project. It is not affiliated with, endorsed by or supported by Zed Industries, Inc. "Zed" is a trademark of Zed Industries.

## What is different from Zed

- **No AI.** No agent panel, assistant, edit predictions or language model settings.
- **No collaboration or calls.** No channels, screen sharing or audio.
- **No auto-update and no telemetry.**
- **Vim everywhere**, on by default.
- **No project panel.** Press `-` in normal mode to open an oil.nvim style file pane that floats on the right of the editor, so the open file stays visible. It works even when no file is open.
  - It is a vim buffer: `enter` opens, `-` goes to the parent directory, `_` goes to the project root, `g.` toggles hidden files, `ctrl-s` and `ctrl-h` open in a split, `q` and `escape` close it.
  - Edit lines to rename, add lines to create (end with `/` for a directory), and delete lines to delete (to the Trash). `dd` in one directory and `p` in another moves a file, `yy` and `p` copies it. `:w` applies the changes after a confirmation.
- **Word jumping on `gw`**, ported from hop.nvim's `HopWord`. Every word on screen gets a label, nearest first, and typing the label jumps there. It works with operators (`dgw`), in visual mode, with counts and with `.`.
- **Extensions install from git.** Pith does not use Zed's extension store. Install an extension with "Install Extension from Git URL" on the extensions page, or a local folder with "Install Dev Extension". Extensions are built locally, so Rust extensions need [rustup](https://rustup.rs).
- **Built in look.** The Dim Night theme and the Charmed Icons file icons ship with the app.

## Install (macOS)

You need Xcode, the Xcode command line tools and [rustup](https://rustup.rs). On macOS 26 also run `xcodebuild -downloadComponent MetalToolchain`. Then:

```sh
script/install-pith
```

This builds a release app, signs it ad hoc and installs `/Applications/Pith.app`. The first install copies your Zed settings, keymap, tasks, snippets and themes from `~/.config/zed` into `~/.config/pith`. After that the two editors are configured separately.

Other platforms build from the same source as Zed, but only macOS is tested.

## Licensing

Pith is a modified version of Zed. The source code is licensed primarily under GPL-3.0-or-later ([LICENSE-GPL](LICENSE-GPL)), with Apache-2.0 components where marked ([LICENSE-APACHE](LICENSE-APACHE)), the same as Zed.

Third party assets:

- The app icon and the logo in `assets/images/zed_logo.svg` are drawn from the Lucide icon `circle-dot`, under the ISC license ([crates/zed/resources/LICENSE-LUCIDE](crates/zed/resources/LICENSE-LUCIDE)).
- The file icons in `assets/icon_themes/charmed` come from [Charmed Icons](https://github.com/littensy/charmed-icons) by littensy, under the MIT license ([assets/icon_themes/charmed/LICENSE.md](assets/icon_themes/charmed/LICENSE.md)).
- Zed's own interface icons are mostly sourced from Lucide ([assets/icons/LICENSES](assets/icons/LICENSES)).

Licenses for third party Rust dependencies are tracked with [`cargo-about`](https://github.com/EmbarkStudios/cargo-about), configured in `script/licenses/zed-licenses.toml`.

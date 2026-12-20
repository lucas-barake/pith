---
title: Installing Extensions
description: "Install extensions from a git repository or a local directory, and manage them."
---

# Installing Extensions {#installing-extensions}

Extensions add functionality to Zed, including languages and themes. There is no extension store: an extension is installed from its public git repository and built on your machine.

Open the Extensions page with {#kb zed::Extensions}, or select "Zed > Extensions" from the menu bar. It lists the installed extensions.

## Installing from a Git URL

Click "Install Extension from Git URL" on the Extensions page, or run {#action zed::InstallExtensionFromGitUrl} from the command palette, and enter the repository's `http://` or `https://` URL. To install a branch or tag other than the default branch, add it after `#`:

```
https://github.com/owner/my-extension#v1.2.0
```

The repository's root must contain the extension's `extension.toml`. Zed makes a shallow clone of it and builds it like a [dev extension](./developing-extensions.md), so an extension written in Rust needs [`rustup`](https://rustup.rs) installed.

Click "Update" on an extension's card to fetch the latest commit of its branch or tag and rebuild it, or run {#action zed::UpdateGitExtensions} to update all of them. "Uninstall" removes the extension and its clone.

## Installation Location

- On macOS, extensions are installed in `~/Library/Application Support/Zed/extensions`.
- On Linux, they are installed in either `$XDG_DATA_HOME/zed/extensions` or `~/.local/share/zed/extensions`.
- On Windows, the directory is `%LOCALAPPDATA%\Zed\extensions`.

This directory contains these subdirectories:

- `installed`, which links to each installed extension's source.
- `git`, which contains the clones of the extensions installed from a git URL.
- `work` which contains files created by the extension itself, such as downloaded language servers.

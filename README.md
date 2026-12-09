# ![LiteCode logo](src-tauri/icons/32x32.png) LiteCode

A lightweight, open-source VS Code alternative built with Tauri.

**Website:** [litecode.tingyuan.nz](https://litecode.tingyuan.nz/en/) · **Download:** [GitHub Releases](https://github.com/lovetingyuan/litecode/releases)

![LiteCode v0.2.3 demo showing split editing, quick file navigation, code completion, workspace search, Git diffs, Markdown preview, and split terminals](docs/images/demo.gif)

## Why LiteCode

In the age of AI coding, a lightweight editor still has a place. LiteCode keeps the familiar feel of VS Code and the essentials close at hand, so you can open a local project, understand generated code, review changes, and refine the details yourself.

## Main features

- File and folder management, quick open, and full-text search and replace.
- Tabbed editing, split views, a command palette, and custom keyboard shortcuts.
- Syntax highlighting, code completion, navigation, diagnostics, and formatting.
- Integrated terminals with multiple tabs and split panes.
- Git source control, diff views, staging, and commits.
- Live Markdown preview, plus image, audio, and video previews.

The Windows installer adds **Open with LiteCode** to the File Explorer menus for files, folders, and folder backgrounds, and adds the `litecode` command to your user `PATH` (supporting files, folders, `-n`/`--new-window`, `-r`/`--reuse-window`, `-g`/`--goto <file:line[:col]>`, `-v`/`--version`, and `-h`/`--help`). Each context menu action opens a separate window. On Windows 11, select **Show more options** to find it. Uninstalling removes both the menu and the `PATH` entry; portable builds do not register them.

## Tech stack

Built with Tauri 2 and Rust, React and TypeScript, Monaco Editor, and xterm.js.

---

_Write by GPT._

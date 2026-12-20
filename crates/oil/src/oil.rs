#[cfg(test)]
mod oil_tests;
mod plan;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context as _, Result, anyhow};
use collections::HashMap;
use editor::{Editor, EditorEvent, SelectionEffects, scroll::Autoscroll};
use file_icons::FileIcons;
use fs::{CopyOptions, CreateOptions, Fs, RemoveOptions, RenameOptions};
use futures::StreamExt as _;
use gpui::{
    App, AppContext as _, Context, Entity, FocusHandle, Focusable, PromptLevel, Render,
    Subscription, Task, WeakEntity, Window, actions, px,
};
use language::{Buffer, Point, ToPoint as _, language_settings::SoftWrap};
use project::Project;
use ui::prelude::*;
use util::ResultExt as _;
use workspace::{OpenOptions, OpenVisible, SplitDirection, Workspace};

pub use plan::{EditedDir, EditedLine, ListedEntry, Op, PlanError, Step, plan, steps};

actions!(
    oil,
    [
        /// Opens the floating file explorer at the directory of the active file.
        Open,
        /// Closes the file explorer.
        Close,
        /// Opens the entry under the cursor: enters a directory or opens a file.
        Select,
        /// Opens the file under the cursor in a split to the right.
        SelectSplitRight,
        /// Opens the file under the cursor in a split below.
        SelectSplitDown,
        /// Shows the parent directory.
        Parent,
        /// Shows the root directory of the project.
        ProjectRoot,
        /// Shows or hides entries whose name starts with a dot.
        ToggleHidden,
        /// Reloads the listings from disk.
        Refresh,
        /// Applies the edits made in the explorer to the filesystem.
        Apply,
    ]
);

pub fn init(cx: &mut App) {
    cx.observe_new(|workspace: &mut Workspace, _, _| {
        workspace.register_action(|workspace, _: &Open, window, cx| {
            let (dir, focus_name) = active_file_location(workspace, cx);
            Oil::show(workspace, dir, focus_name, window, cx);
        });
        workspace.register_action(
            |workspace, _: &zed_actions::project_panel::ToggleFocus, window, cx| {
                if let Some(oil) = Oil::active(workspace) {
                    oil.update(cx, |oil, cx| oil.close(window, cx));
                } else {
                    let root = project_root(workspace.project(), cx);
                    Oil::show(workspace, root, None, window, cx);
                }
            },
        );
    })
    .detach();
}

fn project_root(project: &Entity<Project>, cx: &App) -> PathBuf {
    project
        .read(cx)
        .visible_worktrees(cx)
        .next()
        .map(|worktree| worktree.read(cx).abs_path().to_path_buf())
        .or_else(|| std::env::home_dir())
        .unwrap_or_else(|| PathBuf::from("/"))
}

fn active_file_location(workspace: &Workspace, cx: &App) -> (PathBuf, Option<String>) {
    let project = workspace.project().read(cx);
    let active_path = workspace
        .active_item(cx)
        .and_then(|item| item.project_path(cx))
        .and_then(|project_path| project.absolute_path(&project_path, cx));
    match active_path {
        Some(path) => match (path.parent(), path.file_name()) {
            (Some(parent), Some(name)) => (
                parent.to_path_buf(),
                Some(name.to_string_lossy().into_owned()),
            ),
            _ => (path, None),
        },
        None => (project_root(workspace.project(), cx), None),
    }
}

fn line_text(entry: &ListedEntry) -> String {
    if entry.is_dir {
        format!("{}/", entry.name)
    } else {
        entry.name.clone()
    }
}

async fn read_listing(fs: Arc<dyn Fs>, dir: PathBuf, show_hidden: bool) -> Result<Vec<ListedEntry>> {
    let mut children = fs
        .read_dir(&dir)
        .await
        .with_context(|| format!("reading {}", dir.display()))?;
    let mut entries = Vec::new();
    while let Some(child) = children.next().await {
        let child = child?;
        let Some(name) = child.file_name().map(|name| name.to_string_lossy().into_owned()) else {
            continue;
        };
        if !show_hidden && name.starts_with('.') {
            continue;
        }
        let is_dir = fs.is_dir(&child).await;
        entries.push(ListedEntry { name, is_dir });
    }
    entries.sort_by(|a, b| {
        b.is_dir
            .cmp(&a.is_dir)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            .then_with(|| a.name.cmp(&b.name))
    });
    Ok(entries)
}

/// One directory's editable listing. Each listed entry keeps two anchors at the start of
/// its line: a left-biased one that stays put when text is typed at the line start
/// (`cc`, `I`), and a right-biased one that moves past lines inserted above it (`O`, `P`).
/// Together they tell which line an entry ended up on after arbitrary vim edits.
struct DirView {
    listed: Vec<ListedEntry>,
    original_text: String,
    buffer: Entity<Buffer>,
    editor: Entity<Editor>,
    line_starts: Vec<(text::Anchor, text::Anchor)>,
    _subscription: Subscription,
}

impl DirView {
    fn new(
        listed: Vec<ListedEntry>,
        focus_name: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Oil>,
    ) -> Self {
        let original_text = listed.iter().map(line_text).collect::<Vec<_>>().join("\n");
        let buffer = cx.new(|cx| Buffer::local(original_text.clone(), cx));
        let line_starts = {
            let buffer = buffer.read(cx);
            (0..listed.len() as u32)
                .map(|row| {
                    let start = Point::new(row, 0);
                    (buffer.anchor_before(start), buffer.anchor_after(start))
                })
                .collect()
        };
        let editor = cx.new(|cx| {
            let mut editor = Editor::for_buffer(buffer.clone(), None, window, cx);
            editor.set_show_gutter(false, cx);
            editor.set_show_indent_guides(false, cx);
            editor.set_show_wrap_guides(false, cx);
            editor.set_soft_wrap_mode(SoftWrap::None, cx);
            editor.disable_scrollbars_and_minimap(window, cx);
            editor.set_completion_provider(None);
            editor
        });
        let focus_row = focus_name
            .and_then(|name| listed.iter().position(|entry| entry.name == name))
            .unwrap_or(0) as u32;
        editor.update(cx, |editor, cx| {
            editor.change_selections(
                SelectionEffects::scroll(Autoscroll::center()),
                window,
                cx,
                |selections| {
                    selections.select_ranges([Point::new(focus_row, 0)..Point::new(focus_row, 0)])
                },
            );
        });
        let subscription = cx.subscribe(&editor, |_, _, event: &EditorEvent, cx| {
            if matches!(
                event,
                EditorEvent::ScrollPositionChanged { .. } | EditorEvent::BufferEdited
            ) {
                cx.notify();
            }
        });
        Self {
            listed,
            original_text,
            buffer,
            editor,
            line_starts,
            _subscription: subscription,
        }
    }

    fn is_dirty(&self, cx: &App) -> bool {
        self.buffer.read(cx).text() != self.original_text
    }

    fn edited(&self, dir: &Path, cx: &App) -> EditedDir {
        let snapshot = self.buffer.read(cx).snapshot();
        let row_count = snapshot.max_point().row + 1;
        let mut origins = vec![None; row_count as usize];
        for (index, (left, right)) in self.line_starts.iter().enumerate() {
            let right = right.to_point(&snapshot);
            let left = left.to_point(&snapshot);
            let row = if right.column == 0 {
                Some(right.row)
            } else if left.column == 0 {
                Some(left.row)
            } else {
                None
            };
            // Deleted lines collapse onto the start of the line that followed them, so
            // when several entries land on one line the last of them is its owner.
            if let Some(row) = row {
                origins[row as usize] = Some(index);
            }
        }
        let lines = origins
            .into_iter()
            .enumerate()
            .map(|(row, origin)| {
                let row = row as u32;
                let range = Point::new(row, 0)..Point::new(row, snapshot.line_len(row));
                EditedLine {
                    text: snapshot.text_for_range(range).collect(),
                    origin,
                }
            })
            .collect();
        EditedDir {
            dir: dir.to_path_buf(),
            listed: self.listed.clone(),
            lines,
        }
    }

    fn cursor_line(&self, cx: &mut App) -> String {
        self.editor.update(cx, |editor, cx| {
            let snapshot = editor.display_snapshot(cx);
            let row = editor.selections.newest::<Point>(&snapshot).head().row;
            let buffer = self.buffer.read(cx);
            let range = Point::new(row, 0)..Point::new(row, buffer.line_len(row));
            buffer.text_for_range(range).collect::<String>()
        })
    }
}

pub struct Oil {
    workspace: WeakEntity<Workspace>,
    project: Entity<Project>,
    fs: Arc<dyn Fs>,
    focus_handle: FocusHandle,
    current: PathBuf,
    dirs: HashMap<PathBuf, DirView>,
    show_hidden: bool,
    previous_focus: Option<FocusHandle>,
    busy: bool,
    load_task: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl Oil {
    fn active(workspace: &Workspace) -> Option<Entity<Oil>> {
        workspace.center_overlay()?.clone().downcast::<Oil>().ok()
    }

    fn show(
        workspace: &mut Workspace,
        dir: PathBuf,
        focus_name: Option<String>,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) {
        if !workspace.project().read(cx).is_local() {
            workspace.show_error(
                anyhow!("The file explorer only supports local projects"),
                cx,
            );
            return;
        }
        if let Some(oil) = Self::active(workspace) {
            oil.update(cx, |oil, cx| oil.navigate(dir, focus_name, window, cx));
            return;
        }
        let previous_focus = window.focused(cx);
        let workspace_handle = cx.weak_entity();
        let project = workspace.project().clone();
        let fs = project.read(cx).fs().clone();
        let oil = cx.new(|cx| {
            let focus_handle = cx.focus_handle();
            let mut subscriptions = Vec::new();
            subscriptions.push(cx.on_focus_out(&focus_handle, window, |oil: &mut Oil, _, window, cx| {
                oil.close_if_abandoned(window, cx);
            }));
            let mut oil = Self {
                workspace: workspace_handle.clone(),
                project,
                fs,
                focus_handle,
                current: dir.clone(),
                dirs: HashMap::default(),
                show_hidden: false,
                previous_focus,
                busy: false,
                load_task: None,
                _subscriptions: subscriptions,
            };
            oil.navigate(dir, focus_name, window, cx);
            oil
        });
        let workspace_entity = cx.entity();
        oil.update(cx, |oil, cx| {
            oil._subscriptions.push(cx.subscribe_in(
                &workspace_entity,
                window,
                |oil, _, event: &workspace::Event, window, cx| {
                    if matches!(event, workspace::Event::ActiveItemChanged) {
                        oil.close_if_abandoned(window, cx);
                    }
                },
            ));
        });
        workspace.set_center_overlay(Some(oil.into()), cx);
    }

    fn is_dirty(&self, cx: &App) -> bool {
        self.dirs.values().any(|dir| dir.is_dirty(cx))
    }

    fn active_dir(&self) -> Option<&DirView> {
        self.dirs.get(&self.current)
    }

    /// Focus left the explorer. Keep it while a modal it opened (the vim command line,
    /// a confirmation) is up or while it holds unsaved edits; otherwise put it away.
    fn close_if_abandoned(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy || self.is_dirty(cx) || self.focus_handle.contains_focused(window, cx) {
            return;
        }
        let modal_open = self
            .workspace
            .update(cx, |workspace, cx| workspace.has_active_modal(window, cx))
            .unwrap_or(false);
        if !modal_open {
            self.remove(window, cx, false);
        }
    }

    fn remove(&mut self, window: &mut Window, cx: &mut Context<Self>, restore_focus: bool) {
        let previous_focus = self.previous_focus.take();
        let workspace = self.workspace.clone();
        let this = cx.entity();
        cx.defer_in(window, move |_, window, cx| {
            workspace
                .update(cx, |workspace, cx| {
                    let is_this = Oil::active(workspace).is_some_and(|oil| oil == this);
                    if is_this {
                        workspace.set_center_overlay(None, cx);
                    }
                })
                .ok();
            if restore_focus && let Some(previous_focus) = previous_focus {
                window.focus(&previous_focus, cx);
            }
        });
    }

    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.is_dirty(cx) {
            self.remove(window, cx, true);
            return;
        }
        let answer = window.prompt(
            PromptLevel::Warning,
            "Discard changes in the file explorer?",
            None,
            &["Discard", "Cancel"],
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            if answer.await == Ok(0) {
                this.update_in(cx, |this, window, cx| {
                    this.dirs.clear();
                    this.remove(window, cx, true);
                })?;
            }
            anyhow::Ok(())
        })
        .detach_and_log_err(cx);
    }

    fn navigate(
        &mut self,
        dir: PathBuf,
        focus_name: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(view) = self.dirs.get(&dir) {
            self.current = dir;
            if let Some(name) = focus_name {
                if let Some(row) = view.listed.iter().position(|entry| entry.name == name) {
                    let row = row as u32;
                    view.editor.update(cx, |editor, cx| {
                        editor.change_selections(
                            SelectionEffects::scroll(Autoscroll::center()),
                            window,
                            cx,
                            |selections| {
                                selections.select_ranges([Point::new(row, 0)..Point::new(row, 0)])
                            },
                        );
                    });
                }
            }
            self.focus_active_editor(window, cx);
            cx.notify();
            return;
        }
        let fs = self.fs.clone();
        let show_hidden = self.show_hidden;
        self.load_task = Some(cx.spawn_in(window, async move |this, cx| {
            let listing = read_listing(fs, dir.clone(), show_hidden).await;
            this.update_in(cx, |this, window, cx| match listing {
                Ok(listed) => {
                    let view = DirView::new(listed, focus_name.as_deref(), window, cx);
                    this.dirs.insert(dir.clone(), view);
                    this.current = dir;
                    this.focus_active_editor(window, cx);
                    cx.notify();
                }
                Err(error) => {
                    this.workspace
                        .update(cx, |workspace, cx| workspace.show_error(error, cx))
                        .ok();
                    if this.dirs.is_empty() {
                        this.remove(window, cx, true);
                    }
                }
            })
            .log_err();
        }));
    }

    fn focus_active_editor(&self, window: &mut Window, cx: &mut App) {
        if let Some(view) = self.active_dir() {
            window.focus(&view.editor.focus_handle(cx), cx);
        }
    }

    fn select(&mut self, split: Option<SplitDirection>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(view) = self.active_dir() else {
            return;
        };
        let line = view.cursor_line(cx);
        let name = line.trim().trim_end_matches('/');
        if name.is_empty() {
            return;
        }
        let path = self.current.join(name);
        let fs = self.fs.clone();
        cx.spawn_in(window, async move |this, cx| {
            let metadata = fs.metadata(&path).await?;
            this.update_in(cx, |this, window, cx| {
                match metadata {
                    Some(metadata) if metadata.is_dir => {
                        if split.is_none() {
                            this.navigate(path, None, window, cx);
                        }
                    }
                    Some(_) => this.open_file(path, split, window, cx),
                    None => {
                        this.workspace
                            .update(cx, |workspace, cx| {
                                workspace.show_error(
                                    anyhow!(
                                        "{} does not exist yet. Write the changes with :w first.",
                                        path.display()
                                    ),
                                    cx,
                                )
                            })
                            .ok();
                    }
                }
            })
        })
        .detach_and_log_err(cx);
    }

    fn open_file(
        &mut self,
        path: PathBuf,
        split: Option<SplitDirection>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(workspace) = self.workspace.upgrade() else {
            return;
        };
        let project = self.project.clone();
        self.previous_focus = None;
        self.remove(window, cx, false);
        window.defer(cx, move |window, cx| {
            workspace.update(cx, |workspace, cx| match split {
                None => workspace
                    .open_abs_path(
                        path,
                        OpenOptions {
                            visible: Some(OpenVisible::None),
                            ..Default::default()
                        },
                        window,
                        cx,
                    )
                    .detach_and_log_err(cx),
                Some(direction) => {
                    let project_path = Workspace::project_path_for_path(project, &path, false, cx);
                    cx.spawn_in(window, async move |workspace, cx| {
                        let (_, project_path) = project_path.await?;
                        workspace
                            .update_in(cx, |workspace, window, cx| {
                                workspace.split_path_preview(
                                    project_path,
                                    false,
                                    Some(direction),
                                    window,
                                    cx,
                                )
                            })?
                            .await?;
                        anyhow::Ok(())
                    })
                    .detach_and_log_err(cx);
                }
            });
        });
    }

    fn parent(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(parent) = self.current.parent().map(Path::to_path_buf) else {
            return;
        };
        let name = self
            .current
            .file_name()
            .map(|name| name.to_string_lossy().into_owned());
        self.navigate(parent, name, window, cx);
    }

    fn project_root(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let root = project_root(&self.project, cx);
        self.navigate(root, None, window, cx);
    }

    /// Re-reads every loaded directory, dropping unapplied edits after confirmation.
    fn reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let answer = self.is_dirty(cx).then(|| {
            window.prompt(
                PromptLevel::Warning,
                "Discard changes in the file explorer?",
                None,
                &["Discard", "Cancel"],
                cx,
            )
        });
        cx.spawn_in(window, async move |this, cx| {
            if let Some(answer) = answer
                && answer.await != Ok(0)
            {
                return anyhow::Ok(());
            }
            this.update_in(cx, |this, window, cx| this.reload_from_disk(window, cx))
        })
        .detach_and_log_err(cx);
    }

    fn reload_from_disk(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let focus_name = self.active_dir().map(|view| {
            view.cursor_line(cx)
                .trim()
                .trim_end_matches('/')
                .to_string()
        });
        let current = self.current.clone();
        self.dirs.clear();
        self.navigate(current, focus_name, window, cx);
    }

    fn toggle_hidden(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_dirty(cx) {
            self.workspace
                .update(cx, |workspace, cx| {
                    workspace.show_error(
                        anyhow!("Write or discard your changes before toggling hidden files"),
                        cx,
                    )
                })
                .ok();
            return;
        }
        self.show_hidden = !self.show_hidden;
        self.reload_from_disk(window, cx);
    }

    fn apply(&mut self, close_after: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let edited: Vec<EditedDir> = self
            .dirs
            .iter()
            .map(|(dir, view)| view.edited(dir, cx))
            .collect();
        let ops = match plan(&edited) {
            Ok(ops) => ops,
            Err(error) => {
                self.workspace
                    .update(cx, |workspace, cx| {
                        workspace.show_error(anyhow!("Cannot apply changes: {error}"), cx)
                    })
                    .ok();
                return;
            }
        };
        if ops.is_empty() {
            if close_after {
                self.remove(window, cx, true);
            } else {
                self.reload_from_disk(window, cx);
            }
            return;
        }
        let answer = ops.iter().any(Op::needs_confirmation).then(|| {
            let detail = ops.iter().map(ToString::to_string).collect::<Vec<_>>().join("\n");
            window.prompt(
                PromptLevel::Warning,
                &format!(
                    "Apply {} change{}?",
                    ops.len(),
                    if ops.len() == 1 { "" } else { "s" }
                ),
                Some(&detail),
                &["Apply", "Cancel"],
                cx,
            )
        });
        self.busy = true;
        let fs = self.fs.clone();
        let project = self.project.clone();
        cx.spawn_in(window, async move |this, cx| {
            if let Some(answer) = answer
                && answer.await != Ok(0)
            {
                this.update_in(cx, |this, window, cx| {
                    this.busy = false;
                    this.focus_active_editor(window, cx);
                })?;
                return anyhow::Ok(());
            }
            let result = run_steps(&steps(&ops), fs, project, cx).await;
            this.update_in(cx, |this, window, cx| {
                this.busy = false;
                if let Err(error) = &result {
                    this.workspace
                        .update(cx, |workspace, cx| {
                            workspace.show_error(anyhow!("{error:#}"), cx)
                        })
                        .ok();
                }
                if close_after && result.is_ok() {
                    this.dirs.clear();
                    this.remove(window, cx, true);
                } else {
                    this.reload_from_disk(window, cx);
                }
            })?;
            result
        })
        .detach_and_log_err(cx);
    }

    fn render_icons(&self, view: &DirView, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let (line_height, scroll_top) = view.editor.update(cx, |editor, cx| {
            let line_height = editor.style(cx).text.line_height_in_pixels(window.rem_size());
            let scroll_top = editor.snapshot(window, cx).scroll_position().y;
            (line_height, scroll_top)
        });
        let buffer = view.buffer.read(cx);
        let row_count = buffer.max_point().row + 1;
        let first_row = scroll_top.floor().max(0.) as u32;
        let visible_rows = 200.min(row_count.saturating_sub(first_row));
        let icon_size = IconSize::Small;
        let icons = (first_row..first_row + visible_rows).filter_map(|row| {
            let range = Point::new(row, 0)..Point::new(row, buffer.line_len(row));
            let text: String = buffer.text_for_range(range).collect();
            let name = text.trim();
            if name.is_empty() {
                return None;
            }
            let path = self.current.join(name.trim_end_matches('/'));
            let icon = if name.ends_with('/') {
                FileIcons::get_folder_icon(false, &path, cx)
            } else {
                FileIcons::get_icon(&path, cx)
            }?;
            let top = line_height * (row as f32 - scroll_top as f32);
            Some(
                div()
                    .absolute()
                    .left_0()
                    .w_full()
                    .top(top)
                    .h(line_height)
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(Icon::from_path(icon).size(icon_size).color(Color::Muted)),
            )
        });
        div()
            .relative()
            .h_full()
            .w(px(24.))
            .flex_none()
            .overflow_hidden()
            .children(icons.collect::<Vec<_>>())
    }
}

async fn run_steps(
    steps: &[Step],
    fs: Arc<dyn Fs>,
    project: Entity<Project>,
    cx: &mut gpui::AsyncWindowContext,
) -> Result<()> {
    for step in steps {
        match step {
            Step::Create { path, is_dir } => {
                if *is_dir {
                    fs.create_dir(path).await?;
                } else {
                    if let Some(parent) = path.parent() {
                        fs.create_dir(parent).await?;
                    }
                    fs.create_file(path, CreateOptions::default()).await?;
                }
            }
            Step::Copy { from, to, is_dir } => {
                if let Some(parent) = to.parent() {
                    fs.create_dir(parent).await?;
                }
                if *is_dir {
                    fs::copy_recursive(fs.as_ref(), from, to, CopyOptions::default()).await?;
                } else {
                    fs.copy_file(from, to, CopyOptions::default()).await?;
                }
            }
            Step::Rename { from, to } => {
                // Renaming through the project keeps open buffers attached to the file.
                let project_rename = project.update(cx, |project, cx| {
                    let source = project.find_project_path(from, cx)?;
                    let target = project.find_project_path(to, cx)?;
                    if source.worktree_id != target.worktree_id {
                        return None;
                    }
                    let entry = project.entry_for_path(&source, cx)?.id;
                    Some(project.rename_entry(entry, target, cx))
                });
                match project_rename {
                    Some(task) => {
                        task.await
                            .with_context(|| format!("renaming {}", from.display()))?;
                    }
                    None => {
                        fs.rename(
                            from,
                            to,
                            RenameOptions {
                                create_parents: true,
                                ..Default::default()
                            },
                        )
                        .await?;
                    }
                }
            }
            Step::Delete { path, is_dir } => {
                fs.trash(
                    path,
                    RemoveOptions {
                        recursive: *is_dir,
                        ignore_if_not_exists: false,
                    },
                )
                .await
                .with_context(|| format!("moving {} to the trash", path.display()))?;
            }
        }
    }
    Ok(())
}

impl Focusable for Oil {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.active_dir()
            .map(|view| view.editor.focus_handle(cx))
            .unwrap_or_else(|| self.focus_handle.clone())
    }
}

impl Render for Oil {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let border_color = cx.theme().colors().border_variant;
        let home = std::env::home_dir();
        let title = match home.as_deref().and_then(|home| self.current.strip_prefix(home).ok()) {
            Some(relative) if relative.as_os_str().is_empty() => "~/".to_string(),
            Some(relative) => format!("~/{}/", relative.display()),
            None => format!("{}/", self.current.display()).replace("//", "/"),
        };
        let dirty = self.is_dirty(cx);
        let body = self.dirs.get(&self.current).map(|view| {
            h_flex()
                .flex_1()
                .min_h_0()
                .items_start()
                .child(self.render_icons(view, window, cx))
                .child(div().flex_1().h_full().min_w_0().child(view.editor.clone()))
        });

        v_flex()
            .id("oil")
            .key_context("Oil")
            .track_focus(&self.focus_handle)
            .absolute()
            .top_2()
            .right_3()
            .bottom_2()
            .w(relative(0.4))
            .min_w(px(280.))
            .max_w(px(560.))
            .occlude()
            .elevation_3(cx)
            .overflow_hidden()
            .capture_action(cx.listener(|this, _: &vim::VimSave, window, cx| {
                cx.stop_propagation();
                this.apply(false, window, cx);
            }))
            .on_action(cx.listener(|this, _: &workspace::Save, window, cx| {
                this.apply(false, window, cx)
            }))
            .on_action(cx.listener(|this, _: &Apply, window, cx| this.apply(false, window, cx)))
            .on_action(cx.listener(|this, action: &workspace::CloseActiveItem, window, cx| {
                if action.save_intent == Some(workspace::SaveIntent::Save) {
                    this.apply(true, window, cx);
                } else {
                    this.close(window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &Close, window, cx| this.close(window, cx)))
            .on_action(cx.listener(|this, _: &Select, window, cx| this.select(None, window, cx)))
            .on_action(cx.listener(|this, _: &SelectSplitRight, window, cx| {
                this.select(Some(SplitDirection::Right), window, cx)
            }))
            .on_action(cx.listener(|this, _: &SelectSplitDown, window, cx| {
                this.select(Some(SplitDirection::Down), window, cx)
            }))
            .on_action(cx.listener(|this, _: &Parent, window, cx| this.parent(window, cx)))
            .on_action(cx.listener(|this, _: &ProjectRoot, window, cx| {
                this.project_root(window, cx)
            }))
            .on_action(cx.listener(|this, _: &ToggleHidden, window, cx| {
                this.toggle_hidden(window, cx)
            }))
            .on_action(cx.listener(|this, _: &Refresh, window, cx| this.reload(window, cx)))
            .child(
                h_flex()
                    .px_2()
                    .py_1()
                    .gap_1()
                    .border_b_1()
                    .border_color(border_color)
                    .child(
                        Label::new(title)
                            .size(LabelSize::Small)
                            .color(Color::Muted)
                            .truncate(),
                    )
                    .when(dirty, |this| {
                        this.child(Label::new("[+]").size(LabelSize::Small).color(Color::Modified))
                    }),
            )
            .child(v_flex().flex_1().min_h_0().py_1().children(body))
    }
}

mod listing;
#[cfg(test)]
mod oil_tests;
mod plan;
mod render;
mod save;
#[cfg(test)]
mod save_tests;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow};
use collections::HashMap;
use editor::Editor;
use fs::Fs;
use futures::StreamExt as _;
use gpui::{
    App, AppContext as _, ClipboardItem, Context, DismissEvent, Entity, FocusHandle, Focusable,
    Pixels, PromptLevel, Subscription, Task, WeakEntity, Window, actions,
};
use language::Point;
use project::Project;
use search::BufferSearchBar;
use ui::prelude::*;
use util::ResultExt as _;
use vim::Mode;
use workspace::{OpenOptions, OpenVisible, SplitDirection, ToolbarItemView as _, Workspace};

use listing::{Clips, Listing};
use plan::{ListedEntry, Op, PlanError, final_path, plan, steps};
use render::DraggedEntries;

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
        /// Renames the entry under the cursor.
        Rename,
        /// Finishes typing a name.
        FinishRename,
        /// Adds a file next to the entry under the cursor.
        NewFile,
        /// Adds a folder next to the entry under the cursor.
        NewFolder,
        /// Copies the entry under the cursor under a new name.
        Duplicate,
        /// Takes the selected entries out of the listing, which moves them to the trash.
        Trash,
        /// Copies the full path of the selected entries.
        CopyPath,
    ]
);

pub fn init(cx: &mut App) {
    cx.set_global(Clips::default());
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

const DRAG_OPEN_DELAY: Duration = Duration::from_millis(600);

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

/// Path from `dir` to `path`, climbing with `..` where needed.
fn relative_path(dir: &Path, path: &Path) -> String {
    let shared = dir
        .components()
        .zip(path.components())
        .take_while(|(a, b)| a == b)
        .count();
    let climbs = dir.components().skip(shared).map(|_| "..".to_string());
    let descends = path
        .components()
        .skip(shared)
        .map(|part| part.as_os_str().to_string_lossy().into_owned());
    climbs.chain(descends).collect::<Vec<_>>().join("/")
}

/// The part of a line to select for renaming: the name without its folder or extension.
fn stem_range(text: &str) -> std::ops::Range<usize> {
    let name_end = text.trim_end_matches('/').len();
    let start = text[..name_end].rfind('/').map_or(0, |slash| slash + 1);
    let end = if text.ends_with('/') {
        name_end
    } else {
        match text[start..name_end].rfind('.') {
            Some(dot) if dot > 0 => start + dot,
            _ => name_end,
        }
    };
    start..end
}

struct Menu {
    menu: Entity<ui::ContextMenu>,
    position: gpui::Point<Pixels>,
    _subscription: Subscription,
}

pub struct Oil {
    workspace: WeakEntity<Workspace>,
    project: Entity<Project>,
    fs: Arc<dyn Fs>,
    focus_handle: FocusHandle,
    current: PathBuf,
    dirs: HashMap<PathBuf, Listing>,
    pending: Result<Vec<Op>, PlanError>,
    /// The row of a name that is being typed after Rename, New File or New Folder, so enter
    /// finishes it.
    naming: Option<u32>,
    menu: Option<Menu>,
    search_bar: Entity<BufferSearchBar>,
    /// The folder a drag rests on, which opens after a moment.
    drag_target: Option<(PathBuf, Task<()>)>,
    show_hidden: bool,
    /// Showing or hiding hidden files was asked for, which has to wait for the edits.
    save_first: bool,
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
            // Clicks on the header land on the pane itself, but keys belong to the listing.
            subscriptions.push(cx.on_focus(&focus_handle, window, |oil: &mut Oil, window, cx| {
                oil.focus_active_editor(window, cx);
            }));
            let languages = project.read(cx).languages().clone();
            let search_bar =
                cx.new(|cx| BufferSearchBar::new(Some(languages), window, cx).compact());
            subscriptions.push(cx.observe(&search_bar, |_, _, cx| cx.notify()));
            let mut oil = Self {
                workspace: workspace_handle.clone(),
                project,
                fs,
                focus_handle,
                current: dir.clone(),
                dirs: HashMap::default(),
                pending: Ok(Vec::new()),
                naming: None,
                menu: None,
                search_bar,
                drag_target: None,
                show_hidden: false,
                save_first: false,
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

    fn active_dir(&self) -> Option<&Listing> {
        self.dirs.get(&self.current)
    }

    /// Focus left the explorer. Keep it while a modal it opened (the vim command line,
    /// a confirmation) is up or while it holds unsaved edits; otherwise put it away.
    fn close_if_abandoned(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy || self.menu.is_some() || self.is_dirty(cx) || self.focus_handle.contains_focused(window, cx) {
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
                if let Some(row) = view.row_of(&name) {
                    view.place_cursor(row, window, cx);
                }
            }
            self.search_active_dir(window, cx);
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
                    let root = this.root_containing(&dir, cx);
                    let view =
                        Listing::new(dir.clone(), root, listed, focus_name.as_deref(), window, cx);
                    this.dirs.insert(dir.clone(), view);
                    this.current = dir;
                    this.sync(cx);
                    this.search_active_dir(window, cx);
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

    /// Points the search bar at the folder that is shown.
    fn search_active_dir(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(view) = self.active_dir() else {
            return;
        };
        let editor = view.editor.clone();
        let search_bar = self.search_bar.downgrade();
        editor.update(cx, |editor, _| {
            editor.register_addon(vim::SearchBarAddon(search_bar))
        });
        self.search_bar.update(cx, |search_bar, cx| {
            search_bar.set_active_pane_item(Some(&editor), window, cx)
        });
    }

    fn select(&mut self, split: Option<SplitDirection>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(view) = self.active_dir() else {
            return;
        };
        let row = view.cursor_row(cx);
        let path = match view.source(row) {
            Some(source) => source.path.clone(),
            None => {
                let name = view.text(row).trim().trim_end_matches('/');
                if name.is_empty() {
                    return;
                }
                self.current.join(name)
            }
        };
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
        // Unsaved edits keep the explorer open next to the file.
        if !self.is_dirty(cx) {
            self.previous_focus = None;
            self.remove(window, cx, false);
        }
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
            let row = view.cursor_row(cx);
            view.text(row).trim().trim_end_matches('/').to_string()
        });
        let current = self.current.clone();
        self.dirs.clear();
        self.pending = Ok(Vec::new());
        self.save_first = false;
        self.navigate(current, focus_name, window, cx);
    }

    fn toggle_hidden(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_dirty(cx) {
            self.save_first = true;
            cx.notify();
            return;
        }
        self.show_hidden = !self.show_hidden;
        self.reload_from_disk(window, cx);
    }

    fn apply(&mut self, close_after: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.sync(cx);
        // The bar under the listing already says what is wrong.
        let Ok(ops) = self.pending.clone() else {
            return;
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
            let root = self.root_containing(&self.current, cx);
            let detail = ops
                .iter()
                .map(|op| op.describe(root.as_deref()))
                .collect::<Vec<_>>()
                .join("\n");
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
        self.set_read_only(true, cx);
        let fs = self.fs.clone();
        let project = self.project.clone();
        cx.spawn_in(window, async move |this, cx| {
            if let Some(answer) = answer
                && answer.await != Ok(0)
            {
                this.update_in(cx, |this, window, cx| {
                    this.busy = false;
                    this.set_read_only(false, cx);
                    this.focus_active_editor(window, cx);
                })?;
                return anyhow::Ok(());
            }
            let result = save::run(&steps(&ops, rand::random()), fs, project, cx).await;
            this.update_in(cx, |this, window, cx| {
                this.busy = false;
                this.set_read_only(false, cx);
                if let Err(failure) = &result {
                    this.workspace
                        .update(cx, |workspace, cx| {
                            workspace.show_error(anyhow!("{failure}"), cx)
                        })
                        .ok();
                    // Everything is back where it was, so the edits still apply.
                    if failure.is_undone() {
                        this.focus_active_editor(window, cx);
                        cx.notify();
                        return;
                    }
                } else {
                    cx.global_mut::<Clips>().follow(&ops);
                    let kept = this
                        .current
                        .ancestors()
                        .find_map(|dir| final_path(&ops, dir));
                    this.current = kept.unwrap_or_else(|| this.current.clone());
                }
                if close_after && result.is_ok() {
                    this.dirs.clear();
                    this.remove(window, cx, true);
                } else {
                    this.reload_from_disk(window, cx);
                }
            })?;
            result.map_err(|failure| anyhow!("{failure}"))
        })
        .detach_and_log_err(cx);
    }

    /// Edits made while a save runs would be lost when the listing is read again.
    fn set_read_only(&self, read_only: bool, cx: &mut Context<Self>) {
        for view in self.dirs.values() {
            view.editor
                .update(cx, |editor, _| editor.set_read_only(read_only));
        }
        cx.notify();
    }

    fn root_containing(&self, dir: &Path, cx: &App) -> Option<PathBuf> {
        self.project
            .read(cx)
            .visible_worktrees(cx)
            .map(|worktree| worktree.read(cx).abs_path().to_path_buf())
            .filter(|root| dir.starts_with(root))
            .max_by_key(|root| root.components().count())
    }

    /// Catches up with an edit in any listing, whether it came from the keyboard or the mouse.
    fn sync(&mut self, cx: &mut Context<Self>) {
        for view in self.dirs.values_mut() {
            view.sync(cx);
        }
        for view in self.dirs.values() {
            view.fade_slashes(cx);
        }
        self.save_first = false;
        self.update_pending(cx);
    }

    fn update_pending(&mut self, cx: &mut Context<Self>) {
        let mut edited = self.dirs.values().map(Listing::edited).collect::<Vec<_>>();
        edited.sort_by(|a, b| a.dir.cmp(&b.dir));
        self.pending = plan(&edited);
        cx.notify();
    }

    fn view_of(&mut self, editor: &Entity<Editor>) -> Option<&mut Listing> {
        self.dirs.values_mut().find(|view| view.editor == *editor)
    }

    /// Remembers what copied lines stand for. A cut reports before it takes the text away, so
    /// the listing still has the lines.
    fn copied(
        &mut self,
        editor: &Entity<Editor>,
        copy_id: u64,
        ranges: &[std::ops::Range<Point>],
        cx: &mut Context<Self>,
    ) {
        if let Some(view) = self.view_of(editor) {
            let lines = view.lines_in(ranges);
            cx.global_mut::<Clips>().add(copy_id, lines);
        }
    }

    /// Where a folder is once the pending changes are saved, or `None` when it is trashed.
    fn final_dir(&self, dir: &Path) -> Option<PathBuf> {
        match &self.pending {
            Ok(ops) => final_path(ops, dir),
            Err(_) => Some(dir.to_path_buf()),
        }
    }

    fn start_naming(&mut self, row: u32, window: &mut Window, cx: &mut Context<Self>) {
        let Some(view) = self.active_dir() else {
            return;
        };
        let text = view.buffer.read(cx).text();
        let line = text.lines().nth(row as usize).unwrap_or_default();
        let stem = stem_range(line);
        let editor = view.editor.clone();
        vim::set_editor_mode(&editor, Mode::Insert, window, cx);
        view.select(
            Point::new(row, stem.start as u32)..Point::new(row, stem.end as u32),
            window,
            cx,
        );
        self.naming = Some(row);
        self.focus_active_editor(window, cx);
        cx.notify();
    }

    fn rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(view) = self.active_dir() else {
            return;
        };
        let row = view.cursor_row(cx);
        if view.source(row).is_some() || !view.text(row).trim().is_empty() {
            self.start_naming(row, window, cx);
        }
    }

    fn finish_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(view) = self.active_dir() {
            let row = view.cursor_row(cx);
            let editor = view.editor.clone();
            vim::set_editor_mode(&editor, Mode::Normal, window, cx);
            view.place_cursor(row, window, cx);
        }
    }

    /// Typing ended, by enter, escape or a click elsewhere.
    fn stopped_typing(
        &mut self,
        editor: &Entity<Editor>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(row) = self.naming else {
            return;
        };
        let Some(view) = self.dirs.get_mut(&self.current) else {
            return;
        };
        if view.editor != *editor || view.is_typing(cx) {
            return;
        }
        self.naming = None;
        view.finish_naming(row, window, cx);
        cx.notify();
    }

    fn new_entry(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        let current = self.current.clone();
        let Some(view) = self.dirs.get_mut(&current) else {
            return;
        };
        let row = view.cursor_row(cx);
        let row = view.insert_below(row, text, None, window, cx);
        self.start_naming(row, window, cx);
    }

    fn duplicate(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let current = self.current.clone();
        let Some(view) = self.dirs.get_mut(&current) else {
            return;
        };
        let row = view.cursor_row(cx);
        let Some(source) = view.source(row).cloned() else {
            return;
        };
        let text = view.text(row).to_string();
        let stem_end = stem_range(&text).end;
        let copy = (1..)
            .map(|number| {
                let suffix = if number == 1 {
                    " copy".to_string()
                } else {
                    format!(" copy {number}")
                };
                format!("{}{suffix}{}", &text[..stem_end], &text[stem_end..])
            })
            .find(|copy| view.lines.iter().all(|line| line.text != *copy));
        if let Some(copy) = copy {
            let row = view.insert_below(row, &copy, Some(source), window, cx);
            self.start_naming(row, window, cx);
        }
    }

    fn trash(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(view) = self.dirs.get_mut(&self.current) else {
            return;
        };
        let rows = view.selected_rows(cx);
        let row = *rows.start();
        let editor = view.editor.clone();
        view.delete_rows(rows, window, cx);
        vim::set_editor_mode(&editor, Mode::Normal, window, cx);
        view.place_cursor(row, window, cx);
    }

    fn copy_path(&mut self, cx: &mut Context<Self>) {
        let Some(view) = self.active_dir() else {
            return;
        };
        let paths = view
            .selected_rows(cx)
            .filter_map(|row| Some(view.source(row)?.path.display().to_string()))
            .collect::<Vec<_>>();
        if !paths.is_empty() {
            cx.write_to_clipboard(ClipboardItem::new_string(paths.join("\n")));
        }
    }

    /// Moves dragged entries by rewriting their lines to the new location, which is what
    /// typing the folder in front of the name does. One undo takes the move back.
    fn drop_into(
        &mut self,
        dragged: &DraggedEntries,
        target: &Path,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.drag_target = None;
        let (Some(view), Some(dir)) = (self.dirs.get(&dragged.dir), self.final_dir(&dragged.dir))
        else {
            return;
        };
        if !view.has_version(&dragged.version, cx) {
            return;
        }
        let folder = relative_path(&dir, target);
        let edits = dragged
            .rows
            .iter()
            .filter_map(|&row| {
                let text = view.text(row);
                let name_start = text
                    .trim_end_matches('/')
                    .rfind('/')
                    .map_or(0, |slash| slash + 1);
                let name = &text[name_start..];
                let moved = if folder.is_empty() {
                    name.to_string()
                } else {
                    format!("{folder}/{name}")
                };
                (moved != text)
                    .then(|| (Point::new(row, 0)..Point::new(row, text.len() as u32), moved))
            })
            .collect::<Vec<_>>();
        if !edits.is_empty() {
            view.edit(edits, window, cx);
        }
        let editor = view.editor.clone();
        let row = view.selected_rows(cx);
        vim::set_editor_mode(&editor, Mode::Normal, window, cx);
        view.place_cursor(*row.start(), window, cx);
        // The edit lives in the folder the drag began in, so undo only reaches it from there.
        self.load_task = None;
        self.navigate(dragged.dir.clone(), None, window, cx);
    }

    /// Opens a folder that a drag rests on, so entries can be carried further in or out.
    fn drag_over_dir(&mut self, dir: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        if dir == self.current || self.drag_target.as_ref().is_some_and(|(target, _)| *target == dir)
        {
            return;
        }
        let task = cx.spawn_in(window, {
            let dir = dir.clone();
            async move |this, cx| {
                cx.background_executor().timer(DRAG_OPEN_DELAY).await;
                this.update_in(cx, |this, window, cx| {
                    this.drag_target = None;
                    if cx.has_active_drag() {
                        this.navigate(dir, None, window, cx);
                    }
                })
                .ok();
            }
        });
        self.drag_target = Some((dir, task));
    }

    fn open_menu(
        &mut self,
        position: gpui::Point<Pixels>,
        on_entry: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(view) = self.active_dir() else {
            return;
        };
        let editor_focus = view.editor.focus_handle(cx);
        let menu = ui::ContextMenu::build(window, cx, |menu, _, _| {
            menu.context(editor_focus)
                .when(on_entry, |menu| {
                    menu.action("Open", Box::new(Select))
                        .action("Open to the Side", Box::new(SelectSplitRight))
                        .separator()
                        .action("Rename", Box::new(Rename))
                        .action("Duplicate", Box::new(Duplicate))
                        .action("Copy Path", Box::new(CopyPath))
                        .separator()
                })
                .action("New File", Box::new(NewFile))
                .action("New Folder", Box::new(NewFolder))
                .when(on_entry, |menu| {
                    menu.separator().action("Move to Trash", Box::new(Trash))
                })
        });
        let subscription = cx.subscribe_in(&menu, window, |this, menu, _: &DismissEvent, window, cx| {
            if menu.focus_handle(cx).contains_focused(window, cx) {
                this.focus_active_editor(window, cx);
            }
            this.menu = None;
            cx.notify();
        });
        let menu_focus = menu.focus_handle(cx);
        window.defer(cx, move |window, cx| window.focus(&menu_focus, cx));
        self.menu = Some(Menu {
            menu,
            position,
            _subscription: subscription,
        });
        cx.notify();
    }
}

impl Focusable for Oil {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.active_dir()
            .map(|view| view.editor.focus_handle(cx))
            .unwrap_or_else(|| self.focus_handle.clone())
    }
}

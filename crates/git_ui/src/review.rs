//! Reading a set of changes file by file, and sending comments on them back to
//! the agent that wrote them.

mod comment;
mod filter;
mod render;
#[cfg(test)]
mod tests;
mod thread;

use crate::review::{
    comment::{Comment, CommentRecord, Composer, MessageContext, Side},
    filter::ReviewFilter,
};
use anyhow::{Context as _, Result, anyhow};
use collections::{HashMap, HashSet};
use db::kvp::KeyValueStore;
use editor::{
    Editor, EditorEvent, EditorSettings, HiddenDiffHunkRenderer, SelectionEffects,
    SplittableEditor, ToggleSplitDiff,
    actions::{GoToHunk, GoToPreviousHunk, OpenExcerpts},
    display_map::{BlockPlacement, BlockProperties, BlockStyle, CustomBlockId},
    scroll::Autoscroll,
};
use fs::Fs;
use futures::{
    StreamExt as _,
    channel::{mpsc, oneshot},
};
use git::{
    Oid,
    repository::RepoPath,
    status::{DiffStat, FileStatus},
};
use gpui::{
    AnyWindowHandle, App, AppContext as _, ClipboardItem, Context, Entity, EventEmitter,
    FocusHandle, Focusable, SharedString, Subscription, Task, UniformListScrollHandle, WeakEntity,
    Window, actions,
};
use language::{Anchor, Capability, OffsetRangeExt as _, Point, ToPoint as _};
use multi_buffer::{MultiBuffer, MultiBufferRow, PathKey, ToPoint as _, excerpt_context_lines};
use notifications::status_toast::StatusToast;
use project::{
    Project, ProjectPath,
    git_store::{
        Repository, RepositoryEvent,
        diff_buffer_list::{BranchDiffEvent, DiffBase, DiffBufferList, LoadedDiffBuffer},
    },
    project_settings::ProjectSettings,
};
use serde::{Deserialize, Serialize};
use settings::{DiffViewStyle, Settings, SettingsStore};
use std::{
    any::{Any, TypeId},
    collections::BTreeMap,
    ops::Range,
    path::Path,
    sync::Arc,
    time::Duration,
};
use ui::{Icon, IconName, prelude::*};
use util::{ResultExt as _, rel_path::RelPath};
use workspace::{
    ItemHandle as _, ItemNavHistory, Workspace,
    item::{Item, ItemEvent},
    notifications::NotifyTaskExt,
    searchable::SearchableItemHandle,
};

pub use thread::ThreadLink;

/// How long to gather file changes before reading the files again.
const CONTENT_REFRESH_DELAY: Duration = Duration::from_millis(150);

/// Rows that a comment needs while it is being written.
const COMPOSER_ROWS: f64 = 9.;

actions!(
    review,
    [
        /// Goes to the next file of the review.
        NextFile,
        /// Goes to the previous file of the review.
        PreviousFile,
        /// Marks the file as viewed, or as not viewed.
        ToggleViewed,
        /// Marks the file as viewed and goes to the next one that is not.
        MarkViewedAndContinue,
        /// Comments on the selected lines.
        AddComment,
        /// Saves the comment that is being written.
        SaveComment,
        /// Leaves the comment that is being written.
        DismissComment,
        /// Sends every comment to the linked T3 thread, or copies them when no thread is linked.
        SendComments,
        /// Shows or hides test files.
        ToggleTests,
        /// Shows or hides the files left out by the filter of the review.
        ToggleExcluded,
        /// Shows the whole file or only its changes.
        ToggleWholeFile,
        /// Opens the file at the cursor in a normal editor.
        OpenFile,
    ]
);

pub(crate) fn register(workspace: &mut Workspace) {
    workspace.register_action(|workspace, _: &zed_actions::git::Review, window, cx| {
        let Some(repository) = workspace.project().read(cx).active_repository(cx) else {
            let error: Result<()> = Err(anyhow!("This folder is not in a Git repository"));
            Task::ready(error).detach_and_notify_err(cx.weak_entity(), window, cx);
            return;
        };
        let open = Review::open(workspace, repository, None, window, cx);
        open.detach_and_notify_err(cx.weak_entity(), window, cx);
    });
}

/// What an agent asks the user to read.
#[derive(Clone, Debug, Default)]
pub struct ReviewRequest {
    pub base: Option<String>,
    pub include: Vec<String>,
    pub exclude: Vec<String>,
    pub show_tests: bool,
    pub thread: Option<ThreadLink>,
}

/// The part of a review that outlives its tab, kept for each checkout.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct Session {
    /// The branch or commit to compare with. When missing, it is the branch
    /// that the current one was created from.
    base: Option<String>,
    include: Vec<String>,
    exclude: Vec<String>,
    /// Follows the settings when missing.
    show_tests: Option<bool>,
    show_excluded: bool,
    whole_file: Option<bool>,
    thread: Option<ThreadLink>,
    /// A hash of each viewed file, to notice when it changes afterwards.
    viewed: BTreeMap<String, u64>,
    comments: Vec<CommentRecord>,
    note: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Hidden {
    Test,
    Excluded,
}

#[derive(Clone, Debug)]
struct ReviewFile {
    path: RepoPath,
    status: FileStatus,
    rank: usize,
    hidden: Option<Hidden>,
}

impl ReviewFile {
    fn folder(&self) -> &str {
        folder_and_name(&self.path).0
    }

    fn name(&self) -> &str {
        folder_and_name(&self.path).1
    }
}

fn folder_and_name(path: &RepoPath) -> (&str, &str) {
    path.as_unix_str()
        .rsplit_once('/')
        .unwrap_or(("", path.as_unix_str()))
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Row {
    Folder { path: SharedString, files: usize },
    File(usize),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Direction {
    Next,
    Previous,
}

/// Where to put the cursor in a file that was just opened.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Landing {
    FirstChange,
    LastChange,
    /// Leave the cursor alone, for a file that is only being reloaded.
    Stay,
}

struct ShownFile {
    path: RepoPath,
    version: FileVersion,
    path_key: PathKey,
    loaded: LoadedDiffBuffer,
    _diff_subscription: Subscription,
}

/// What a file is compared with. When it changes, the diff must be loaded again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FileVersion {
    status: FileStatus,
    base: Option<Option<Oid>>,
}

pub struct Review {
    project: Entity<Project>,
    workspace: WeakEntity<Workspace>,
    repository: Entity<Repository>,
    fs: Arc<dyn Fs>,
    session: Session,
    filter: ReviewFilter,
    base: SharedString,
    list: Entity<DiffBufferList>,
    list_waiters: Vec<oneshot::Sender<()>>,
    files: Vec<ReviewFile>,
    /// Indices of the files that are not hidden, in reading order.
    shown: Vec<usize>,
    rows: Vec<Row>,
    collapsed_folders: HashSet<SharedString>,
    stats: HashMap<RepoPath, DiffStat>,
    content_hashes: HashMap<RepoPath, u64>,
    is_content_refresh_scheduled: bool,
    selected: Option<RepoPath>,
    open: Option<ShownFile>,
    open_error: Option<SharedString>,
    editor: Entity<SplittableEditor>,
    comments: Vec<Comment>,
    next_comment_id: usize,
    comment_blocks: HashMap<usize, CustomBlockId>,
    note_editor: Entity<Editor>,
    is_sending: bool,
    send_error: Option<SharedString>,
    window: AnyWindowHandle,
    focus_handle: FocusHandle,
    list_scroll_handle: UniformListScrollHandle,
    save_session: mpsc::UnboundedSender<String>,
    _load_file: Task<()>,
    _content_refresh: Task<()>,
    _base_refresh: Task<()>,
    _subscriptions: Vec<Subscription>,
}

impl Review {
    /// Opens the review of a repository, or brings up the one that is open.
    /// A request replaces the filter, while comments and viewed files stay.
    pub fn open(
        workspace: &mut Workspace,
        repository: Entity<Repository>,
        request: Option<ReviewRequest>,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) -> Task<Result<Entity<Self>>> {
        let existing = workspace
            .items_of_type::<Self>(cx)
            .find(|review| review.read(cx).repository == repository);
        if let Some(existing) = &existing
            && request.is_none()
        {
            workspace.activate_item(existing, true, true, window, cx);
            return Task::ready(Ok(existing.clone()));
        }

        let project = workspace.project().clone();
        let session_key = session_key(&repository.read(cx).work_directory_abs_path);
        let session = match &existing {
            Some(existing) => Ok(existing.update(cx, |review, cx| review.current_session(cx))),
            None => load_session(&session_key, cx),
        };
        cx.spawn_in(window, async move |workspace, cx| {
            let mut session = session?;
            let requested_base = request.as_ref().and_then(|request| request.base.clone());
            if let Some(request) = request {
                session.base = request.base;
                session.include = request.include;
                session.exclude = request.exclude;
                session.show_tests = request.show_tests.then_some(true);
                session.show_excluded = false;
                session.thread = request.thread.or(session.thread);
            }
            let filter = ReviewFilter::new(&session.include, &session.exclude)?;

            if let Some(base) = session.base.clone() {
                let check = repository.update(cx, |repository, _| {
                    repository.diff_stat_since_merge_base(base.clone().into())
                });
                if let Err(error) = check.await? {
                    if requested_base.is_some() {
                        return Err(error.context(format!("can't compare with `{base}`")));
                    }
                    // A branch chosen in an earlier review may be gone by now.
                    session.base = None;
                }
            }
            let base = match &session.base {
                Some(base) => base.clone().into(),
                None => {
                    repository
                        .update(cx, |repository, _| repository.fork_base())
                        .await??
                }
            };

            workspace.update_in(cx, |workspace, window, cx| {
                if let Some(review) = existing {
                    workspace.activate_item(&review, true, true, window, cx);
                    review.update(cx, |review, cx| {
                        review.apply_request(session, filter, base, window, cx)
                    });
                    return review;
                }
                let workspace_handle = cx.entity();
                let review = cx.new(|cx| {
                    Self::new(
                        project,
                        workspace_handle,
                        repository,
                        session_key,
                        session,
                        filter,
                        base,
                        window,
                        cx,
                    )
                });
                workspace.add_item_to_active_pane(Box::new(review.clone()), None, true, window, cx);
                review
            })
        })
    }

    fn new(
        project: Entity<Project>,
        workspace: Entity<Workspace>,
        repository: Entity<Repository>,
        session_key: String,
        mut session: Session,
        filter: ReviewFilter,
        base: SharedString,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let editor = cx.new(|cx| {
            let multibuffer = cx.new(|_| MultiBuffer::without_headers(Capability::ReadOnly));
            let editor = SplittableEditor::new(
                EditorSettings::get_global(cx).diff_view_style,
                multibuffer,
                project.clone(),
                workspace.clone(),
                window,
                cx,
            );
            editor.set_diff_hunk_renderer(Some(Arc::new(HiddenDiffHunkRenderer)), cx);
            editor.rhs_editor().update(cx, |editor, cx| {
                editor.set_read_only(true);
                editor.set_should_serialize(false, cx);
                editor.set_show_diff_review_button(true, cx);
            });
            editor
        });
        let note_editor = cx.new(|cx| {
            let mut editor = Editor::auto_height(1, 6, window, cx);
            editor.set_placeholder_text("Overall note (optional)", window, cx);
            editor.set_text(session.note.clone(), window, cx);
            editor
        });
        let git_store = project.read(cx).git_store().clone();
        let list = cx.new(|cx| {
            DiffBufferList::new(
                DiffBase::Merge {
                    base_ref: base.clone(),
                },
                git_store,
                Some(repository.clone()),
                cx,
            )
        });

        let subscriptions = vec![
            cx.subscribe_in(&list, window, |this, _, event, window, cx| match event {
                BranchDiffEvent::FileListChanged => this.file_list_changed(window, cx),
                BranchDiffEvent::DiffBaseChanged => {}
            }),
            cx.subscribe_in(
                &editor,
                window,
                |this, _, event: &EditorEvent, window, cx| {
                    if let EditorEvent::DiffReviewRequested {
                        range,
                        in_base_text,
                    } = event
                    {
                        this.comment_on(range.clone(), *in_base_text, window, cx);
                    }
                    cx.emit(event.clone());
                },
            ),
            cx.subscribe(&note_editor, |this, editor, event: &EditorEvent, cx| {
                if matches!(event, EditorEvent::BufferEdited) {
                    this.session.note = editor.read(cx).text(cx);
                    this.save(cx);
                    cx.notify();
                }
            }),
            cx.subscribe(&repository, |this, _, event, cx| {
                if matches!(
                    event,
                    RepositoryEvent::HeadChanged | RepositoryEvent::BranchListChanged
                ) {
                    this.refresh_automatic_base(cx);
                }
            }),
            cx.subscribe(&project, |this, _, event, cx| {
                if matches!(event, project::Event::WorktreeUpdatedEntries(..)) {
                    this.refresh_contents(cx);
                }
            }),
            cx.observe_global_in::<SettingsStore>(window, |this, window, cx| {
                this.update_rows(window, cx);
                this.update_split(cx);
            }),
        ];

        let comments = std::mem::take(&mut session.comments);
        let mut this = Self {
            fs: project.read(cx).fs().clone(),
            workspace: workspace.downgrade(),
            project,
            repository,
            session,
            filter,
            base,
            list,
            list_waiters: Vec::new(),
            files: Vec::new(),
            shown: Vec::new(),
            rows: Vec::new(),
            collapsed_folders: HashSet::default(),
            stats: HashMap::default(),
            content_hashes: HashMap::default(),
            is_content_refresh_scheduled: false,
            selected: None,
            open: None,
            open_error: None,
            editor,
            comments: Vec::new(),
            next_comment_id: 0,
            comment_blocks: HashMap::default(),
            note_editor,
            is_sending: false,
            send_error: None,
            window: window.window_handle(),
            focus_handle: cx.focus_handle(),
            list_scroll_handle: UniformListScrollHandle::new(),
            save_session: session_writer(session_key, cx),
            _load_file: Task::ready(()),
            _content_refresh: Task::ready(()),
            _base_refresh: Task::ready(()),
            _subscriptions: subscriptions,
        };
        for record in comments {
            this.restore_comment(record, cx);
        }
        this.save(cx);
        this
    }

    fn apply_request(
        &mut self,
        session: Session,
        filter: ReviewFilter,
        base: SharedString,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // The user may have gone on while the request was checked.
        self.session = Session {
            comments: Vec::new(),
            note: self.session.note.clone(),
            viewed: self.session.viewed.clone(),
            ..session
        };
        self.filter = filter;
        self.set_resolved_base(base, cx);
        self.update_rows(window, cx);
        self.save(cx);
    }

    fn set_base(&mut self, base: Option<SharedString>, cx: &mut Context<Self>) {
        self.session.base = base.as_ref().map(|base| base.to_string());
        self.save(cx);
        match base {
            Some(base) => self.set_resolved_base(base, cx),
            None => self.refresh_automatic_base(cx),
        }
    }

    fn set_resolved_base(&mut self, base: SharedString, cx: &mut Context<Self>) {
        self.base = base.clone();
        self.list.update(cx, |list, cx| {
            list.set_diff_base(DiffBase::Merge { base_ref: base }, cx)
        });
        cx.notify();
    }

    fn refresh_automatic_base(&mut self, cx: &mut Context<Self>) {
        if self.session.base.is_some() {
            return;
        }
        let base = self
            .repository
            .update(cx, |repository, _| repository.fork_base());
        self._base_refresh = cx.spawn(async move |this, cx| {
            let Some(base) = base.await.log_err().and_then(|base| base.log_err()) else {
                return;
            };
            this.update(cx, |this, cx| {
                if this.session.base.is_none() && this.base != base {
                    this.set_resolved_base(base, cx);
                }
            })
            .ok();
        });
    }

    /// Resolves once the list of files reflects the repository as it is now.
    pub fn listed(&mut self, cx: &mut Context<Self>) -> Task<Result<()>> {
        // The scan may still be looking for untracked files.
        let scanned = self
            .repository
            .update(cx, |repository, _| repository.barrier());
        cx.spawn(async move |this, cx| {
            scanned.await.ok();
            let listed = this.update(cx, |this, cx| {
                let (sender, listed) = oneshot::channel();
                this.list_waiters.push(sender);
                let diff_base = this.list.read(cx).diff_base().clone();
                this.list
                    .update(cx, |list, cx| list.set_diff_base(diff_base, cx));
                listed
            })?;
            listed.await?;
            this.read_with(cx, |this, cx| match this.list.read(cx).tree_diff_error() {
                Some(error) => Err(anyhow!("{error}")),
                None => Ok(()),
            })?
        })
    }

    /// A description of what the user sees, for the agent that opened the review.
    pub fn summary(&self, cx: &App) -> String {
        let count = |count: usize, one: &str, many: &str| {
            format!("{count} {}", if count == 1 { one } else { many })
        };
        let branch = match self.branch_name(cx) {
            Some(branch) => format!("`{branch}`"),
            None => "a detached commit".to_string(),
        };
        let mut lines = vec![format!(
            "Opened the review of {branch} against `{}` in {}",
            self.base,
            self.root(cx).display()
        )];

        let mut counts = count(self.shown.len(), "file shown", "files shown");
        let tests = self.hidden_count(Hidden::Test);
        if tests > 0 {
            counts += &format!(", {} hidden", count(tests, "test file", "test files"));
        }
        let excluded = self.hidden_count(Hidden::Excluded);
        if excluded > 0 {
            counts += &format!(
                ", {} left out by the filter",
                count(excluded, "file", "files")
            );
        }
        lines.push(counts);

        let paths = self
            .files
            .iter()
            .map(|file| -> &RelPath { &file.path })
            .collect::<Vec<_>>();
        let unmatched = self.filter.unmatched(&paths);
        if !unmatched.is_empty() {
            lines.push(format!(
                "No changed file matches: {}",
                unmatched
                    .iter()
                    .map(|pattern| format!("`{pattern}`"))
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        lines.push(match &self.session.thread {
            Some(thread) => format!("Comments go to the T3 thread {}", thread.name()),
            None => "No T3 thread is linked (pass --thread ID)".to_string(),
        });
        lines.join("\n")
    }

    fn root<'a>(&self, cx: &'a App) -> &'a Path {
        &self.repository.read(cx).work_directory_abs_path
    }

    fn branch_name<'a>(&self, cx: &'a App) -> Option<&'a str> {
        let branch = self.repository.read(cx).branch.as_ref()?;
        Some(branch.name())
    }

    fn hidden_count(&self, kind: Hidden) -> usize {
        self.files
            .iter()
            .filter(|file| file.hidden == Some(kind))
            .count()
    }

    fn shows_tests(&self, cx: &App) -> bool {
        self.session
            .show_tests
            .unwrap_or(!ProjectSettings::get_global(cx).git.review.hide_test_files)
    }

    fn shows_whole_file(&self, cx: &App) -> bool {
        self.session
            .whole_file
            .unwrap_or(EditorSettings::get_global(cx).file_diff.show_full_file)
    }

    // The list of files

    fn file_list_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let list = self.list.read(cx);
        if list.is_awaiting_tree_diff() {
            return;
        }
        self.files = list
            .statuses_by_path()
            .map(|statuses| {
                statuses
                    .iter()
                    .map(|entry| ReviewFile {
                        path: entry.repo_path.clone(),
                        status: entry.status,
                        rank: 0,
                        hidden: None,
                    })
                    .collect()
            })
            .unwrap_or_default();
        self.update_rows(window, cx);
        self.refresh_contents(cx);
        for waiter in self.list_waiters.drain(..) {
            waiter.send(()).ok();
        }
    }

    /// Applies the filter again, for example after a setting changed.
    fn update_rows(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let shows_tests = self.shows_tests(cx);
        let test_files = &ProjectSettings::get_global(cx).git.review.test_files;
        for file in &mut self.files {
            let path: &RelPath = &file.path;
            let rank = self.filter.rank(path);
            file.rank = rank.unwrap_or(usize::MAX);
            file.hidden = if rank.is_none() && !self.session.show_excluded {
                Some(Hidden::Excluded)
            } else if !shows_tests && test_files.is_match(path) {
                Some(Hidden::Test)
            } else {
                None
            };
        }
        self.files.sort_by(|left, right| {
            (left.rank, left.folder(), left.name()).cmp(&(right.rank, right.folder(), right.name()))
        });
        self.shown = (0..self.files.len())
            .filter(|index| self.files[*index].hidden.is_none())
            .collect();

        self.rows.clear();
        for group in self
            .shown
            .chunk_by(|left, right| self.files[*left].folder() == self.files[*right].folder())
        {
            let path = SharedString::from(self.files[group[0]].folder().to_string());
            let is_collapsed = self.collapsed_folders.contains(&path);
            self.rows.push(Row::Folder {
                path,
                files: group.len(),
            });
            if !is_collapsed {
                self.rows.extend(group.iter().copied().map(Row::File));
            }
        }

        self.reconcile_selection(window, cx);
        cx.notify();
    }

    fn reconcile_selection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.shown.is_empty() {
            self.selected = None;
            self._load_file = Task::ready(());
            self.open_error = None;
            self.close_file(cx);
            return;
        }
        let selected = self.selected.clone();
        match selected {
            Some(path) if self.shown_position(&path).is_some() => {
                let is_current = match &self.open {
                    Some(open) => {
                        open.path != path || self.version(&path, cx) == Some(open.version)
                    }
                    None => self.open_error.is_none(),
                };
                if !is_current {
                    self.load_selected_file(Landing::Stay, cx);
                }
            }
            Some(path) => {
                // The file left the list. Continue with the one after it.
                let (folder, name) = folder_and_name(&path);
                let next = self
                    .shown
                    .iter()
                    .copied()
                    .find(|index| {
                        let file = &self.files[*index];
                        (file.folder(), file.name()) > (folder, name)
                    })
                    .unwrap_or(self.shown[self.shown.len() - 1]);
                self.select_file(self.files[next].path.clone(), Landing::FirstChange, cx);
            }
            None => {
                let first = self
                    .shown
                    .iter()
                    .copied()
                    .find(|index| !self.is_viewed(&self.files[*index].path))
                    .unwrap_or(self.shown[0]);
                self.select_file(self.files[first].path.clone(), Landing::FirstChange, cx);
            }
        }
        if self.focus_handle.is_focused(window) && self.open.is_some() {
            self.focus_editor(window, cx);
        }
    }

    fn shown_position(&self, path: &RepoPath) -> Option<usize> {
        self.shown
            .iter()
            .position(|index| &self.files[*index].path == path)
    }

    fn version(&self, path: &RepoPath, cx: &App) -> Option<FileVersion> {
        let file = self.files.iter().find(|file| &file.path == path)?;
        Some(FileVersion {
            status: file.status,
            base: self.list.read(cx).base_oid_for_path(path),
        })
    }

    fn toggle_folder(&mut self, path: SharedString, window: &mut Window, cx: &mut Context<Self>) {
        if !self.collapsed_folders.remove(&path) {
            self.collapsed_folders.insert(path);
        }
        self.update_rows(window, cx);
    }

    /// Reads line counts and contents from disk, which can change without
    /// changing the list of files.
    fn refresh_contents(&mut self, cx: &mut Context<Self>) {
        if self.is_content_refresh_scheduled {
            return;
        }
        self.is_content_refresh_scheduled = true;
        self._content_refresh = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(CONTENT_REFRESH_DELAY).await;
            let Ok((stats, fs)) = this.update(cx, |this, cx| {
                this.is_content_refresh_scheduled = false;
                let base = this.base.clone();
                let stats = this.repository.update(cx, |repository, _| {
                    repository.diff_stat_since_merge_base(base)
                });
                (stats, this.fs.clone())
            }) else {
                return;
            };
            let Some(stats) = stats.await.log_err().and_then(|stats| stats.log_err()) else {
                return;
            };
            let mut stats = stats.entries.iter().cloned().collect::<HashMap<_, _>>();

            let Ok(paths) = this.read_with(cx, |this, cx| {
                let repository = this.repository.read(cx);
                this.files
                    .iter()
                    .filter(|file| {
                        !stats.contains_key(&file.path)
                            || this.session.viewed.contains_key(file.path.as_unix_str())
                    })
                    .map(|file| {
                        (
                            file.path.clone(),
                            repository.repo_path_to_abs_path(&file.path),
                        )
                    })
                    .collect::<Vec<_>>()
            }) else {
                return;
            };
            let contents = cx
                .background_spawn(async move {
                    let mut contents = Vec::with_capacity(paths.len());
                    for (path, abs_path) in paths {
                        contents.push((path, read_content(fs.as_ref(), &abs_path).await));
                    }
                    contents
                })
                .await;

            this.update(cx, |this, cx| {
                for (path, content) in contents {
                    this.content_hashes.insert(path.clone(), content.hash);
                    // Git counts no lines for files it does not track.
                    stats.entry(path).or_insert(DiffStat {
                        added: content.lines,
                        deleted: 0,
                    });
                }
                this.stats = stats;
                cx.notify();
            })
            .ok();
        });
    }

    // Viewed files

    /// Whether the user has viewed the file as it is now.
    fn is_viewed(&self, path: &RepoPath) -> bool {
        self.session
            .viewed
            .get(path.as_unix_str())
            .is_some_and(|viewed| {
                self.content_hashes
                    .get(path)
                    .is_none_or(|current| current == viewed)
            })
    }

    fn has_changed_since_viewed(&self, path: &RepoPath) -> bool {
        self.session.viewed.contains_key(path.as_unix_str()) && !self.is_viewed(path)
    }

    fn viewed_count(&self) -> usize {
        self.shown
            .iter()
            .filter(|index| self.is_viewed(&self.files[**index].path))
            .count()
    }

    fn set_viewed(&mut self, path: RepoPath, viewed: bool, cx: &mut Context<Self>) {
        if !viewed {
            self.session.viewed.remove(path.as_unix_str());
            self.save(cx);
            cx.notify();
            return;
        }
        let fs = self.fs.clone();
        let abs_path = self.repository.read(cx).repo_path_to_abs_path(&path);
        let content =
            cx.background_spawn(async move { read_content(fs.as_ref(), &abs_path).await });
        cx.spawn(async move |this, cx| {
            let content = content.await;
            this.update(cx, |this, cx| {
                this.session
                    .viewed
                    .insert(path.as_unix_str().to_string(), content.hash);
                this.content_hashes.insert(path, content.hash);
                this.save(cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn toggle_viewed(&mut self, _: &ToggleViewed, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(path) = self.selected.clone() {
            let viewed = self.is_viewed(&path);
            self.set_viewed(path, !viewed, cx);
        }
    }

    fn mark_viewed_and_continue(
        &mut self,
        _: &MarkViewedAndContinue,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(path) = self.selected.clone() else {
            return;
        };
        let position = self.shown_position(&path).unwrap_or(0);
        let next = self.shown[position..]
            .iter()
            .chain(&self.shown[..position])
            .map(|index| &self.files[*index].path)
            .find(|candidate| **candidate != path && !self.is_viewed(candidate))
            .cloned();
        self.set_viewed(path, true, cx);
        if let Some(next) = next {
            self.select_file(next, Landing::FirstChange, cx);
            self.focus_editor(window, cx);
        }
    }

    // The open file

    fn select_file(&mut self, path: RepoPath, landing: Landing, cx: &mut Context<Self>) {
        if self.collapsed_folders.is_empty() {
            self.scroll_list_to(&path);
        }
        if self.open.as_ref().is_some_and(|open| open.path == path) {
            self.selected = Some(path);
            self._load_file = Task::ready(());
            self.land(landing, cx);
            cx.notify();
            return;
        }
        self.selected = Some(path);
        self.load_selected_file(landing, cx);
    }

    fn scroll_list_to(&self, path: &RepoPath) {
        let row = self
            .rows
            .iter()
            .position(|row| matches!(row, Row::File(index) if &self.files[*index].path == path));
        if let Some(row) = row {
            self.list_scroll_handle
                .scroll_to_item(row, gpui::ScrollStrategy::Nearest);
        }
    }

    fn load_selected_file(&mut self, landing: Landing, cx: &mut Context<Self>) {
        let Some(path) = self.selected.clone() else {
            return;
        };
        self.open_error = None;
        cx.notify();
        let Some(version) = self.version(&path, cx) else {
            return;
        };
        let load = self
            .list
            .update(cx, |list, cx| list.load_buffers(cx))
            .into_iter()
            .find(|buffer| buffer.repo_path == path)
            .map(|buffer| buffer.load);
        self._load_file = cx.spawn(async move |this, cx| {
            let loaded = match load {
                Some(load) => load.await,
                None => Err(anyhow!("the file is outside of the open folder")),
            };
            this.update(cx, |this, cx| match loaded {
                Ok(loaded) => this.show_file(path, version, loaded, landing, cx),
                Err(error) => {
                    this.close_file(cx);
                    this.open_error = Some(format!("{error:#}").into());
                    cx.notify();
                }
            })
            .ok();
        });
    }

    fn close_file(&mut self, cx: &mut Context<Self>) {
        let Some(open) = self.open.take() else {
            return;
        };
        self.remove_comment_blocks(|_| true, cx);
        self.editor.update(cx, |editor, cx| {
            editor.remove_excerpts_for_path(open.path_key, cx)
        });
    }

    fn show_file(
        &mut self,
        path: RepoPath,
        version: FileVersion,
        loaded: LoadedDiffBuffer,
        landing: Landing,
        cx: &mut Context<Self>,
    ) {
        if self.version(&path, cx) != Some(version) {
            // It was compared with another version while it was loading.
            self.load_selected_file(landing, cx);
            return;
        }
        if self.open.as_ref().is_some_and(|open| open.path != path) {
            self.comments.retain(|comment| !comment.is_blank_draft());
            self.close_file(cx);
        }
        let diff_subscription = cx.subscribe(&loaded.diff, |this, _, event, cx| {
            if matches!(event, buffer_diff::BufferDiffEvent::DiffChanged(_)) {
                this.update_excerpts(cx);
            }
        });
        let buffer = loaded.display_buffer.clone();
        self.open = Some(ShownFile {
            path_key: PathKey::for_buffer(&buffer, cx),
            path: path.clone(),
            version,
            loaded,
            _diff_subscription: diff_subscription,
        });
        for comment in &mut self.comments {
            if comment.path == path
                && comment.record.side == Side::New
                && comment.position.is_none()
            {
                comment.attach(buffer.clone(), cx);
            }
        }
        self.update_split(cx);
        self.update_excerpts(cx);
        self.land(landing, cx);
        self.pass_focus_to_editor(cx);
        // The status bar shows the file of the active tab.
        cx.emit(EditorEvent::TitleChanged);
        cx.notify();
    }

    fn update_excerpts(&mut self, cx: &mut Context<Self>) {
        let Some(open) = &self.open else {
            return;
        };
        let whole_file = self.shows_whole_file(cx);
        let buffer = open.loaded.display_buffer.read(cx).snapshot();
        let diff = open.loaded.diff.read(cx).snapshot(cx);
        let base_text = diff.base_text().text();
        for comment in &mut self.comments {
            if comment.path == open.path && comment.record.side == Side::Old {
                comment.record.locate(&base_text);
            }
        }

        let hunks = diff
            .hunks_intersecting_range(
                Anchor::min_max_range_for_buffer(buffer.remote_id()),
                &buffer,
            )
            .map(|hunk| hunk.buffer_range.to_point(&buffer))
            .collect::<Vec<_>>();
        let (ranges, context_lines) = if whole_file || hunks.is_empty() {
            (vec![Point::zero()..buffer.max_point()], 0)
        } else {
            let mut ranges = hunks;
            for comment in &self.comments {
                if comment.path == open.path {
                    let (anchor, _) = comment_anchor(comment, &diff, &buffer);
                    let point = anchor.to_point(&buffer);
                    ranges.push(point..point);
                }
            }
            ranges.sort_by_key(|range| (range.start, range.end));
            (ranges, excerpt_context_lines(cx))
        };

        let path_key = open.path_key.clone();
        let display_buffer = open.loaded.display_buffer.clone();
        let diff = open.loaded.diff.clone();
        self.editor.update(cx, |editor, cx| {
            editor.update_excerpts_for_path(
                path_key,
                display_buffer,
                ranges,
                context_lines,
                diff,
                cx,
            );
            editor.rhs_editor().update(cx, |editor, cx| {
                editor.set_allow_git_diff_scrollbar_markers(whole_file, cx)
            });
        });
        self.update_comment_blocks(cx);
    }

    /// Moves the cursor once the new contents are in place.
    fn land(&mut self, landing: Landing, cx: &mut Context<Self>) {
        if landing == Landing::Stay {
            return;
        }
        let rows = self.change_rows(cx);
        let row = match landing {
            Landing::FirstChange => rows.first(),
            Landing::LastChange => rows.last(),
            Landing::Stay => None,
        }
        .copied()
        .unwrap_or(MultiBufferRow(0));
        self.go_to_row(row, cx);
    }

    /// Whether the open file exists on only one side of the diff.
    fn has_one_side(&self) -> bool {
        self.open.as_ref().is_some_and(|open| {
            matches!(open.version.base, Some(None))
                || open.version.status.is_untracked()
                || open.version.status.is_deleted()
        })
    }

    /// Splits the view as the settings say, except for files where one half
    /// would be empty.
    fn update_split(&mut self, cx: &mut Context<Self>) {
        let style = if self.has_one_side() {
            DiffViewStyle::Unified
        } else {
            EditorSettings::get_global(cx).diff_view_style
        };
        if self.editor.read(cx).diff_view_style() == style {
            return;
        }
        let editor = self.editor.clone();
        let review = cx.weak_entity();
        let window = self.window;
        cx.defer(move |cx| {
            window
                .update(cx, |_, window, cx| {
                    editor.update(cx, |editor, cx| {
                        if editor.diff_view_style() != style {
                            editor.toggle_split(&ToggleSplitDiff, window, cx);
                        }
                    });
                    // Only the unified view has rows for removed lines.
                    review.update(cx, |review, cx| review.update_comment_blocks(cx))
                })
                .flatten()
                .log_err();
        });
    }

    fn change_rows(&self, cx: &App) -> Vec<MultiBufferRow> {
        let editor = self.editor.read(cx).rhs_editor().read(cx);
        editor
            .buffer()
            .read(cx)
            .snapshot(cx)
            .diff_hunks()
            .map(|hunk| hunk.row_range.start)
            .collect()
    }

    fn go_to_row(&mut self, row: MultiBufferRow, cx: &mut Context<Self>) {
        let editor = self.editor.read(cx).rhs_editor().clone();
        let window = self.window;
        cx.defer(move |cx| {
            window
                .update(cx, |_, window, cx| {
                    editor.update(cx, |editor, cx| {
                        let point = Point::new(row.0, 0);
                        editor.change_selections(
                            SelectionEffects::scroll(Autoscroll::center()),
                            window,
                            cx,
                            |selections| selections.select_ranges([point..point]),
                        );
                    });
                })
                .log_err();
        });
    }

    fn focus_editor(&self, window: &mut Window, cx: &mut App) {
        self.editor.focus_handle(cx).focus(window, cx);
    }

    /// The review has the focus itself while it has no file to show.
    fn pass_focus_to_editor(&self, cx: &mut Context<Self>) {
        let review = cx.weak_entity();
        let window = self.window;
        cx.defer(move |cx| {
            window
                .update(cx, |_, window, cx| {
                    review.update(cx, |this, cx| {
                        if this.focus_handle.is_focused(window) {
                            this.focus_editor(window, cx);
                        }
                    })
                })
                .flatten()
                .log_err();
        });
    }

    // Navigation

    fn go_to_change(&mut self, direction: Direction, window: &mut Window, cx: &mut Context<Self>) {
        let editor = self.editor.read(cx).rhs_editor().clone();
        let row = editor.update(cx, |editor, cx| {
            let snapshot = editor.display_snapshot(cx);
            editor.selections.newest::<Point>(&snapshot).head().row
        });
        let rows = self.change_rows(cx);
        let target = match direction {
            Direction::Next => rows.into_iter().find(|change| change.0 > row),
            Direction::Previous => rows.into_iter().rfind(|change| change.0 < row),
        };
        match target {
            Some(target) => {
                self.go_to_row(target, cx);
                self.focus_editor(window, cx);
            }
            None => self.go_to_file(
                direction,
                match direction {
                    Direction::Next => Landing::FirstChange,
                    Direction::Previous => Landing::LastChange,
                },
                window,
                cx,
            ),
        }
    }

    fn go_to_file(
        &mut self,
        direction: Direction,
        landing: Landing,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let position = self
            .selected
            .as_ref()
            .and_then(|path| self.shown_position(path));
        let target = match (position, direction) {
            (Some(position), Direction::Next) => position + 1,
            (Some(position), Direction::Previous) => match position.checked_sub(1) {
                Some(position) => position,
                None => return,
            },
            (None, _) => 0,
        };
        if let Some(index) = self.shown.get(target) {
            self.select_file(self.files[*index].path.clone(), landing, cx);
            self.focus_editor(window, cx);
        }
    }

    fn next_file(&mut self, _: &NextFile, window: &mut Window, cx: &mut Context<Self>) {
        self.go_to_file(Direction::Next, Landing::FirstChange, window, cx);
    }

    fn previous_file(&mut self, _: &PreviousFile, window: &mut Window, cx: &mut Context<Self>) {
        self.go_to_file(Direction::Previous, Landing::FirstChange, window, cx);
    }

    fn next_change(&mut self, _: &GoToHunk, window: &mut Window, cx: &mut Context<Self>) {
        cx.stop_propagation();
        self.go_to_change(Direction::Next, window, cx);
    }

    fn previous_change(
        &mut self,
        _: &GoToPreviousHunk,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.stop_propagation();
        self.go_to_change(Direction::Previous, window, cx);
    }

    fn open_file(&mut self, _: &OpenFile, window: &mut Window, cx: &mut Context<Self>) {
        let editor = self.editor.read(cx).rhs_editor().clone();
        editor.update(cx, |editor, cx| {
            editor.open_excerpts(&OpenExcerpts, window, cx)
        });
    }

    fn toggle_tests(&mut self, _: &ToggleTests, window: &mut Window, cx: &mut Context<Self>) {
        self.session.show_tests = Some(!self.shows_tests(cx));
        self.save(cx);
        self.update_rows(window, cx);
    }

    fn toggle_excluded(&mut self, _: &ToggleExcluded, window: &mut Window, cx: &mut Context<Self>) {
        self.session.show_excluded = !self.session.show_excluded;
        self.save(cx);
        self.update_rows(window, cx);
    }

    fn toggle_whole_file(&mut self, _: &ToggleWholeFile, _: &mut Window, cx: &mut Context<Self>) {
        self.session.whole_file = Some(!self.shows_whole_file(cx));
        self.save(cx);
        self.update_excerpts(cx);
        cx.notify();
    }

    // Comments

    fn restore_comment(&mut self, record: CommentRecord, cx: &mut Context<Self>) {
        let Some(path) = RepoPath::new(&record.path).log_err() else {
            return;
        };
        let id = self.next_comment_id;
        self.next_comment_id += 1;
        let project_path = self
            .repository
            .read(cx)
            .repo_path_to_project_path(&path, cx);
        if record.side == Side::New
            && let Some(project_path) = project_path
        {
            let buffer = self
                .project
                .update(cx, |project, cx| project.open_buffer(project_path, cx));
            cx.spawn(async move |this, cx| {
                let buffer = buffer.await?;
                this.update(cx, |this, cx| {
                    if let Some(comment) = this.comment_mut(id)
                        && comment.position.is_none()
                    {
                        comment.attach(buffer, cx);
                        cx.notify();
                    }
                })
            })
            .detach_and_log_err(cx);
        }
        self.comments.push(Comment {
            id,
            path,
            record,
            position: None,
            composer: None,
        });
    }

    fn comment_mut(&mut self, id: usize) -> Option<&mut Comment> {
        self.comments.iter_mut().find(|comment| comment.id == id)
    }

    fn add_comment(&mut self, _: &AddComment, window: &mut Window, cx: &mut Context<Self>) {
        let editor = self.editor.read(cx).focused_editor().clone();
        editor.update(cx, |editor, cx| {
            editor.request_diff_review_for_selection(window, cx)
        });
    }

    fn comment_on(
        &mut self,
        range: Range<multi_buffer::Anchor>,
        in_base_text: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((path, side, rows)) = self.commented_lines(range, in_base_text, cx) else {
            return;
        };
        // The comment shows its lines, so the selection has done its work.
        self.editor.update(cx, |editor, cx| {
            editor.focused_editor().clone().update(cx, |editor, cx| {
                let head = editor.selections.newest_anchor().head();
                editor.change_selections(SelectionEffects::no_scroll(), window, cx, |selections| {
                    selections.select_anchor_ranges([head..head])
                });
            })
        });
        let existing = self.comments.iter().find(|comment| {
            comment.path == path && comment.record.side == side && comment.record.rows() == rows
        });
        if let Some(id) = existing.map(|comment| comment.id) {
            self.edit_comment(id, window, cx);
            return;
        }
        let Some(open) = &self.open else {
            return;
        };
        let buffer = open.loaded.display_buffer.clone();
        let text = match side {
            Side::New => buffer.read(cx).text(),
            Side::Old => open.loaded.diff.read(cx).base_text(cx).text(),
        };
        let code = text
            .split('\n')
            .skip(*rows.start() as usize)
            .take(rows.clone().count())
            .collect::<Vec<_>>()
            .join("\n");
        let id = self.next_comment_id;
        self.next_comment_id += 1;
        let mut comment = Comment {
            id,
            record: CommentRecord {
                path: path.as_unix_str().to_string(),
                side,
                start_row: *rows.start(),
                end_row: *rows.end(),
                code,
                text: String::new(),
                outdated: false,
            },
            path,
            position: None,
            composer: None,
        };
        if side == Side::New {
            comment.attach(buffer, cx);
        }
        self.comments.push(comment);
        self.edit_comment(id, window, cx);
    }

    /// The lines of one side of the diff that a selection covers. Lines that
    /// did not change belong to the new side, wherever they were selected.
    fn commented_lines(
        &self,
        range: Range<multi_buffer::Anchor>,
        in_base_text: bool,
        cx: &App,
    ) -> Option<(RepoPath, Side, std::ops::RangeInclusive<u32>)> {
        let open = self.open.as_ref()?;
        let editor = self.editor.read(cx);
        let editor = if in_base_text {
            editor.lhs_editor()?
        } else {
            editor.rhs_editor()
        };
        let snapshot = editor.read(cx).buffer().read(cx).snapshot(cx);
        let start_row = range.start.to_point(&snapshot).row;
        let end_row = range.end.to_point(&snapshot).row;
        let buffer = open.loaded.display_buffer.read(cx).snapshot();
        let diff = open.loaded.diff.read(cx).snapshot(cx);

        let mut old_rows = Vec::new();
        let mut new_rows = Vec::new();
        for info in snapshot
            .row_infos(MultiBufferRow(start_row))
            .take((end_row - start_row + 1) as usize)
        {
            let Some(row) = info.buffer_row else {
                continue;
            };
            let is_deleted = info
                .diff_status
                .is_some_and(|status| status.is_deleted() || in_base_text);
            if is_deleted {
                old_rows.push(row);
            } else if in_base_text {
                let point = diff.base_text_point_to_buffer_point(Point::new(row, 0), &buffer);
                new_rows.push(point.row);
            } else {
                new_rows.push(row);
            }
        }
        let (side, rows) = if in_base_text && !old_rows.is_empty() || new_rows.is_empty() {
            (Side::Old, old_rows)
        } else {
            (Side::New, new_rows)
        };
        Some((
            open.path.clone(),
            side,
            *rows.iter().min()?..=*rows.iter().max()?,
        ))
    }

    fn edit_comment(&mut self, id: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(comment) = self.comment_mut(id) else {
            return;
        };
        let text = comment.record.text.clone();
        if comment.composer.is_none() {
            let editor = cx.new(|cx| {
                let mut editor = Editor::auto_height(2, 16, window, cx);
                editor.set_placeholder_text("Write a comment", window, cx);
                editor.set_text(text.clone(), window, cx);
                editor.move_to_end(&Default::default(), window, cx);
                editor
            });
            let subscription = cx.subscribe(&editor, move |this, editor, event, cx| {
                if matches!(event, EditorEvent::BufferEdited) {
                    let text = editor.read(cx).text(cx);
                    if let Some(comment) = this.comment_mut(id) {
                        comment.record.text = text;
                    }
                    this.save(cx);
                    cx.notify();
                }
            });
            if let Some(comment) = self.comment_mut(id) {
                comment.composer = Some(Composer {
                    editor,
                    original: text,
                    _subscription: subscription,
                });
            }
        }
        self.update_excerpts(cx);
        self.scroll_to_comment(id, window, cx);
        if let Some(composer) = self
            .comment_mut(id)
            .and_then(|comment| comment.composer.as_ref())
        {
            composer.editor.focus_handle(cx).focus(window, cx);
        }
        cx.notify();
    }

    /// An editor does not draw blocks outside of the view, and a composer that is
    /// not drawn gets no keys: the text would go to the editor as commands.
    fn scroll_to_comment(&self, id: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(block) = self.comment_blocks.get(&id).copied() else {
            return;
        };
        let editor = self.editor.read(cx).rhs_editor().clone();
        editor.update(cx, |editor, cx| {
            let Some(row) = editor.row_for_block(block, cx) else {
                return;
            };
            let row = f64::from(row.0);
            let position = editor.snapshot(window, cx).scroll_position();
            let visible_rows = editor.visible_line_count().unwrap_or(COMPOSER_ROWS);
            let top = position.y.max(row + COMPOSER_ROWS - visible_rows).min(row);
            if top != position.y {
                editor.set_scroll_position(gpui::point(position.x, top), window, cx);
            }
        });
    }

    fn save_comment(&mut self, id: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(comment) = self.comment_mut(id) else {
            return;
        };
        if comment.is_empty() {
            self.delete_comment(id, window, cx);
            return;
        }
        comment.composer = None;
        self.save(cx);
        self.focus_editor(window, cx);
        cx.notify();
    }

    fn cancel_comment(&mut self, id: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(comment) = self.comment_mut(id) else {
            return;
        };
        if let Some(composer) = comment.composer.take() {
            comment.record.text = composer.original;
        }
        self.save_comment(id, window, cx);
    }

    fn delete_comment(&mut self, id: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.comments.retain(|comment| comment.id != id);
        self.save(cx);
        self.update_comment_blocks(cx);
        self.focus_editor(window, cx);
        cx.notify();
    }

    fn focused_composer(&self, window: &Window, cx: &App) -> Option<usize> {
        self.comments.iter().find_map(|comment| {
            let composer = comment.composer.as_ref()?;
            composer
                .editor
                .focus_handle(cx)
                .contains_focused(window, cx)
                .then_some(comment.id)
        })
    }

    fn save_focused_comment(
        &mut self,
        _: &SaveComment,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(id) = self.focused_composer(window, cx) {
            self.save_comment(id, window, cx);
        }
    }

    fn dismiss_comment(&mut self, _: &DismissComment, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.focused_composer(window, cx) else {
            return;
        };
        let is_unchanged = self.comments.iter().any(|comment| {
            comment.id == id
                && comment
                    .composer
                    .as_ref()
                    .is_some_and(|composer| composer.original == comment.record.text)
        });
        if is_unchanged {
            self.cancel_comment(id, window, cx);
        } else {
            // Escape is easy to hit by accident, so the text stays.
            self.focus_editor(window, cx);
        }
    }

    fn remove_comment_blocks(
        &mut self,
        should_remove: impl Fn(usize) -> bool,
        cx: &mut Context<Self>,
    ) {
        let removed = self
            .comment_blocks
            .extract_if(|id, _| should_remove(*id))
            .map(|(_, block)| block)
            .collect::<HashSet<_>>();
        if !removed.is_empty() {
            let editor = self.editor.read(cx).rhs_editor().clone();
            editor.update(cx, |editor, cx| editor.remove_blocks(removed, None, cx));
        }
    }

    /// Puts the comments on the open file below the lines they are about.
    fn update_comment_blocks(&mut self, cx: &mut Context<Self>) {
        for comment in &mut self.comments {
            comment.update_position(cx);
        }
        let Some(open) = &self.open else {
            return;
        };
        // Removed lines have no anchor of their own in the file, so their
        // comments are placed again whenever the diff changes.
        let kept = self
            .comments
            .iter()
            .filter(|comment| comment.path == open.path && comment.record.side == Side::New)
            .map(|comment| comment.id)
            .collect::<HashSet<_>>();
        self.remove_comment_blocks(|id| !kept.contains(&id), cx);

        let Some(open) = &self.open else {
            return;
        };
        let editor = self.editor.read(cx).rhs_editor().clone();
        let buffer = open.loaded.display_buffer.read(cx).snapshot();
        let diff = open.loaded.diff.read(cx).snapshot(cx);
        let snapshot = editor.read(cx).buffer().read(cx).snapshot(cx);
        let mut ids = Vec::new();
        let mut blocks = Vec::new();
        for comment in &self.comments {
            if comment.path != open.path || self.comment_blocks.contains_key(&comment.id) {
                continue;
            }
            let (anchor, is_above) = match removed_line_anchor(comment, &snapshot) {
                Some(anchor) => (anchor, false),
                None => {
                    let (anchor, is_above) = comment_anchor(comment, &diff, &buffer);
                    let Some(anchor) = snapshot.anchor_in_excerpt(anchor) else {
                        continue;
                    };
                    (anchor, is_above)
                }
            };
            let id = comment.id;
            let review = cx.weak_entity();
            ids.push(id);
            blocks.push(BlockProperties {
                placement: if is_above {
                    BlockPlacement::Above(anchor)
                } else {
                    BlockPlacement::Below(anchor)
                },
                height: Some(4),
                style: BlockStyle::Sticky,
                render: Arc::new(move |block| render::comment_block(&review, id, block)),
                priority: id,
            });
        }
        if !blocks.is_empty() {
            let block_ids = editor.update(cx, |editor, cx| editor.insert_blocks(blocks, None, cx));
            self.comment_blocks.extend(ids.into_iter().zip(block_ids));
        }
    }

    // Sending

    /// How many comments have something to say.
    fn written_comment_count(&self) -> usize {
        self.comments
            .iter()
            .filter(|comment| !comment.is_empty())
            .count()
    }

    fn can_send(&self) -> bool {
        !self.is_sending
            && (self.written_comment_count() > 0 || !self.session.note.trim().is_empty())
    }

    fn send_comments(&mut self, _: &SendComments, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_send() {
            return;
        }
        let mut sent = Vec::new();
        for comment in &mut self.comments {
            comment.update_position(cx);
            if !comment.is_empty() {
                sent.push((comment.id, comment.record.clone()));
            }
        }
        let order = |record: &CommentRecord| {
            let position = self
                .files
                .iter()
                .position(|file| file.path.as_unix_str() == record.path);
            (position.unwrap_or(usize::MAX), record.start_row)
        };
        sent.sort_by_key(|(_, record)| order(record));

        let note = self.session.note.clone();
        let records = sent
            .iter()
            .map(|(_, record)| record.clone())
            .collect::<Vec<_>>();
        let message = comment::message(
            MessageContext {
                branch: self.branch_name(cx),
                base: &self.base,
                root: &self.root(cx).to_string_lossy(),
            },
            &records,
            &note,
        );

        let Some(thread) = self.session.thread.clone() else {
            cx.write_to_clipboard(ClipboardItem::new_string(message));
            self.show_toast("Comments copied", cx);
            return;
        };

        self.is_sending = true;
        self.send_error = None;
        cx.notify();
        let send = cx.background_spawn({
            let thread = thread.clone();
            async move { thread.send(&message).await }
        });
        // Closing the review must not stop sent comments from being cleared.
        let review = cx.entity();
        cx.spawn_in(window, async move |_, cx| {
            let result = send.await;
            review
                .update_in(cx, |this, window, cx| {
                    this.is_sending = false;
                    match result {
                        Ok(()) => {
                            // Text written while the message was on its way stays.
                            this.comments.retain(|comment| {
                                !sent.iter().any(|(id, record)| {
                                    *id == comment.id && record.text == comment.record.text
                                })
                            });
                            if this.session.note == note {
                                this.note_editor
                                    .update(cx, |editor, cx| editor.set_text("", window, cx));
                                this.session.note.clear();
                            }
                            this.save(cx);
                            this.update_comment_blocks(cx);
                            if !this.note_editor.focus_handle(cx).is_focused(window) {
                                this.focus_editor(window, cx);
                            }
                            this.show_toast(&format!("Sent to {}", thread.name()), cx);
                        }
                        Err(error) => this.send_error = Some(format!("{error:#}").into()),
                    }
                    cx.notify();
                })
                .ok();
        })
        .detach();
    }

    fn show_toast(&self, text: &str, cx: &mut Context<Self>) {
        let toast = StatusToast::new(text.to_string(), cx, |toast, _| {
            toast.icon(
                Icon::new(IconName::Check)
                    .size(IconSize::Small)
                    .color(Color::Success),
            )
        });
        self.workspace
            .update(cx, |workspace, cx| {
                workspace.toggle_status_toast(toast, cx);
            })
            .log_err();
    }

    // Persistence

    fn current_session(&mut self, cx: &App) -> Session {
        for comment in &mut self.comments {
            comment.update_position(cx);
        }
        Session {
            comments: self
                .comments
                .iter()
                .filter(|comment| !comment.is_empty())
                .map(|comment| comment.record.clone())
                .collect(),
            ..self.session.clone()
        }
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        let session = self.current_session(cx);
        if let Some(session) = serde_json::to_string(&session).log_err() {
            self.save_session.unbounded_send(session).log_err();
        }
    }
}

/// The commented line itself, when it was removed and the unified view shows it.
fn removed_line_anchor(
    comment: &Comment,
    snapshot: &multi_buffer::MultiBufferSnapshot,
) -> Option<multi_buffer::Anchor> {
    if comment.record.side == Side::New {
        return None;
    }
    let row = snapshot.row_infos(MultiBufferRow(0)).position(|info| {
        info.buffer_row == Some(comment.record.end_row)
            && info.diff_status.is_some_and(|status| status.is_deleted())
    })?;
    Some(snapshot.anchor_before(Point::new(row as u32, 0)))
}

/// Where the block of a comment goes: a position in the file, and whether the
/// block is above that line rather than below it.
fn comment_anchor(
    comment: &Comment,
    diff: &buffer_diff::BufferDiffSnapshot,
    buffer: &language::BufferSnapshot,
) -> (Anchor, bool) {
    let row = comment.record.end_row;
    let last_row = buffer.max_point().row;
    if comment.record.side == Side::New {
        let anchor = match &comment.position {
            Some((_, range)) => range.end,
            None => buffer.anchor_before(Point::new(row.min(last_row), 0)),
        };
        return (anchor, false);
    }

    let base_text = diff.base_text();
    let offset = base_text.point_to_offset(Point::new(row.min(base_text.max_point().row), 0));
    let hunk = diff
        .hunks_intersecting_base_text_range(offset..offset, buffer)
        .find(|hunk| hunk.diff_base_byte_range.contains(&offset));
    match hunk {
        // The removed lines are drawn above the lines that replaced them.
        Some(hunk) => {
            let end = hunk.buffer_range.end.to_point(buffer);
            if end.column == 0 && end.row < last_row || last_row == 0 {
                (buffer.anchor_before(Point::new(end.row, 0)), true)
            } else {
                (buffer.anchor_before(buffer.max_point()), false)
            }
        }
        None => {
            let point = diff.base_text_point_to_buffer_point(Point::new(row, 0), buffer);
            (buffer.anchor_before(point), false)
        }
    }
}

struct Content {
    hash: u64,
    lines: u32,
}

async fn read_content(fs: &dyn Fs, path: &Path) -> Content {
    // A deleted file has no bytes to read, which is its own state to remember.
    let bytes = fs.load_bytes(path).await.unwrap_or_default();
    // FNV-1a. It is saved, so it must stay the same between versions of the app.
    let hash = bytes.iter().fold(0xcbf29ce484222325, |hash: u64, byte| {
        (hash ^ *byte as u64).wrapping_mul(0x100000001b3)
    });
    let is_binary = bytes.contains(&0);
    let lines = if is_binary || bytes.is_empty() {
        0
    } else {
        let newlines = bytes.iter().filter(|byte| **byte == b'\n').count();
        (newlines + usize::from(!bytes.ends_with(b"\n"))) as u32
    };
    Content { hash, lines }
}

fn session_key(root: &Path) -> String {
    format!("git-review:{}", root.display())
}

fn load_session(key: &str, cx: &App) -> Result<Session> {
    let Some(session) = KeyValueStore::global(cx).read_kvp(key)? else {
        return Ok(Session::default());
    };
    serde_json::from_str(&session).context("the saved review can't be read")
}

/// Saves sessions in the order they are sent, even after the review is closed.
fn session_writer(key: String, cx: &App) -> mpsc::UnboundedSender<String> {
    let (sender, mut sessions) = mpsc::unbounded::<String>();
    let store = KeyValueStore::global(cx);
    cx.background_spawn(async move {
        while let Some(mut session) = sessions.next().await {
            while let Ok(newer) = sessions.try_recv() {
                session = newer;
            }
            store.write_kvp(key.clone(), session).await.log_err();
        }
    })
    .detach();
    sender
}

impl EventEmitter<EditorEvent> for Review {}

impl Focusable for Review {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        if self.open.is_some() {
            self.editor.focus_handle(cx)
        } else {
            self.focus_handle.clone()
        }
    }
}

impl Item for Review {
    type Event = EditorEvent;

    fn tab_icon(&self, _: &Window, _: &App) -> Option<Icon> {
        Some(Icon::new(IconName::Diff).color(Color::Muted))
    }

    fn tab_content_text(&self, _: usize, _: &App) -> SharedString {
        "Review".into()
    }

    fn tab_tooltip_text(&self, cx: &App) -> Option<SharedString> {
        Some(format!("Review of {}", self.root(cx).display()).into())
    }

    fn to_item_events(event: &EditorEvent, f: &mut dyn FnMut(ItemEvent)) {
        Editor::to_item_events(event, f)
    }

    fn deactivated(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.editor
            .update(cx, |editor, cx| editor.deactivated(window, cx));
    }

    fn navigate(
        &mut self,
        data: Arc<dyn Any + Send>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        self.editor
            .update(cx, |editor, cx| editor.navigate(data, window, cx))
    }

    fn set_nav_history(
        &mut self,
        history: ItemNavHistory,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.editor
            .update(cx, |editor, cx| editor.set_nav_history(history, window, cx));
    }

    fn added_to_workspace(
        &mut self,
        workspace: &mut Workspace,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.editor.update(cx, |editor, cx| {
            editor.added_to_workspace(workspace, window, cx)
        });
    }

    fn active_project_path(&self, cx: &App) -> Option<ProjectPath> {
        self.repository
            .read(cx)
            .repo_path_to_project_path(self.selected.as_ref()?, cx)
    }

    fn for_each_project_item(
        &self,
        cx: &App,
        f: &mut dyn FnMut(gpui::EntityId, &dyn project::ProjectItem),
    ) {
        self.editor.for_each_project_item(cx, f)
    }

    fn as_searchable(&self, _: &Entity<Self>, _: &App) -> Option<Box<dyn SearchableItemHandle>> {
        Some(Box::new(self.editor.clone()))
    }

    fn act_as_type<'a>(
        &'a self,
        type_id: TypeId,
        self_handle: &'a Entity<Self>,
        cx: &'a App,
    ) -> Option<gpui::AnyEntity> {
        if type_id == TypeId::of::<Self>() {
            Some(self_handle.clone().into())
        } else if type_id == TypeId::of::<SplittableEditor>() {
            // The search bar would add a second row of the review's own controls.
            None
        } else if type_id == TypeId::of::<Editor>() {
            Some(self.editor.read(cx).rhs_editor().clone().into())
        } else {
            None
        }
    }
}

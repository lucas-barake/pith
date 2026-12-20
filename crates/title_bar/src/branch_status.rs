use gpui::{App, Context, Entity, IntoElement, Render, Subscription, WeakEntity, Window};
use platform_title_bar::TitleBarSettings;
use project::{
    Project,
    git_store::{GitStoreEvent, Repository},
};
use settings::Settings as _;
use ui::{PopoverMenu, Tooltip, prelude::*};
use workspace::{HideStatusItem, StatusItemView, Workspace, item::ItemHandle};

const MAX_BRANCH_NAME_LENGTH: usize = 40;
const MAX_SHORT_SHA_LENGTH: usize = 8;

/// The checked out branch of the active repository, as text in the status
/// line. Clicking it opens the branch picker.
pub struct BranchStatus {
    project: Entity<Project>,
    workspace: WeakEntity<Workspace>,
    _subscription: Subscription,
}

impl BranchStatus {
    pub fn new(workspace: &Workspace, cx: &mut Context<Self>) -> Self {
        let project = workspace.project().clone();
        let git_store = project.read(cx).git_store().clone();
        let subscription = cx.subscribe(&git_store, |_, _, event, cx| match event {
            GitStoreEvent::ActiveRepositoryChanged(_)
            | GitStoreEvent::RepositoryUpdated(_, _, true) => cx.notify(),
            _ => {}
        });
        Self {
            project,
            workspace: workspace.weak_handle(),
            _subscription: subscription,
        }
    }
}

fn branch_label(repository: &Repository) -> Option<(SharedString, Color, bool)> {
    let is_detached_head = repository.branch.is_none();
    let name = repository
        .branch
        .as_ref()
        .map(|branch| util::truncate_and_trailoff(branch.name(), MAX_BRANCH_NAME_LENGTH))
        .or_else(|| {
            repository
                .head_commit
                .as_ref()
                .map(|commit| commit.sha.chars().take(MAX_SHORT_SHA_LENGTH).collect())
        })?;

    let status = repository.status_summary();
    let tracked = status.index + status.worktree;
    let color = if status.conflict > 0 {
        Color::VersionControlConflict
    } else if tracked.modified > 0 {
        Color::VersionControlModified
    } else if tracked.added > 0 || status.untracked > 0 {
        Color::VersionControlAdded
    } else if tracked.deleted > 0 {
        Color::VersionControlDeleted
    } else {
        Color::Muted
    };
    Some((name.into(), color, is_detached_head))
}

impl Render for BranchStatus {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let settings = TitleBarSettings::get_global(cx);
        let repository = self.project.read(cx).active_repository(cx);
        let label = repository
            .as_ref()
            .filter(|_| settings.show_branch_name)
            .and_then(|repository| branch_label(repository.read(cx)));
        let Some((name, status_color, is_detached_head)) = label else {
            return div().hidden().into_any_element();
        };
        let color = if settings.show_branch_status_icon {
            status_color
        } else {
            Color::Muted
        };

        let workspace = self.workspace.clone();
        let tooltip_name = name.clone();
        PopoverMenu::new("status-branch-menu")
            .menu(move |window, cx| {
                git_ui_core::build_branch_picker(workspace.clone(), repository.clone(), window, cx)
            })
            .trigger_with_tooltip(
                Button::new("status-branch", name)
                    .size(ButtonSize::Compact)
                    .label_size(LabelSize::Small)
                    .color(color)
                    .tab_index(0isize),
                move |_window, cx| {
                    let meta = if is_detached_head {
                        format!("Detached HEAD: {tooltip_name}")
                    } else {
                        format!("Currently Checked Out: {tooltip_name}")
                    };
                    Tooltip::with_meta("Branch & Stash", Some(&zed_actions::git::Branch), meta, cx)
                },
            )
            .anchor(gpui::Anchor::BottomLeft)
            .into_any_element()
    }
}

impl StatusItemView for BranchStatus {
    fn set_active_pane_item(
        &mut self,
        _: Option<&dyn ItemHandle>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) {
    }

    fn hide_setting(&self, _: &App) -> Option<HideStatusItem> {
        Some(HideStatusItem::new(|settings| {
            settings.title_bar.get_or_insert_default().show_branch_name = Some(false);
        }))
    }
}

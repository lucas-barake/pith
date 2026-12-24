use super::{
    AddComment, Direction, Hidden, Landing, MarkViewedAndContinue, OpenFile, Review, Row,
    SaveComment, SendComments, ToggleExcluded, ToggleTests, ToggleViewed, ToggleWholeFile,
    folder_and_name,
};
use crate::{branch_picker, git_status_icon};
use editor::{
    DiffStyleControls, Editor,
    actions::{GoToHunk, GoToPreviousHunk},
    display_map::BlockContext,
};
use file_icons::FileIcons;
use git::status::DiffStat;
use gpui::{
    Action, AnyElement, App, Context, Entity, Focusable as _, IntoElement, MouseButton, Render,
    SharedString, WeakEntity, Window, uniform_list,
};
use std::sync::Arc;
use ui::{
    Checkbox, CommonAnimationExt as _, ContextMenu, KeyBinding, PopoverMenu, ToggleStyle, Tooltip,
    WithScrollbar as _, prelude::*,
};

const SIDEBAR_WIDTH: Rems = rems(18.75);
const COMMENT_WIDTH: Rems = rems(42.5);

impl Render for Review {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        h_flex()
            .key_context("Review")
            .track_focus(&self.focus_handle)
            .size_full()
            .items_start()
            .bg(cx.theme().colors().editor_background)
            // The editor handles these as well, but stops at the end of the file.
            .capture_action(cx.listener(Self::next_change))
            .capture_action(cx.listener(Self::previous_change))
            .on_action(cx.listener(Self::next_file))
            .on_action(cx.listener(Self::previous_file))
            .on_action(cx.listener(Self::toggle_viewed))
            .on_action(cx.listener(Self::mark_viewed_and_continue))
            .on_action(cx.listener(Self::add_comment))
            .on_action(cx.listener(Self::save_focused_comment))
            .on_action(cx.listener(Self::dismiss_comment))
            .on_action(cx.listener(Self::send_comments))
            .on_action(cx.listener(Self::toggle_tests))
            .on_action(cx.listener(Self::toggle_excluded))
            .on_action(cx.listener(Self::toggle_whole_file))
            .on_action(cx.listener(Self::open_file))
            .child(self.render_sidebar(window, cx))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .children(self.render_file_header(cx))
                    .child(self.render_content(cx)),
            )
    }
}

impl Review {
    fn render_sidebar(&self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .flex_none()
            .w(SIDEBAR_WIDTH)
            .h_full()
            .border_r_1()
            .border_color(cx.theme().colors().border)
            .child(self.render_sidebar_header(cx))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .child(
                        uniform_list(
                            "review-files",
                            self.rows.len(),
                            cx.processor(|this, range: std::ops::Range<usize>, _, cx| {
                                range
                                    .filter_map(|index| {
                                        let row = this.rows.get(index)?.clone();
                                        Some(this.render_row(index, row, cx))
                                    })
                                    .collect()
                            }),
                        )
                        .size_full()
                        .px_2()
                        .track_scroll(&self.list_scroll_handle),
                    )
                    .vertical_scrollbar_for(&self.list_scroll_handle, window, cx),
            )
            .child(self.render_hidden_files(cx))
            .child(self.render_send(cx))
    }

    fn render_sidebar_header(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let total = self.shown.len();
        let viewed = self.viewed_count();
        let progress = if total == 0 {
            0.
        } else {
            viewed as f32 / total as f32
        };
        v_flex()
            .flex_none()
            .child(
                h_flex()
                    .h_10()
                    .pl_2()
                    .pr_3()
                    .justify_between()
                    .child(self.render_base_picker(cx))
                    .child(
                        Label::new(format!("{viewed} of {total} viewed"))
                            .size(LabelSize::Small)
                            .color(Color::Muted),
                    ),
            )
            .child(
                div()
                    .h(px(2.))
                    .w_full()
                    .bg(cx.theme().colors().border)
                    .child(
                        div()
                            .h_full()
                            .w(relative(progress))
                            .bg(cx.theme().status().success),
                    ),
            )
            .pb_1()
    }

    fn render_base_picker(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let review = cx.entity();
        let label = match self.base.as_ref() {
            "HEAD" => SharedString::from("Uncommitted"),
            base => format!("vs {base}").into(),
        };
        PopoverMenu::new("review-base")
            .menu(move |window, cx| {
                let current = review.read(cx);
                let is_automatic = current.session.base.is_none();
                let is_uncommitted = current.session.base.as_deref() == Some("HEAD");
                let review = review.clone();
                Some(ContextMenu::build(window, cx, move |menu, _, _| {
                    menu.header("Compare with")
                        .toggleable_entry(
                            "Where this branch started",
                            is_automatic,
                            IconPosition::End,
                            None,
                            {
                                let review = review.clone();
                                move |_, cx| {
                                    review.update(cx, |review, cx| review.set_base(None, cx))
                                }
                            },
                        )
                        .toggleable_entry(
                            "Last commit (uncommitted changes)",
                            is_uncommitted,
                            IconPosition::End,
                            None,
                            {
                                let review = review.clone();
                                move |_, cx| {
                                    review.update(cx, |review, cx| {
                                        review.set_base(Some("HEAD".into()), cx)
                                    })
                                }
                            },
                        )
                        .separator()
                        .entry("Another Branch…", None, move |window, cx| {
                            review.update(cx, |review, cx| review.pick_branch(window, cx))
                        })
                }))
            })
            .trigger_with_tooltip(
                Button::new("review-base-trigger", label)
                    .label_size(LabelSize::Small)
                    .truncate(true)
                    .end_icon(
                        Icon::new(IconName::ChevronDown)
                            .size(IconSize::XSmall)
                            .color(Color::Muted),
                    ),
                Tooltip::text("What to Compare With"),
            )
    }

    fn pick_branch(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let review = cx.weak_entity();
        let workspace = self.workspace.clone();
        let repository = self.repository.clone();
        let selected = self.session.base.clone().map(SharedString::from);
        window.defer(cx, move |window, cx| {
            let on_select = Arc::new(
                move |branch: git::repository::Branch, _: &mut Window, cx: &mut App| {
                    review
                        .update(cx, |review, cx| {
                            review.set_base(Some(branch.name().to_string().into()), cx)
                        })
                        .ok();
                },
            );
            workspace
                .clone()
                .update(cx, |workspace_entity, cx| {
                    workspace_entity.toggle_modal(window, cx, |window, cx| {
                        branch_picker::select_modal(
                            workspace,
                            Some(repository),
                            selected,
                            on_select,
                            window,
                            cx,
                        )
                    })
                })
                .ok();
        });
    }

    fn render_row(&self, index: usize, row: Row, cx: &mut Context<Self>) -> AnyElement {
        match row {
            Row::Folder { path, files } => self.render_folder(index, path, files, cx),
            Row::File(file) => self.render_file(index, file, cx),
        }
    }

    fn render_folder(
        &self,
        index: usize,
        path: SharedString,
        files: usize,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let is_collapsed = self.collapsed_folders.contains(&path);
        let label = if path.is_empty() {
            SharedString::from("/")
        } else {
            path.clone()
        };
        h_flex()
            .id(("review-folder", index))
            .w_full()
            .h_8()
            .px_1()
            .gap_1()
            .cursor_pointer()
            .child(
                Icon::new(if is_collapsed {
                    IconName::ChevronRight
                } else {
                    IconName::ChevronDown
                })
                .size(IconSize::XSmall)
                .color(Color::Muted),
            )
            .child(
                // The end of a path says more than its start.
                Label::new(label.clone())
                    .size(LabelSize::Small)
                    .color(Color::Muted)
                    .truncate_start(),
            )
            .when(is_collapsed, |this| {
                this.child(
                    Label::new(files.to_string())
                        .size(LabelSize::Small)
                        .color(Color::Muted),
                )
            })
            .tooltip(Tooltip::text(label))
            .on_click(
                cx.listener(move |this, _, window, cx| {
                    this.toggle_folder(path.clone(), window, cx)
                }),
            )
            .into_any_element()
    }

    fn render_file(&self, index: usize, file: usize, cx: &mut Context<Self>) -> AnyElement {
        let file = &self.files[file];
        let path = file.path.clone();
        let is_selected = self.selected.as_ref() == Some(&path);
        let is_viewed = self.is_viewed(&path);
        let has_changed = self.has_changed_since_viewed(&path);
        let comments = self
            .comments
            .iter()
            .filter(|comment| comment.path == path)
            .count();
        let stat = self.stats.get(&path).copied();
        let colors = cx.theme().colors();
        let icon = FileIcons::get_icon(path.as_std_path(), cx)
            .map(Icon::from_path)
            .unwrap_or_else(|| Icon::new(IconName::File));

        h_flex()
            .id(("review-file", index))
            .w_full()
            .group("review-file")
            .h_8()
            .pl_5()
            .pr_1()
            .gap_1p5()
            .rounded_md()
            .cursor_pointer()
            .when(is_selected, |this| this.bg(colors.text.alpha(0.08)))
            .when(!is_selected, |this| {
                this.hover(|this| this.bg(colors.element_hover))
            })
            .child(icon.size(IconSize::Small).color(Color::Muted))
            .child(
                div().flex_1().min_w_0().child(
                    Label::new(file.name().to_string())
                        .color(if is_viewed && !is_selected {
                            Color::Muted
                        } else {
                            Color::Default
                        })
                        .when(file.status.is_deleted(), |label| label.strikethrough())
                        .truncate(),
                ),
            )
            .when(comments > 0, |this| {
                this.child(
                    h_flex()
                        .gap_0p5()
                        .child(
                            Icon::new(IconName::Chat)
                                .size(IconSize::XSmall)
                                .color(Color::Accent),
                        )
                        .child(
                            Label::new(comments.to_string())
                                .size(LabelSize::Small)
                                .color(Color::Accent),
                        ),
                )
            })
            .when(has_changed, |this| {
                this.child(
                    div()
                        .id(("review-file-changed", index))
                        .child(
                            Icon::new(IconName::Circle)
                                .size(IconSize::XSmall)
                                .color(Color::Warning),
                        )
                        .tooltip(Tooltip::text("Changed Since You Viewed It")),
                )
            })
            .when_some(stat.filter(|_| !is_viewed), |this, stat| {
                this.child(render_stat(stat))
            })
            .child(git_status_icon(file.status))
            .child(
                Checkbox::new(("review-file-viewed", index), is_viewed.into())
                    .style(ToggleStyle::Custom(cx.theme().colors().text_muted))
                    .tooltip(|_, cx| Tooltip::for_action("Viewed", &ToggleViewed, cx))
                    .on_click({
                        let path = path.clone();
                        cx.listener(move |this, state: &ToggleState, _, cx| {
                            cx.stop_propagation();
                            this.set_viewed(path.clone(), state.selected(), cx)
                        })
                    }),
            )
            .on_click(cx.listener(move |this, _, window, cx| {
                this.select_file(path.clone(), Landing::FirstChange, cx);
                this.focus_editor(window, cx);
            }))
            .into_any_element()
    }

    fn render_hidden_files(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let line =
            |id: &'static str, text: String, button: &'static str, action: Box<dyn Action>| {
                h_flex()
                    .h_8()
                    .justify_between()
                    .child(Label::new(text).size(LabelSize::Small).color(Color::Muted))
                    .child(
                        Button::new(id, button)
                            .label_size(LabelSize::Small)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.dispatch(action.boxed_clone(), window, cx)
                            })),
                    )
            };
        let plural = |count: usize, one: &str, many: &str| {
            format!("{count} {}", if count == 1 { one } else { many })
        };
        let tests = self.hidden_count(Hidden::Test);
        let excluded = self.hidden_count(Hidden::Excluded);
        let shows_tests = self.shows_tests(cx);
        let shows_excluded = self.session.show_excluded;
        let has_filter = !self.session.include.is_empty() || !self.session.exclude.is_empty();

        v_flex()
            .flex_none()
            .pl_3()
            .pr_1()
            .when(
                tests > 0 || excluded > 0 || shows_tests || shows_excluded,
                |this| {
                    this.py_1()
                        .border_t_1()
                        .border_color(cx.theme().colors().border)
                },
            )
            .when(tests > 0, |this| {
                this.child(line(
                    "review-show-tests",
                    format!("{} hidden", plural(tests, "test file", "test files")),
                    "Show",
                    Box::new(ToggleTests),
                ))
            })
            .when(shows_tests, |this| {
                this.child(line(
                    "review-hide-tests",
                    "Test files are shown".into(),
                    "Hide",
                    Box::new(ToggleTests),
                ))
            })
            .when(excluded > 0, |this| {
                this.child(line(
                    "review-show-excluded",
                    format!("{} left out", plural(excluded, "file", "files")),
                    "Show",
                    Box::new(ToggleExcluded),
                ))
            })
            .when(shows_excluded && has_filter, |this| {
                this.child(line(
                    "review-hide-excluded",
                    "Files left out are shown".into(),
                    "Hide",
                    Box::new(ToggleExcluded),
                ))
            })
    }

    fn render_send(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let count = self.written_comment_count();
        let (label, icon) = match (&self.session.thread, self.is_sending) {
            (_, true) => ("Sending…".to_string(), IconName::Send),
            (Some(_), _) if count > 0 => (format!("Send to T3 ({count})"), IconName::Send),
            (Some(_), _) => ("Send to T3".to_string(), IconName::Send),
            (None, _) if count > 0 => (format!("Copy Comments ({count})"), IconName::Copy),
            (None, _) => ("Copy Comments".to_string(), IconName::Copy),
        };
        let destination = match &self.session.thread {
            Some(thread) => thread.name().to_string(),
            None => "Ask your agent to open the review to link its T3 thread".to_string(),
        };
        let can_send = self.can_send();
        let colors = cx.theme().colors();

        v_flex()
            .flex_none()
            .p_3()
            .gap_2()
            .border_t_1()
            .border_color(colors.border)
            .child(
                Label::new(destination)
                    .size(LabelSize::Small)
                    .color(Color::Muted)
                    .when(self.session.thread.is_some(), |label| label.truncate()),
            )
            .child(
                div()
                    .px_2()
                    .py_1p5()
                    .rounded_md()
                    .border_1()
                    .border_color(colors.border)
                    .child(self.note_editor.clone()),
            )
            .children(
                self.send_error
                    .clone()
                    .map(|error| Label::new(error).size(LabelSize::Small).color(Color::Error)),
            )
            .child(
                Button::new("review-send", label)
                    .full_width()
                    .size(ButtonSize::Medium)
                    .style(if can_send {
                        ButtonStyle::Tinted(ui::TintColor::Accent)
                    } else {
                        ButtonStyle::Outlined
                    })
                    .start_icon(Icon::new(icon).size(IconSize::Small))
                    .disabled(!can_send)
                    .key_binding(KeyBinding::for_action(&SendComments, cx))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.send_comments(&SendComments, window, cx)
                    })),
            )
    }

    fn render_file_header(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let path = self.selected.clone()?;
        let (folder, name) = folder_and_name(&path);
        let folder = (!folder.is_empty()).then(|| format!("{folder}/"));
        let name = name.to_string();
        let is_viewed = self.is_viewed(&path);
        let has_changed = self.has_changed_since_viewed(&path);
        let stat = self.stats.get(&path).copied();
        let whole_file = self.shows_whole_file(cx);

        Some(
            h_flex()
                .flex_none()
                .h_10()
                .w_full()
                .pl_4()
                .pr_2()
                .gap_3()
                .justify_between()
                .border_b_1()
                .border_color(cx.theme().colors().border)
                .child(
                    h_flex()
                        .min_w_0()
                        .gap_2()
                        .child(
                            h_flex()
                                .min_w_0()
                                .children(folder.map(|folder| {
                                    Label::new(folder).color(Color::Muted).truncate_start()
                                }))
                                .child(Label::new(name).flex_none()),
                        )
                        .children(stat.map(render_stat))
                        .when(has_changed, |this| {
                            this.child(
                                Label::new("Changed since you viewed it")
                                    .size(LabelSize::Small)
                                    .color(Color::Warning)
                                    .flex_none(),
                            )
                        }),
                )
                .child(
                    h_flex()
                        .flex_none()
                        .gap_1()
                        .child(
                            IconButton::new("review-previous-change", IconName::ArrowUp)
                                .icon_size(IconSize::Small)
                                .tooltip(|_, cx| {
                                    Tooltip::for_action("Previous Change", &GoToPreviousHunk, cx)
                                })
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.go_to_change(Direction::Previous, window, cx)
                                })),
                        )
                        .child(
                            IconButton::new("review-next-change", IconName::ArrowDown)
                                .icon_size(IconSize::Small)
                                .tooltip(|_, cx| Tooltip::for_action("Next Change", &GoToHunk, cx))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.go_to_change(Direction::Next, window, cx)
                                })),
                        )
                        .child(
                            IconButton::new("review-whole-file", IconName::ChevronUpDown)
                                .icon_size(IconSize::Small)
                                .toggle_state(whole_file)
                                .tooltip(move |_, cx| {
                                    let label = if whole_file {
                                        "Show Only the Changes"
                                    } else {
                                        "Show the Whole File"
                                    };
                                    Tooltip::for_action(label, &ToggleWholeFile, cx)
                                })
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.toggle_whole_file(&ToggleWholeFile, window, cx)
                                })),
                        )
                        .when(!self.has_one_side(), |this| {
                            this.child(DiffStyleControls::new(self.editor.clone()))
                        })
                        .child(
                            IconButton::new("review-comment", IconName::Chat)
                                .icon_size(IconSize::Small)
                                .tooltip(|_, cx| {
                                    Tooltip::for_action(
                                        "Comment on the Selected Lines",
                                        &AddComment,
                                        cx,
                                    )
                                })
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.add_comment(&AddComment, window, cx)
                                })),
                        )
                        .child(
                            IconButton::new("review-open-file", IconName::ArrowUpRight)
                                .icon_size(IconSize::Small)
                                .tooltip(|_, cx| Tooltip::for_action("Open File", &OpenFile, cx))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.open_file(&OpenFile, window, cx)
                                })),
                        )
                        .child(
                            Button::new(
                                "review-viewed",
                                if is_viewed { "Viewed" } else { "Mark Viewed" },
                            )
                            .label_size(LabelSize::Small)
                            .style(ButtonStyle::Outlined)
                            .start_icon(Icon::new(IconName::Check).size(IconSize::Small).color(
                                if is_viewed {
                                    Color::Success
                                } else {
                                    Color::Muted
                                },
                            ))
                            .tooltip(move |_, cx| {
                                if is_viewed {
                                    Tooltip::for_action("Mark as Not Viewed", &ToggleViewed, cx)
                                } else {
                                    Tooltip::for_action(
                                        "Mark as Viewed and Continue",
                                        &MarkViewedAndContinue,
                                        cx,
                                    )
                                }
                            })
                            .on_click(cx.listener(
                                move |this, _, window, cx| {
                                    if is_viewed {
                                        this.toggle_viewed(&ToggleViewed, window, cx)
                                    } else {
                                        this.mark_viewed_and_continue(
                                            &MarkViewedAndContinue,
                                            window,
                                            cx,
                                        )
                                    }
                                },
                            )),
                        ),
                ),
        )
    }

    fn render_content(&self, cx: &mut Context<Self>) -> AnyElement {
        let list = self.list.read(cx);
        if self.open.is_some() {
            return div()
                .flex_1()
                .min_h_0()
                .w_full()
                .child(self.editor.clone())
                .into_any_element();
        }
        let message = v_flex()
            .flex_1()
            .w_full()
            .items_center()
            .justify_center()
            .gap_2();
        if let Some(error) = &self.open_error {
            return message
                .child(Label::new("This file can't be shown"))
                .child(
                    Label::new(error.clone())
                        .size(LabelSize::Small)
                        .color(Color::Muted),
                )
                .into_any_element();
        }
        if let Some(error) = list.tree_diff_error() {
            return message
                .child(Label::new(format!("Can't compare with {}", self.base)))
                .child(
                    Label::new(error.clone())
                        .size(LabelSize::Small)
                        .color(Color::Muted),
                )
                .into_any_element();
        }
        if list.is_awaiting_tree_diff() || !self.shown.is_empty() {
            return message
                .child(
                    Icon::new(IconName::LoadCircle)
                        .color(Color::Muted)
                        .with_rotate_animation(3),
                )
                .into_any_element();
        }
        let tests = self.hidden_count(Hidden::Test);
        let excluded = self.hidden_count(Hidden::Excluded);
        message
            .child(Label::new(match (tests, excluded) {
                (0, 0) if self.base == "HEAD" => "No uncommitted changes".to_string(),
                (0, 0) => format!("No changes since {}", self.base),
                (_, 0) => "Only test files changed".to_string(),
                _ => "The filter leaves out every changed file".to_string(),
            }))
            .into_any_element()
    }

    fn dispatch(&self, action: Box<dyn Action>, window: &mut Window, cx: &mut Context<Self>) {
        self.focus_handle(cx).dispatch_action(&*action, window, cx);
    }
}

type Handler = fn(&mut Review, usize, &mut Window, &mut Context<Review>);

pub(super) fn comment_block(
    review: &WeakEntity<Review>,
    id: usize,
    block: &mut BlockContext,
) -> AnyElement {
    let Some(comment) = review.upgrade().and_then(|review| {
        let review = review.read(block.app);
        let comment = review.comments.iter().find(|comment| comment.id == id)?;
        let composer = comment.composer.as_ref();
        Some((
            comment.record.clone(),
            composer.map(|composer| composer.editor.clone()),
        ))
    }) else {
        return gpui::Empty.into_any_element();
    };
    let (record, composer) = comment;
    let is_empty = record.text.trim().is_empty();
    let left = block.margins.gutter.full_width();
    let max_width = COMMENT_WIDTH.to_pixels(block.window.rem_size());
    let width = (block.max_width - left - px(24.)).min(max_width);
    let on_click = |handler: Handler| {
        let review = review.clone();
        move |_: &gpui::ClickEvent, window: &mut Window, cx: &mut App| {
            review
                .update(cx, |review, cx| handler(review, id, window, cx))
                .ok();
        }
    };
    let is_composing = composer.is_some();
    let colors = block.app.theme().colors();
    let text_color = colors.text;
    let background = colors.elevated_surface_background;
    let border = if is_composing {
        colors.border_focused
    } else {
        colors.border
    };

    let header = h_flex()
        .h_8()
        .pl_3()
        .pr_1()
        .justify_between()
        .child(
            h_flex()
                .gap_2()
                .child(
                    Label::new(capitalized(&record.line_label()))
                        .size(LabelSize::Small)
                        .color(Color::Muted),
                )
                .when(record.outdated, |this| {
                    this.child(
                        Label::new("These lines have changed")
                            .size(LabelSize::Small)
                            .color(Color::Warning),
                    )
                }),
        )
        .when(!is_composing, |this| {
            this.child(
                h_flex()
                    .gap_1()
                    .child(
                        IconButton::new(("review-edit-comment", id), IconName::Pencil)
                            .icon_size(IconSize::Small)
                            .icon_color(Color::Muted)
                            .tooltip(Tooltip::text("Edit Comment"))
                            .on_click(on_click(Review::edit_comment)),
                    )
                    .child(
                        IconButton::new(("review-delete-comment", id), IconName::Trash)
                            .icon_size(IconSize::Small)
                            .icon_color(Color::Muted)
                            .tooltip(Tooltip::text("Delete Comment"))
                            .on_click(on_click(Review::delete_comment)),
                    ),
            )
        });

    let body = match composer {
        None => div()
            .px_3()
            .pb_3()
            .text_color(text_color)
            .child(record.text)
            .into_any_element(),
        Some(editor) => render_composer(id, editor, is_empty, on_click, block.app),
    };

    div()
        .block_mouse_except_scroll()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .cursor_default()
        .font_ui(block.app)
        .text_ui(block.app)
        .pl(left)
        .py_2()
        .child(
            v_flex()
                .w(width)
                .rounded_lg()
                .border_1()
                .border_color(border)
                .bg(background)
                .child(header)
                .child(body),
        )
        .into_any_element()
}

fn render_composer<OnClick>(
    id: usize,
    editor: Entity<Editor>,
    is_empty: bool,
    on_click: impl Fn(Handler) -> OnClick,
    cx: &mut App,
) -> AnyElement
where
    OnClick: Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
{
    let focus_handle = editor.focus_handle(cx);
    v_flex()
        .key_context("ReviewComment")
        .px_3()
        .pb_2()
        .gap_2()
        .child(editor)
        .child(
            h_flex()
                .justify_end()
                .gap_1()
                .child(
                    Button::new(("review-cancel-comment", id), "Cancel")
                        .label_size(LabelSize::Small)
                        .on_click(on_click(Review::cancel_comment)),
                )
                .child(
                    Button::new(("review-save-comment", id), "Comment")
                        .label_size(LabelSize::Small)
                        .style(ButtonStyle::Filled)
                        .disabled(is_empty)
                        .key_binding(KeyBinding::for_action_in(&SaveComment, &focus_handle, cx))
                        .on_click(on_click(Review::save_comment)),
                ),
        )
        .into_any_element()
}

fn render_stat(stat: DiffStat) -> impl IntoElement {
    let count = |sign: &str, count: u32, color| {
        (count > 0).then(|| {
            Label::new(format!("{sign}{count}"))
                .size(LabelSize::Small)
                .color(color)
        })
    };
    h_flex()
        .flex_none()
        .gap_1()
        .children(count("+", stat.added, Color::Success))
        .children(count("−", stat.deleted, Color::Error))
}

fn capitalized(text: &str) -> String {
    let mut characters = text.chars();
    match characters.next() {
        Some(first) => first.to_uppercase().chain(characters).collect(),
        None => String::new(),
    }
}

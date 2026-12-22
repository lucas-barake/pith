use std::collections::HashSet;
use std::path::{Path, PathBuf};

use file_icons::FileIcons;
use gpui::{
    Action, AnyElement, App, AppContext as _, Context, Div, DragMoveEvent, Entity, Focusable as _,
    MouseButton, MouseDownEvent, Render, SharedString, Window, anchored, deferred, px,
};
use language::Point;
use search::BufferSearchBar;
use search::buffer_search::{ActionExecutor, SearchActionsRegistrar};
use ui::{KeyBinding, Tooltip, prelude::*};
use vim::Mode;
use workspace::SplitDirection;

use crate::listing::Listing;
use crate::plan::{Op, target};
use crate::{
    Apply, Close, CopyPath, Duplicate, FinishRename, NewFile, NewFolder, Oil, Parent, ProjectRoot,
    Refresh, Rename, Select, SelectSplitDown, SelectSplitRight, ToggleHidden, Trash,
};

const ICON_COLUMN: Rems = rems(2.5);

/// Entries on their way to another folder.
#[derive(Clone)]
pub(crate) struct DraggedEntries {
    pub(crate) dir: PathBuf,
    pub(crate) rows: Vec<u32>,
    /// The listing that `rows` belongs to.
    pub(crate) version: clock::Global,
    /// Where the entries are now and where they are after a save, to keep them out of themselves.
    places: Vec<PathBuf>,
    label: SharedString,
    icon: Option<SharedString>,
    grabbed_at: gpui::Point<Pixels>,
}

impl Render for DraggedEntries {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let more = self.rows.len().saturating_sub(1);
        let chip = h_flex()
            .font_ui(cx)
            .gap_2()
            .px_3()
            .py_1()
            .elevation_2(cx)
            .children(self.icon.clone().map(|icon| {
                Icon::from_path(icon)
                    .size(IconSize::Small)
                    .color(Color::Muted)
            }))
            .child(Label::new(self.label.clone()))
            .when(more > 0, |this| {
                this.child(Label::new(format!("+{more}")).color(Color::Muted))
            });
        // Below and beside the pointer, so the folder under it stays readable.
        div()
            .pl(self.grabbed_at.x + px(14.))
            .pt(self.grabbed_at.y + px(14.))
            .child(chip)
    }
}

fn entry_icon(path: &Path, is_dir: bool, cx: &App) -> Option<SharedString> {
    if is_dir {
        FileIcons::get_folder_icon(false, path, cx)
    } else {
        FileIcons::get_icon(path, cx)
    }
}

fn short_path(path: &Path, root: Option<&Path>) -> String {
    let relative = root.and_then(|root| {
        let relative = path.strip_prefix(root.parent()?).ok()?;
        Some(relative.display().to_string())
    });
    relative.unwrap_or_else(|| path.display().to_string())
}

fn summary(ops: &[Op]) -> String {
    let mut counts = [
        (0, "new"),
        (0, "renamed"),
        (0, "moved"),
        (0, "copied"),
        (0, "to trash"),
    ];
    for op in ops {
        let kind = match op {
            Op::Create { .. } => 0,
            Op::Move { from, to, .. } if from.parent() == to.parent() => 1,
            Op::Move { .. } => 2,
            Op::Copy { .. } => 3,
            Op::Delete { .. } => 4,
        };
        counts[kind].0 += 1;
    }
    counts
        .into_iter()
        .filter(|(count, _)| *count > 0)
        .map(|(count, kind)| format!("{count} {kind}"))
        .collect::<Vec<_>>()
        .join(", ")
}

impl Oil {
    /// Where a line puts its entry.
    fn target_of(&self, view: &Listing, row: u32) -> Option<PathBuf> {
        let dir = self.final_dir(view.dir())?;
        let line = view.lines.get(row as usize)?;
        Some(target(&dir, view.root(), line).ok()??.0)
    }

    /// What will happen to a line when the changes are saved, for the end of its row.
    fn row_status(&self, view: &Listing, row: u32) -> Option<(String, Color)> {
        let path = self.target_of(view, row)?;
        let op = self
            .pending
            .as_ref()
            .ok()?
            .iter()
            .find(|op| op.target() == Some(&path))?;
        let name_of = |path: &Path| path.file_name().unwrap_or_default().display().to_string();
        Some(match op {
            Op::Create { .. } => ("new".into(), Color::Created),
            Op::Copy { from, .. } => (format!("copy of {}", name_of(from)), Color::Created),
            Op::Move { from, .. }
                if view.source(row)?.path.parent() == Some(view.dir())
                    && path.parent() == self.final_dir(view.dir()).as_deref() =>
            {
                (format!("was {}", name_of(from)), Color::Modified)
            }
            Op::Move { .. } => ("moves".into(), Color::Modified),
            Op::Delete { .. } => return None,
        })
    }

    /// Entries that other folders send here, which have no line of their own in this listing.
    fn arrivals(&self, view: &Listing) -> Vec<(PathBuf, PathBuf, bool)> {
        let (Ok(ops), Some(dir)) = (&self.pending, self.final_dir(view.dir())) else {
            return Vec::new();
        };
        let lines = (0..view.lines.len() as u32)
            .filter_map(|row| self.target_of(view, row))
            .collect::<HashSet<_>>();
        ops.iter()
            .filter_map(|op| match op {
                Op::Move { from, to, is_dir } | Op::Copy { from, to, is_dir }
                    if to.parent() == Some(&dir) && !lines.contains(to) =>
                {
                    Some((from.clone(), to.clone(), *is_dir))
                }
                _ => None,
            })
            .collect()
    }

    /// Accepts drags. `place` is where the folder is after a save, which is what the dropped
    /// lines will name, and `opens` the folder on disk to show when a drag rests here.
    fn drop_target<E: InteractiveElement + Styled>(
        &self,
        element: E,
        place: PathBuf,
        opens: Option<PathBuf>,
        cx: &mut Context<Self>,
    ) -> E {
        let refuses = {
            let place = place.clone();
            move |dragged: &DraggedEntries| {
                dragged
                    .places
                    .iter()
                    .any(|dragged| place.starts_with(dragged))
            }
        };
        element
            .drag_over::<DraggedEntries>({
                let refuses = refuses.clone();
                move |style, dragged, _, cx| {
                    if refuses(dragged) {
                        return style;
                    }
                    style.bg(cx.theme().colors().drop_target_background.opacity(0.2))
                }
            })
            .on_drag_move(cx.listener({
                let refuses = refuses.clone();
                move |this, event: &DragMoveEvent<DraggedEntries>, window, cx| {
                    let Some(dir) = &opens else {
                        return;
                    };
                    let is_over = event.bounds.contains(&event.event.position);
                    if is_over && !refuses(event.drag(cx)) {
                        this.drag_over_dir(dir.clone(), window, cx);
                    } else if this
                        .drag_target
                        .as_ref()
                        .is_some_and(|(target, _)| target == dir)
                    {
                        this.drag_target = None;
                    }
                }
            }))
            .on_drop(
                cx.listener(move |this, dragged: &DraggedEntries, window, cx| {
                    if !refuses(dragged) {
                        this.drop_into(dragged, &place, window, cx)
                    }
                }),
            )
    }

    fn click_row(
        &mut self,
        row: u32,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.stop_propagation();
        let Some(view) = self.active_dir() else {
            return;
        };
        let editor = view.editor.clone();
        let selected = view.selected_rows(cx);
        if event.modifiers.shift {
            // The same selection `V` makes, so any motion or operator carries on from it.
            let anchor = if view.cursor_row(cx) == *selected.start() {
                *selected.end()
            } else {
                *selected.start()
            };
            let end = Point::new(row, view.text(row).len() as u32);
            view.select(Point::new(anchor, 0)..end, window, cx);
            vim::set_editor_mode(&editor, Mode::VisualLine, window, cx);
        } else if !(view.mode(cx).is_visual() && selected.contains(&row)) {
            vim::set_editor_mode(&editor, Mode::Normal, window, cx);
            view.place_cursor(row, window, cx);
        }
        self.focus_active_editor(window, cx);
    }

    fn render_rows(
        &self,
        view: &Listing,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let line_height = view.apply_text_style(window, cx);
        let scroll_top = view.editor.update(cx, |editor, cx| {
            editor.snapshot(window, cx).scroll_position().y
        });
        let selected = view.selected_rows(cx);
        let typing_row = view.is_typing(cx).then_some(*selected.start());
        let is_empty = view.lines.iter().all(|line| line.is_blank());
        let row_count = if is_empty && typing_row.is_none() {
            0
        } else {
            view.lines.len() as u32
        };
        let first_row = scroll_top.floor().max(0.) as u32;
        let visible = first_row..row_count.min(first_row + 200);
        let top_of = |row: u32| line_height * (row as f32 - scroll_top as f32);
        let text = cx.theme().colors().text;

        let mut elements = Vec::new();
        for row in visible {
            let line = &view.lines[row as usize];
            let name = line.text.trim();
            if line.is_blank() && typing_row != Some(row) {
                continue;
            }
            let is_dir = name.ends_with('/');
            let icon = entry_icon(Path::new(name.trim_end_matches('/')), is_dir, cx);
            let status = self.row_status(view, row);
            let is_selected = selected.contains(&row);
            let mut row_background = cx.theme().colors().editor_background;
            if is_selected {
                row_background = row_background.blend(text.opacity(0.07));
            }
            let base = div()
                .id(("oil-row", row))
                .debug_selector(|| format!("OIL-ROW-{row}"))
                .absolute()
                .left_1p5()
                .right_1p5()
                .top(top_of(row))
                .h(line_height)
                .rounded_md()
                .when(is_selected, |this| this.bg(text.opacity(0.07)));
            let contents = h_flex()
                .size_full()
                .justify_between()
                .child(
                    h_flex()
                        .w(rems(2.125))
                        .h_full()
                        .flex_none()
                        .justify_center()
                        .children(icon.clone().map(|icon| {
                            Icon::from_path(icon)
                                .size(IconSize::Small)
                                .color(Color::Muted)
                        })),
                )
                .children(status.map(|(status, color)| {
                    // Opaque, so a long name does not run into the note.
                    div().mr_1().px_2().rounded_sm().bg(row_background).child(
                        Label::new(status)
                            .size(LabelSize::XSmall)
                            .color(color)
                            .truncate(),
                    )
                }));
            // While its name is being typed a row is text, so the mouse has to reach the editor.
            if typing_row == Some(row) {
                elements.push(base.child(contents).into_any_element());
                continue;
            }

            let dragged_rows = if is_selected {
                selected.clone()
            } else {
                row..=row
            };
            let dragged_rows = dragged_rows
                .filter(|&row| view.source(row).is_some())
                .collect::<Vec<_>>();
            let dragged = DraggedEntries {
                dir: view.dir().to_path_buf(),
                version: view.buffer.read(cx).version(),
                places: dragged_rows
                    .iter()
                    .flat_map(|&row| {
                        let source = view.source(row).map(|source| source.path.clone());
                        [source, self.target_of(view, row)]
                    })
                    .flatten()
                    .collect(),
                rows: dragged_rows,
                label: name.trim_end_matches('/').to_string().into(),
                icon,
                grabbed_at: gpui::Point::default(),
            };
            let place = self.target_of(view, row).filter(|_| is_dir);
            // A folder that is not on disk under this line has nothing to show yet.
            let opens = line
                .source
                .as_ref()
                .map(|source| source.path.clone())
                .filter(|path| self.final_dir(path) == place);
            let element = base
                .block_mouse_except_scroll()
                .when(!is_selected, |this| {
                    this.hover(|style| style.bg(text.opacity(0.04)))
                })
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, event, window, cx| {
                        this.click_row(row, event, window, cx)
                    }),
                )
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                        this.click_row(row, event, window, cx);
                        this.open_menu(event.position, true, window, cx);
                    }),
                )
                .on_click(
                    cx.listener(move |this, event: &gpui::ClickEvent, window, cx| {
                        if event.click_count() == 2 {
                            this.select(None, window, cx);
                        } else if !event.modifiers().shift
                            && let Some(view) = this.active_dir()
                        {
                            let editor = view.editor.clone();
                            vim::set_editor_mode(&editor, Mode::Normal, window, cx);
                            view.place_cursor(row, window, cx);
                        }
                    }),
                )
                .when(!dragged.rows.is_empty(), |this| {
                    this.on_drag(dragged, |dragged, grabbed_at, _, cx| {
                        let dragged = DraggedEntries {
                            grabbed_at,
                            ..dragged.clone()
                        };
                        cx.new(|_| dragged)
                    })
                })
                .child(contents);
            elements.push(match place {
                Some(place) => self
                    .drop_target(element, place, opens, cx)
                    .into_any_element(),
                None => element.into_any_element(),
            });
        }

        let arrivals = self.arrivals(view);
        let arrival_count = arrivals.len() as u32;
        for (index, (from, to, is_dir)) in arrivals.into_iter().enumerate() {
            let name = to
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned();
            let origin = from.parent().unwrap_or(&from).to_path_buf();
            let from_label = format!("from {}", short_path(&origin, view.root()));
            let from_name = from
                .file_name()
                .map(|name| name.to_string_lossy().into_owned());
            elements.push(
                h_flex()
                    .id(("oil-arrival", index))
                    .debug_selector(|| format!("OIL-ARRIVAL-{index}"))
                    .absolute()
                    .left_1p5()
                    .right_1p5()
                    .top(top_of(row_count + index as u32))
                    .h(line_height)
                    .pr_3()
                    .rounded_md()
                    .block_mouse_except_scroll()
                    .hover(|style| style.bg(text.opacity(0.04)))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.navigate(origin.clone(), from_name.clone(), window, cx)
                    }))
                    .child(
                        h_flex()
                            .w(rems(2.125))
                            .flex_none()
                            .justify_center()
                            .children(entry_icon(&to, is_dir, cx).map(|icon| {
                                Icon::from_path(icon)
                                    .size(IconSize::Small)
                                    .color(Color::Muted)
                            })),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(Label::new(name).color(Color::Modified).truncate()),
                    )
                    .child(
                        Label::new(from_label)
                            .size(LabelSize::XSmall)
                            .color(Color::Muted)
                            .truncate(),
                    )
                    .into_any_element(),
            );
        }

        let rest = div()
            .id("oil-rest")
            .debug_selector(|| "OIL-REST".into())
            .absolute()
            .left_0()
            .right_0()
            .bottom_0()
            .top(top_of(row_count + arrival_count).max(px(0.)))
            .block_mouse_except_scroll()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    cx.stop_propagation();
                    this.focus_active_editor(window, cx)
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, event: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    this.open_menu(event.position, false, window, cx)
                }),
            );
        // An empty folder being typed into has one row, which the mouse has to reach.
        if !(is_empty && typing_row.is_some()) {
            elements.push(match self.final_dir(view.dir()) {
                Some(place) => self.drop_target(rest, place, None, cx).into_any_element(),
                None => rest.into_any_element(),
            });
        }
        if is_empty && arrival_count == 0 && typing_row.is_none() {
            elements.push(
                v_flex()
                    .absolute()
                    .top_12()
                    .left_0()
                    .right_0()
                    .items_center()
                    .child(Label::new("This folder is empty").color(Color::Muted))
                    .into_any_element(),
            );
        }
        elements
    }

    /// The path from the project folder down, or from the home folder outside a project.
    fn breadcrumbs(&self, cx: &App) -> Vec<(SharedString, PathBuf)> {
        let home = std::env::home_dir();
        let (base, name) = match (self.root_containing(&self.current, cx), &home) {
            (Some(root), _) => {
                let name = root.file_name().map_or_else(
                    || "/".to_string(),
                    |name| name.to_string_lossy().into_owned(),
                );
                (root, name)
            }
            (None, Some(home)) if self.current.starts_with(home) => (home.clone(), "~".into()),
            _ => (PathBuf::from("/"), "/".into()),
        };
        let mut path = base.clone();
        let mut crumbs = vec![(name.into(), base.clone())];
        for part in self
            .current
            .strip_prefix(&base)
            .into_iter()
            .flat_map(Path::components)
        {
            path.push(part);
            let name = part.as_os_str().to_string_lossy().into_owned();
            crumbs.push((name.into(), path.clone()));
        }
        crumbs
    }

    fn render_header(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut crumbs = self.breadcrumbs(cx);
        // Deep paths keep the project and the closest folders. The one in between is a step up.
        let hidden = crumbs.len().saturating_sub(4);
        if hidden > 0 {
            let above = crumbs[hidden].1.clone();
            crumbs.splice(1..=hidden, [("…".into(), above)]);
        }
        let last = crumbs.len() - 1;
        let mut path = h_flex().flex_1().min_w_0().overflow_hidden();
        for (index, (name, dir)) in crumbs.into_iter().enumerate() {
            let is_last = index == last;
            let crumb = div()
                .id(("oil-crumb", index))
                .debug_selector(|| format!("OIL-CRUMB-{index}"))
                .px_1p5()
                .py_0p5()
                .rounded_md()
                .min_w_0()
                .when(!is_last, |this| {
                    let dir = dir.clone();
                    this.cursor_pointer()
                        .hover(|style| style.bg(cx.theme().colors().text.opacity(0.06)))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.navigate(dir.clone(), None, window, cx)
                        }))
                })
                .child(
                    Label::new(name)
                        .color(if is_last {
                            Color::Default
                        } else {
                            Color::Muted
                        })
                        .truncate(),
                );
            path = path
                .when(index > 0, |this| {
                    this.child(Label::new("/").color(Color::Disabled))
                })
                .child(match self.final_dir(&dir) {
                    Some(place) => self
                        .drop_target(crumb, place, Some(dir), cx)
                        .into_any_element(),
                    None => crumb.into_any_element(),
                });
        }
        let (hidden_icon, hidden_label) = if self.show_hidden {
            (IconName::Eye, "Hide Hidden Files")
        } else {
            (IconName::EyeOff, "Show Hidden Files")
        };
        h_flex()
            .flex_none()
            .pl_2p5()
            .pr_2()
            .py_2()
            .gap_1()
            .child(path)
            .child(
                IconButton::new("oil-new-file", IconName::Plus)
                    .icon_color(Color::Muted)
                    .aria_label("New File")
                    .tooltip(|_, cx| Tooltip::for_action("New File", &NewFile, cx))
                    .on_click(cx.listener(|this, _, window, cx| this.new_entry("", window, cx))),
            )
            .child(
                IconButton::new("oil-new-folder", IconName::FolderAdd)
                    .icon_color(Color::Muted)
                    .aria_label("New Folder")
                    .tooltip(|_, cx| Tooltip::for_action("New Folder", &NewFolder, cx))
                    .on_click(cx.listener(|this, _, window, cx| this.new_entry("/", window, cx))),
            )
            .child(
                IconButton::new("oil-hidden", hidden_icon)
                    .icon_color(Color::Muted)
                    .aria_label(hidden_label)
                    .tooltip(move |_, cx| Tooltip::for_action(hidden_label, &ToggleHidden, cx))
                    .on_click(cx.listener(|this, _, window, cx| this.toggle_hidden(window, cx))),
            )
    }

    /// Edits wait here until they are saved, whichever way they were made.
    fn render_pending(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let (message, color, can_save) = match &self.pending {
            _ if self.save_first => (
                "Save or discard first to change hidden files".into(),
                Color::Warning,
                self.pending.is_ok(),
            ),
            Ok(ops) if ops.is_empty() => return None,
            Ok(ops) => (summary(ops), Color::Default, true),
            Err(error) => (error.to_string(), Color::Error, false),
        };
        let save_key = KeyBinding::for_action_in(
            &workspace::Save { save_intent: None },
            &self.focus_handle(cx),
            cx,
        );
        Some(
            h_flex()
                .debug_selector(|| "OIL-PENDING".into())
                .flex_none()
                .pl_4()
                .pr_2()
                .py_2()
                .gap_1()
                .border_t_1()
                .border_color(cx.theme().colors().border_variant)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(Label::new(message).size(LabelSize::Small).color(color)),
                )
                .child(
                    Button::new("oil-discard", "Discard")
                        .color(Color::Muted)
                        .on_click(cx.listener(|this, _, window, cx| this.reload(window, cx))),
                )
                .child(
                    Button::new("oil-save", "Save")
                        .style(ButtonStyle::Filled)
                        .disabled(!can_save || self.busy)
                        .key_binding(save_key)
                        .on_click(cx.listener(|this, _, window, cx| this.apply(false, window, cx))),
                ),
        )
    }
}

/// Sends search actions to the explorer's search bar instead of the one of the file behind it.
struct SearchableDiv {
    div: Div,
    search_bar: Entity<BufferSearchBar>,
}

impl SearchActionsRegistrar for SearchableDiv {
    fn register_handler<A: Action>(&mut self, callback: impl ActionExecutor<A>) {
        let search_bar = self.search_bar.clone();
        let div = std::mem::replace(&mut self.div, gpui::div());
        self.div = div.on_action(move |action: &A, window, cx| {
            let is_handled = search_bar.update(cx, |search_bar, cx| {
                callback.execute(search_bar, action, window, cx)
            });
            if !is_handled {
                cx.propagate();
            }
        });
    }
}

impl Render for Oil {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut key_context = gpui::KeyContext::default();
        key_context.add("Oil");
        if self.naming.is_some() {
            key_context.add("naming");
        }
        let is_searching = !self.search_bar.read(cx).is_dismissed();
        if is_searching {
            key_context.add("searching");
        }
        let body = self.active_dir().map(|view| {
            let rows = self.render_rows(view, window, cx);
            div()
                .relative()
                .flex_1()
                .min_h_0()
                .child(
                    div()
                        .size_full()
                        .pl(ICON_COLUMN)
                        .pr_2()
                        .child(view.editor.clone()),
                )
                .children(rows)
        });
        let menu = self.menu.as_ref().map(|menu| {
            deferred(anchored().position(menu.position).child(menu.menu.clone())).with_priority(1)
        });

        let mut pane = SearchableDiv {
            div: v_flex(),
            search_bar: self.search_bar.clone(),
        };
        BufferSearchBar::register(&mut pane);

        pane.div
            .id("oil")
            .key_context(key_context)
            .track_focus(&self.focus_handle)
            .absolute()
            .top_2()
            .right_2()
            .bottom_2()
            .w(relative(0.4))
            .min_w(rems_from_px(300_f32))
            .max_w(rems_from_px(480_f32))
            .occlude()
            .elevation_3(cx)
            .bg(cx.theme().colors().editor_background)
            .overflow_hidden()
            .capture_action(cx.listener(|this, _: &vim::VimSave, window, cx| {
                cx.stop_propagation();
                this.apply(false, window, cx);
            }))
            .on_action(
                cx.listener(|this, _: &workspace::Save, window, cx| this.apply(false, window, cx)),
            )
            .on_action(cx.listener(|this, _: &Apply, window, cx| this.apply(false, window, cx)))
            .on_action(
                cx.listener(|this, action: &workspace::CloseActiveItem, window, cx| {
                    if action.save_intent == Some(workspace::SaveIntent::Save) {
                        this.apply(true, window, cx);
                    } else {
                        this.close(window, cx);
                    }
                }),
            )
            .on_action(cx.listener(|this, _: &Close, window, cx| this.close(window, cx)))
            .on_action(cx.listener(|this, _: &Select, window, cx| this.select(None, window, cx)))
            .on_action(cx.listener(|this, _: &SelectSplitRight, window, cx| {
                this.select(Some(SplitDirection::Right), window, cx)
            }))
            .on_action(cx.listener(|this, _: &SelectSplitDown, window, cx| {
                this.select(Some(SplitDirection::Down), window, cx)
            }))
            .on_action(cx.listener(|this, _: &Parent, window, cx| this.parent(window, cx)))
            .on_action(
                cx.listener(|this, _: &ProjectRoot, window, cx| this.project_root(window, cx)),
            )
            .on_action(
                cx.listener(|this, _: &ToggleHidden, window, cx| this.toggle_hidden(window, cx)),
            )
            .on_action(cx.listener(|this, _: &Refresh, window, cx| this.reload(window, cx)))
            .on_action(cx.listener(|this, _: &Rename, window, cx| this.rename(window, cx)))
            .on_action(
                cx.listener(|this, _: &FinishRename, window, cx| this.finish_rename(window, cx)),
            )
            .on_action(cx.listener(|this, _: &NewFile, window, cx| this.new_entry("", window, cx)))
            .on_action(
                cx.listener(|this, _: &NewFolder, window, cx| this.new_entry("/", window, cx)),
            )
            .on_action(cx.listener(|this, _: &Duplicate, window, cx| this.duplicate(window, cx)))
            .on_action(cx.listener(|this, _: &Trash, window, cx| this.trash(window, cx)))
            .on_action(cx.listener(|this, _: &CopyPath, _, cx| this.copy_path(cx)))
            .child(self.render_header(cx))
            .when(is_searching, |this| {
                this.child(
                    div()
                        .flex_none()
                        .px_2()
                        .pb_2()
                        .child(self.search_bar.clone()),
                )
            })
            .children(body)
            .children(self.render_pending(cx))
            .children(menu)
    }
}

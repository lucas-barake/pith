use std::ops::Range;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use editor::{Editor, EditorEvent, HighlightKey, SelectionEffects, scroll::Autoscroll};
use gpui::{
    App, AppContext as _, Context, Entity, Global, HighlightStyle, Pixels, Subscription,
    TextStyleRefinement, Window,
};
use language::{Buffer, Point, language_settings::SoftWrap};
use settings::{CurrentLineHighlight, Settings as _};
use theme_settings::ThemeSettings;
use ui::prelude::*;
use vim::Mode;

use crate::Oil;
use crate::plan::{EditedDir, EditedLine, ListedEntry, Op, Source, final_path, line_text};

const FONT_SIZE: f32 = 0.875;
const ROW_HEIGHT: f32 = 1.75;

/// The lines of recent copies and cuts and the entries they stood for. It outlives the pane, so
/// an entry can be copied, the explorer closed, and the entry pasted later.
#[derive(Default)]
pub(crate) struct Clips(Vec<Clip>);

impl Global for Clips {}

struct Clip {
    copy_id: u64,
    lines: Vec<EditedLine>,
}

impl Clips {
    const KEPT: usize = 64;

    pub(crate) fn add(&mut self, copy_id: u64, lines: Vec<EditedLine>) {
        if self.0.len() == Self::KEPT {
            self.0.remove(0);
        }
        self.0.push(Clip { copy_id, lines });
    }

    /// What a pasted line stands for. Registers that were appended to have no label, and then
    /// the newest copy of a line that reads the same counts.
    ///
    /// `Some(None)` is a copy of a line that is new itself.
    fn source_of(&self, text: &str, pasted: Option<u64>) -> Option<Option<Source>> {
        let find = |clip: &Clip| clip.lines.iter().find(|line| line.text == text).cloned();
        let labelled = self
            .0
            .iter()
            .find(|clip| Some(clip.copy_id) == pasted)
            .and_then(find);
        labelled
            .or_else(|| self.0.iter().rev().find_map(find))
            .map(|line| line.source)
    }

    /// Follows entries that a save moved. One that was trashed keeps its old path, so pasting it
    /// fails on save instead of making an empty file.
    pub(crate) fn follow(&mut self, ops: &[Op]) {
        for line in self.0.iter_mut().flat_map(|clip| &mut clip.lines) {
            if let Some(source) = &mut line.source
                && let Some(path) = final_path(ops, &source.path)
            {
                source.path = path;
            }
        }
    }
}

type Sources = Rc<[Option<Source>]>;

/// What every line stood for after each edit, so undo and redo bring that back too.
struct History {
    states: Vec<(String, Sources)>,
    current: usize,
}

#[derive(Clone, Copy)]
enum Replay {
    Undo,
    Redo,
}

impl History {
    fn push(&mut self, text: String, sources: Sources) {
        self.states.truncate(self.current + 1);
        self.states.push((text, sources));
        self.current = self.states.len() - 1;
    }

    /// Goes to the closest state in that direction that has this text.
    fn replay(&mut self, replay: Replay, text: &str) -> Option<Sources> {
        let has_text = |index: &usize| self.states[*index].0 == text;
        let found = match replay {
            Replay::Undo => (0..self.current).rev().find(has_text),
            Replay::Redo => (self.current + 1..self.states.len()).find(has_text),
        }?;
        self.current = found;
        Some(self.states[found].1.clone())
    }
}

fn sources(lines: &[EditedLine]) -> Sources {
    lines.iter().map(|line| line.source.clone()).collect()
}

/// The row that the first surviving character of a line is on after `edits`, or `None` when
/// none of its text is left.
fn new_row(row: u32, len: u32, edits: &[text::Edit<Point>]) -> Option<u32> {
    let start = Point::new(row, 0);
    let end = Point::new(row, len);
    let mut first_left = start;
    let mut last_edit: Option<&text::Edit<Point>> = None;
    for edit in edits.iter().take_while(|edit| edit.old.end < start) {
        last_edit = Some(edit);
    }
    for edit in edits.iter().skip_while(|edit| edit.old.end < start) {
        if edit.old.start > first_left {
            break;
        }
        if len == 0 {
            return None;
        }
        first_left = edit.old.end;
        last_edit = Some(edit);
    }
    if len > 0 && first_left >= end {
        return None;
    }
    Some(match last_edit {
        Some(edit) => edit.new.end.row + (row - edit.old.end.row),
        None => row,
    })
}

/// The row that takes the place of a replaced line, when the edit left as many lines as there
/// were. Typing over several lines leaves one, which goes on for the first.
fn row_in_place(row: u32, edit: &text::Edit<Point>, is_typing: bool) -> Option<usize> {
    let offset = row - edit.old.start.row;
    let height = |range: &Range<Point>| range.end.row - range.start.row;
    let is_first = offset == 0 && edit.old.start.column == 0;
    (height(&edit.old) == height(&edit.new) || height(&edit.old) == 0 || (is_first && is_typing))
        .then_some((edit.new.start.row + offset) as usize)
}

/// Whether an edit left the same lines in another order, like a sort.
fn is_reordered(edit: &text::Edit<Point>, lines: &[EditedLine], texts: &[String]) -> bool {
    let mut old = lines[edit.old.start.row as usize..=edit.old.end.row as usize]
        .iter()
        .map(|line| line.text.as_str())
        .collect::<Vec<_>>();
    let mut new = texts[edit.new.start.row as usize..=edit.new.end.row as usize]
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>();
    old.sort_unstable();
    new.sort_unstable();
    old == new
}

/// One directory's editable listing.
pub(crate) struct Listing {
    dir: PathBuf,
    root: Option<PathBuf>,
    listed: Vec<ListedEntry>,
    original_text: String,
    /// The buffer version that `lines` describes.
    version: clock::Global,
    history: History,
    /// A paste that `lines` does not have yet, and the copy it came from when that is known.
    pasted: Option<Option<u64>>,
    replay: Option<Replay>,
    /// Whole lines were taken, so when none is left the blank one is not an entry.
    took_lines: bool,
    pub(crate) lines: Vec<EditedLine>,
    pub(crate) buffer: Entity<Buffer>,
    pub(crate) editor: Entity<Editor>,
    _subscriptions: [Subscription; 2],
}

impl Listing {
    pub(crate) fn new(
        dir: PathBuf,
        root: Option<PathBuf>,
        listed: Vec<ListedEntry>,
        focus_name: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Oil>,
    ) -> Self {
        let original_text = listed
            .iter()
            .map(|entry| line_text(&entry.name, entry.is_dir))
            .collect::<Vec<_>>()
            .join("\n");
        let buffer = cx.new(|cx| Buffer::local(original_text.clone(), cx));
        let lines = listed
            .iter()
            .map(|entry| EditedLine {
                text: line_text(&entry.name, entry.is_dir),
                source: Some(Source {
                    path: dir.join(&entry.name),
                    is_dir: entry.is_dir,
                }),
            })
            .collect::<Vec<_>>();
        // An empty folder still has one line, to type into.
        let lines = if lines.is_empty() {
            vec![EditedLine {
                text: String::new(),
                source: None,
            }]
        } else {
            lines
        };
        let version = buffer.read(cx).version();
        let history = History {
            states: vec![(original_text.clone(), sources(&lines))],
            current: 0,
        };
        let editor = cx.new(|cx| {
            let mut editor = Editor::for_buffer(buffer.clone(), None, window, cx);
            editor.set_show_gutter(false, cx);
            editor.set_show_indent_guides(false, cx);
            editor.set_show_wrap_guides(false, cx);
            editor.set_soft_wrap_mode(SoftWrap::None, cx);
            editor.set_current_line_highlight(Some(CurrentLineHighlight::None));
            editor.disable_scrollbars_and_minimap(window, cx);
            editor.set_completion_provider(None);
            editor.set_transparent_background(cx);
            editor
        });
        let subscriptions = [
            cx.subscribe(
                &editor,
                |oil, editor, event: &EditorEvent, cx| match event {
                    EditorEvent::BufferEdited => oil.sync(cx),
                    EditorEvent::Copied {
                        copy_id,
                        ranges,
                        is_linewise,
                    } => {
                        oil.copied(&editor, *copy_id, ranges, cx);
                        if let Some(view) = oil.view_of(&editor) {
                            view.took_lines = *is_linewise;
                        }
                    }
                    EditorEvent::Pasted { copy_id } => {
                        if let Some(view) = oil.view_of(&editor) {
                            view.pasted = Some(*copy_id);
                        }
                    }
                    EditorEvent::TransactionUndone { .. } => {
                        if let Some(view) = oil.view_of(&editor) {
                            view.replay = Some(Replay::Undo);
                        }
                    }
                    EditorEvent::TransactionRedone { .. } => {
                        if let Some(view) = oil.view_of(&editor) {
                            view.replay = Some(Replay::Redo);
                        }
                    }
                    EditorEvent::ScrollPositionChanged { .. }
                    | EditorEvent::SelectionsChanged { .. } => cx.notify(),
                    _ => {}
                },
            ),
            cx.observe_in(&editor, window, |oil, editor, window, cx| {
                oil.stopped_typing(&editor, window, cx)
            }),
        ];
        let this = Self {
            dir,
            root,
            listed,
            original_text,
            version,
            history,
            pasted: None,
            replay: None,
            took_lines: false,
            lines,
            buffer,
            editor,
            _subscriptions: subscriptions,
        };
        let row = focus_name.and_then(|name| this.row_of(name)).unwrap_or(0);
        this.place_cursor(row, window, cx);
        this
    }

    /// Sets the listing in the interface font and returns the height of a row. Sizes are in
    /// pixels because an editor with a font size in rems redefines what a rem is.
    pub(crate) fn apply_text_style(&self, window: &Window, cx: &mut App) -> Pixels {
        let font = ThemeSettings::get_global(cx).ui_font.clone();
        let row_height = rems(ROW_HEIGHT).to_pixels(window.rem_size()).round();
        let font_size = rems(FONT_SIZE).to_pixels(window.rem_size());
        self.editor.update(cx, |editor, _| {
            editor.set_text_style_refinement(TextStyleRefinement {
                font_family: Some(font.family),
                font_features: Some(font.features),
                font_fallbacks: font.fallbacks,
                font_weight: Some(font.weight),
                font_size: Some(font_size.into()),
                line_height: Some(row_height.into()),
                ..Default::default()
            })
        });
        row_height
    }

    pub(crate) fn dir(&self) -> &Path {
        &self.dir
    }

    pub(crate) fn root(&self) -> Option<&Path> {
        self.root.as_deref()
    }

    pub(crate) fn is_dirty(&self, cx: &App) -> bool {
        self.buffer.read(cx).text() != self.original_text
    }

    pub(crate) fn edited(&self) -> EditedDir {
        EditedDir {
            dir: self.dir.clone(),
            root: self.root.clone(),
            listed: self.listed.clone(),
            lines: self.lines.clone(),
        }
    }

    /// The row of the entry that is called `name` on disk, however it reads now.
    pub(crate) fn row_of(&self, name: &str) -> Option<u32> {
        let path = self.dir.join(name);
        let row = self.lines.iter().position(|line| {
            line.source
                .as_ref()
                .is_some_and(|source| source.path == path)
        })?;
        Some(row as u32)
    }

    pub(crate) fn text(&self, row: u32) -> &str {
        self.lines
            .get(row as usize)
            .map_or("", |line| line.text.as_str())
    }

    pub(crate) fn source(&self, row: u32) -> Option<&Source> {
        self.lines.get(row as usize)?.source.as_ref()
    }

    pub(crate) fn mode(&self, cx: &App) -> Mode {
        vim::editor_mode(self.editor.read(cx), cx).unwrap_or(Mode::Insert)
    }

    /// Whether the user is in the middle of typing a name.
    pub(crate) fn is_typing(&self, cx: &App) -> bool {
        matches!(self.mode(cx), Mode::Insert | Mode::Replace)
    }

    /// The full lines that `ranges` cover.
    pub(crate) fn lines_in(&self, ranges: &[Range<Point>]) -> Vec<EditedLine> {
        ranges
            .iter()
            .flat_map(|range| {
                (range.start.row..=range.end.row).filter(|&row| {
                    let len = self.text(row).len() as u32;
                    len > 0
                        && range.start <= Point::new(row, 0)
                        && range.end >= Point::new(row, len)
                })
            })
            .filter_map(|row| self.lines.get(row as usize).cloned())
            .collect()
    }

    /// Catches up with edits by following the text of every line. A line that kept any of its
    /// text is still the same entry, wherever it is now and whatever was typed around it.
    pub(crate) fn sync(&mut self, cx: &App) {
        let snapshot = self.buffer.read(cx).text_snapshot();
        if *snapshot.version() == self.version {
            return;
        }
        let edits = snapshot
            .edits_since::<Point>(&self.version)
            .collect::<Vec<_>>();
        self.version = snapshot.version().clone();
        let pasted = self.pasted.take();
        let took_lines = std::mem::take(&mut self.took_lines);
        let text = snapshot.text();
        let texts = text.split('\n').map(str::to_string).collect::<Vec<_>>();
        let is_typing = self.is_typing(cx);

        if let Some(replay) = self.replay.take()
            && let Some(sources) = self.history.replay(replay, &text)
        {
            self.set_lines(texts, sources.iter().cloned());
            return;
        }

        let mut found: Vec<Option<Source>> = vec![None; texts.len()];
        let mut is_kept = vec![false; texts.len()];
        let mut replaced = Vec::new();
        for (row, line) in self.lines.iter().enumerate() {
            let row = row as u32;
            match new_row(row, line.text.len() as u32, &edits) {
                Some(new_row) => {
                    let new_row = new_row as usize;
                    if !is_kept[new_row] {
                        is_kept[new_row] = true;
                        found[new_row] = line.source.clone();
                    }
                }
                None => replaced.push((row, line)),
            }
        }

        // A name that was written over in place, by `cc`, `gu`, `ctrl-a` or a drop, still names
        // the same entry. A paste over whole lines is not a rename, unless it is one of a name
        // while that name is being typed.
        if is_typing || pasted.is_none() {
            replaced.retain(|&(row, line)| {
                let edit = edits
                    .iter()
                    .find(|edit| (edit.old.start.row..=edit.old.end.row).contains(&row));
                let is_rename =
                    edit.is_some_and(|edit| is_typing || !is_reordered(edit, &self.lines, &texts));
                let new_row = edit
                    .filter(|_| is_rename && line.source.is_some())
                    .and_then(|edit| row_in_place(row, edit, is_typing))
                    .filter(|&new_row| !is_kept[new_row]);
                if let Some(new_row) = new_row {
                    is_kept[new_row] = true;
                    found[new_row] = line.source.clone();
                }
                new_row.is_none()
            });
        }

        // Lines that arrived whole were pasted, duplicated, sorted or moved. Typing never adds a
        // whole line, and must not match, or `app.rs` would turn into a copy of `app` on the way.
        let edit_of = |row: usize| {
            let (start, end) = (
                Point::new(row as u32, 0),
                Point::new(row as u32, texts[row].len() as u32),
            );
            edits
                .iter()
                .find(|edit| start < end && edit.new.start <= start && edit.new.end >= end)
        };
        for row in 0..texts.len() {
            let Some(edit) = edit_of(row).filter(|_| !is_kept[row]) else {
                continue;
            };
            if is_typing && pasted.is_none() {
                continue;
            }
            let is_same = |line: &EditedLine| line.text == texts[row] && line.source.is_some();
            let moved = replaced.iter().position(|(_, line)| is_same(line));
            let is_labelled = pasted.flatten().is_some();
            let source = if let Some(index) = moved.filter(|_| !is_labelled) {
                Some(replaced.remove(index).1.source.clone())
            } else if let Some(copy_id) = pasted {
                cx.global::<Clips>().source_of(&texts[row], copy_id)
            } else if edit.old.is_empty() {
                let duplicated = self.lines.iter().find(|line| is_same(line));
                duplicated.map(|line| line.source.clone())
            } else {
                None
            };
            if let Some(source) = source {
                found[row] = source;
                is_kept[row] = true;
            }
        }

        // Names that were edited elsewhere and pasted back over the old ones.
        for (row, line) in replaced {
            let new_row = edits
                .iter()
                .find(|edit| (edit.old.start.row..=edit.old.end.row).contains(&row))
                .and_then(|edit| row_in_place(row, edit, is_typing));
            if let Some(new_row) = new_row.filter(|&new_row| !is_kept[new_row]) {
                is_kept[new_row] = true;
                found[new_row] = line.source.clone();
            }
        }
        self.set_lines(texts, found);
        // A line that was only emptied is still an entry, which the next name typed there renames.
        if let [line] = self.lines.as_mut_slice()
            && took_lines
            && !is_typing
            && line.is_blank()
        {
            line.source = None;
        }
        self.history.push(text, sources(&self.lines));
    }

    fn set_lines(&mut self, texts: Vec<String>, sources: impl IntoIterator<Item = Option<Source>>) {
        self.lines = texts
            .into_iter()
            .zip(sources)
            .map(|(text, source)| EditedLine { text, source })
            .collect();
    }

    pub(crate) fn has_version(&self, version: &clock::Global, cx: &App) -> bool {
        self.buffer.read(cx).version() == *version
    }

    pub(crate) fn cursor_row(&self, cx: &mut App) -> u32 {
        self.editor.update(cx, |editor, cx| {
            let snapshot = editor.display_snapshot(cx);
            editor.selections.newest::<Point>(&snapshot).head().row
        })
    }

    /// The rows an action applies to: the visual selection, or the cursor line.
    pub(crate) fn selected_rows(&self, cx: &mut App) -> std::ops::RangeInclusive<u32> {
        let is_visual = self.mode(cx).is_visual();
        self.editor.update(cx, |editor, cx| {
            let snapshot = editor.display_snapshot(cx);
            let selection = editor.selections.newest::<Point>(&snapshot);
            if is_visual {
                selection.start.row..=selection.end.row
            } else {
                selection.head().row..=selection.head().row
            }
        })
    }

    pub(crate) fn select(&self, range: std::ops::Range<Point>, window: &mut Window, cx: &mut App) {
        self.editor.update(cx, |editor, cx| {
            editor.change_selections(
                SelectionEffects::scroll(Autoscroll::fit()),
                window,
                cx,
                |selections| selections.select_ranges([range]),
            );
        });
    }

    pub(crate) fn place_cursor(&self, row: u32, window: &mut Window, cx: &mut App) {
        self.select(Point::new(row, 0)..Point::new(row, 0), window, cx);
    }

    /// Replaces text as one undo step.
    pub(crate) fn edit(
        &self,
        edits: Vec<(std::ops::Range<Point>, String)>,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.editor.update(cx, |editor, cx| {
            editor.transact(window, cx, |editor, _, cx| editor.edit(edits, cx));
        });
    }

    pub(crate) fn delete_rows(
        &mut self,
        rows: std::ops::RangeInclusive<u32>,
        window: &mut Window,
        cx: &mut App,
    ) {
        let buffer = self.buffer.read(cx);
        let last_row = buffer.max_point().row;
        let (first, last) = rows.into_inner();
        let range = if last < last_row {
            Point::new(first, 0)..Point::new(last + 1, 0)
        } else if first > 0 {
            Point::new(first - 1, buffer.line_len(first - 1))..buffer.max_point()
        } else {
            Point::zero()..buffer.max_point()
        };
        self.edit(vec![(range, String::new())], window, cx);
        self.took_lines = true;
    }

    /// Clears up after a name that was left empty: an entry keeps the one it had, and a new
    /// entry goes away.
    pub(crate) fn finish_naming(&mut self, row: u32, window: &mut Window, cx: &mut App) {
        let Some(line) = self.lines.get(row as usize) else {
            return;
        };
        if line.kept_name().is_some() || !matches!(line.text.trim(), "" | "/") {
            return;
        }
        let name = line.source.as_ref().and_then(|source| {
            let name = source.path.file_name()?.to_string_lossy();
            Some(line_text(&name, source.is_dir))
        });
        match name {
            Some(name) => {
                let end = Point::new(row, line.text.len() as u32);
                self.edit(vec![(Point::new(row, 0)..end, name)], window, cx);
            }
            None => self.delete_rows(row..=row, window, cx),
        }
    }

    /// Adds a line below `row` and returns its row. An empty listing has one blank line already.
    pub(crate) fn insert_below(
        &mut self,
        row: u32,
        text: &str,
        source: Option<Source>,
        window: &mut Window,
        cx: &mut App,
    ) -> u32 {
        let len = self.buffer.read(cx).line_len(row);
        let is_blank = self
            .lines
            .get(row as usize)
            .is_none_or(|line| line.is_blank());
        let (new_row, text_to_insert) = if is_blank {
            (row, text.to_string())
        } else {
            (row + 1, format!("\n{text}"))
        };
        let end = Point::new(row, len);
        self.edit(vec![(end..end, text_to_insert)], window, cx);
        self.sync(cx);
        self.lines[new_row as usize].source = source;
        self.history.states[self.history.current].1 = sources(&self.lines);
        new_row
    }

    /// Fades the slashes, so a folder reads as its name.
    pub(crate) fn fade_slashes(&self, cx: &mut App) {
        let ranges = self
            .lines
            .iter()
            .enumerate()
            .flat_map(|(row, line)| {
                line.text.match_indices('/').map(move |(column, _)| {
                    Point::new(row as u32, column as u32)..Point::new(row as u32, column as u32 + 1)
                })
            })
            .collect::<Vec<_>>();
        let color = cx.theme().colors().text_disabled;
        self.editor.update(cx, |editor, cx| {
            let snapshot = editor.buffer().read(cx).snapshot(cx);
            let ranges = ranges
                .into_iter()
                .map(|range| snapshot.anchor_after(range.start)..snapshot.anchor_before(range.end))
                .collect();
            editor.highlight_text(
                HighlightKey::OilSlash,
                ranges,
                HighlightStyle {
                    color: Some(color),
                    ..Default::default()
                },
                cx,
            );
        });
    }
}

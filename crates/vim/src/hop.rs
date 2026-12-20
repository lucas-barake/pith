//! A port of hop.nvim's `HopWord` (smoka7/hop.nvim at 707049f, default options).

use editor::display_map::{DisplayRow, ToDisplayPoint};
use editor::{
    Anchor, DisplayPoint, Editor, HighlightKey, NavigationOverlayKey, NavigationOverlayLabel,
    NavigationTargetOverlay, ToPoint as _,
};
use gpui::{Context, FontWeight, HighlightStyle, Hsla, Keystroke, Window, actions, rgb};
use language::Point;
use multi_buffer::MultiBufferRow;
use text::Bias;
use ui::px;

use crate::Vim;
use crate::motion::Motion;
use crate::state::{Mode, Operator};

actions!(
    vim,
    [
        /// Labels every word start on screen, nearest first, and jumps to the
        /// word whose label is typed, like hop.nvim's `HopWord`.
        HopWord,
    ]
);

pub(crate) fn register(editor: &mut Editor, cx: &mut Context<Vim>) {
    Vim::action(editor, cx, Vim::hop_word);
}

enum HopNavigationOverlay {}

const HOP_OVERLAY_KEY: NavigationOverlayKey =
    NavigationOverlayKey::unique::<HopNavigationOverlay>();

const HOP_KEYS: &str = "asdghklqwertyuiopzxcvbnmfj";
const HOP_X_BIAS: u32 = 10;
const HOP_NEXT_KEY: u32 = 0xff007c;
const HOP_NEXT_KEY_1: u32 = 0x00dfff;
const HOP_NEXT_KEY_2: u32 = 0x2b8db3;
const HOP_UNMATCHED: u32 = 0x666666;

#[derive(Clone, Debug, PartialEq)]
pub struct HopHint {
    pub label: String,
    pub target: Anchor,
}

struct HopTargets {
    /// In document order, which is the order a count selects from.
    targets: Vec<Anchor>,
    /// Same indices as `targets`.
    scores: Vec<u32>,
    visible: std::ops::Range<Anchor>,
}

impl Vim {
    fn hop_word(&mut self, _: &HopWord, window: &mut Window, cx: &mut Context<Self>) {
        let count = Vim::take_count(cx);
        let mode = self.mode;
        let Some(found) = self.update_editor(cx, |_, editor, cx| {
            collect_hop_targets(editor, mode, window, cx)
        }) else {
            return;
        };

        let chosen = if found.targets.is_empty() {
            None
        } else if let Some(count) = count {
            found.targets.get(count - 1).copied()
        } else if found.targets.len() == 1 {
            Some(found.targets[0])
        } else {
            let hints = create_hints(&found.targets, &found.scores);
            self.show_hop_ui(&hints, Some(found.visible), cx);
            self.push_operator(Operator::Hop { hints }, window, cx);
            return;
        };

        match chosen {
            Some(target) => self.hop_jump(target, window, cx),
            None => {
                self.clear_operator(window, cx);
                self.status_label = Some(" -> there’s no such thing we can see…".into());
                cx.notify();
            }
        }
    }

    /// Keys outside hop's key set quit hop and are then replayed, as hop.nvim
    /// does with `feedkeys`.
    pub(crate) fn handle_hop_keystroke(
        &mut self,
        keystroke: &Keystroke,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let modifiers = keystroke.modifiers;
        let typed = keystroke.key_char.as_deref().unwrap_or(&keystroke.key);
        let mut chars = typed.chars();
        if !modifiers.control
            && !modifiers.alt
            && !modifiers.platform
            && !modifiers.function
            && let Some(key) = chars.next()
            && chars.next().is_none()
            && HOP_KEYS.contains(key)
        {
            self.hop_input(key, window, cx);
            return;
        }

        self.clear_operator(window, cx);
        let keystroke = keystroke.clone();
        window.defer(cx, move |window, cx| {
            window.dispatch_keystroke(keystroke, cx);
        });
    }

    pub(crate) fn hop_text_input(
        &mut self,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match text.chars().next() {
            Some(key) if HOP_KEYS.contains(key) => self.hop_input(key, window, cx),
            _ => self.clear_operator(window, cx),
        }
    }

    fn hop_input(&mut self, key: char, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Operator::Hop { hints }) = self.active_operator() else {
            return;
        };

        match reduce_hints(hints, key) {
            Reduced::Jump(target) => {
                self.pop_operator(window, cx);
                self.clear_hop_ui(cx);
                self.hop_jump(target, window, cx);
            }
            Reduced::Narrowed(hints) => {
                self.show_hop_ui(&hints, None, cx);
                if let Some(Operator::Hop { hints: active }) = self.operator_stack.last_mut() {
                    *active = hints;
                }
            }
            Reduced::NoMatch => {
                self.status_label = Some(format!("no remaining sequence starts with {key}").into());
                cx.notify();
            }
        }
    }

    fn hop_jump(&mut self, target: Anchor, window: &mut Window, cx: &mut Context<Self>) {
        let operator_pending = self.active_operator().is_some();
        let anchor = if operator_pending {
            // hop.nvim moves one column further in operator-pending mode so the
            // exclusive motion still covers the character under the label.
            self.update_editor(cx, |_, editor, cx| {
                let buffer = editor.buffer().read(cx).snapshot(cx);
                let point = target.to_point(&buffer);
                let next = buffer.chars_at(point).next().map_or(point, |c| {
                    Point::new(point.row, point.column + c.len_utf8() as u32)
                });
                buffer.anchor_after(next)
            })
            .unwrap_or(target)
        } else {
            target
        };
        self.motion(
            Motion::Jump {
                anchor,
                line: false,
            },
            window,
            cx,
        );
        Vim::globals(cx).finish_pending_dot_recording();
    }

    fn show_hop_ui(
        &mut self,
        hints: &[HopHint],
        visible: Option<std::ops::Range<Anchor>>,
        cx: &mut Context<Self>,
    ) {
        self.update_editor(cx, |_, editor, cx| {
            if let Some(visible) = visible {
                editor.highlight_text(
                    HighlightKey::VimHopDim,
                    vec![visible],
                    HighlightStyle {
                        color: Some(rgb(HOP_UNMATCHED).into()),
                        ..HighlightStyle::default()
                    },
                    cx,
                );
            }
            let buffer = editor.buffer().read(cx).snapshot(cx);
            let overlays = hints
                .iter()
                .map(|hint| {
                    let start = hint.target.to_point(&buffer);
                    let line_end =
                        Point::new(start.row, buffer.line_len(MultiBufferRow(start.row)));
                    let covered_end = buffer
                        .chars_at(start)
                        .take(hint.label.chars().count())
                        .take_while(|c| *c != '\n')
                        .fold(start, |end, c| {
                            Point::new(end.row, end.column + c.len_utf8() as u32)
                        })
                        .min(line_end);
                    NavigationTargetOverlay {
                        target_range: hint.target..hint.target,
                        label: hop_label(&hint.label),
                        covered_text_range: Some(hint.target..buffer.anchor_after(covered_end)),
                    }
                })
                .collect();
            editor.set_navigation_overlays(HOP_OVERLAY_KEY, overlays, cx);
        });
    }

    pub(crate) fn clear_hop_ui(&mut self, cx: &mut Context<Self>) {
        self.update_editor(cx, |_, editor, cx| {
            editor.clear_navigation_overlays(HOP_OVERLAY_KEY, cx);
            editor.clear_highlights(HighlightKey::VimHopDim, cx);
        });
    }
}

fn hop_label(label: &str) -> NavigationOverlayLabel {
    let bold = |color: u32| HighlightStyle {
        color: Some(rgb(color).into()),
        font_weight: Some(FontWeight::BOLD),
        ..HighlightStyle::default()
    };
    let first_len = label.chars().next().map_or(0, char::len_utf8);
    let highlights = if first_len == label.len() {
        vec![(0..label.len(), bold(HOP_NEXT_KEY))]
    } else {
        vec![
            (0..first_len, bold(HOP_NEXT_KEY_1)),
            (
                first_len..label.len(),
                HighlightStyle {
                    color: Some(rgb(HOP_NEXT_KEY_2).into()),
                    ..HighlightStyle::default()
                },
            ),
        ]
    };
    NavigationOverlayLabel {
        text: label.to_string().into(),
        text_color: Hsla::from(rgb(HOP_NEXT_KEY)),
        highlights,
        x_offset: px(0.),
        scale_factor: 1.0,
    }
}

fn collect_hop_targets(
    editor: &mut Editor,
    mode: Mode,
    window: &mut Window,
    cx: &mut Context<Editor>,
) -> HopTargets {
    let snapshot = editor.snapshot(window, cx);
    let display = &snapshot.display_snapshot;
    let buffer = display.buffer_snapshot();

    let scroll = snapshot.scroll_position();
    let row_count = display.max_point().row().0 + 1;
    let first_row = (scroll.y.floor().max(0.0) as u32).min(row_count - 1);
    let end_row = editor
        .visible_line_count()
        .map_or(row_count, |lines| (scroll.y + lines).ceil() as u32)
        .clamp(first_row + 1, row_count);
    let columns = editor
        .visible_column_count()
        .map(|count| scroll.x.max(0.0)..scroll.x.max(0.0) + count);

    let visible_start =
        display.display_point_to_point(DisplayPoint::new(DisplayRow(first_row), 0), Bias::Left);
    let last_row = DisplayRow(end_row - 1);
    let visible_end = display.display_point_to_point(
        DisplayPoint::new(last_row, display.line_len(last_row)),
        Bias::Right,
    );

    let selection = editor.selections.newest::<Point>(display);
    let mut cursor = selection.head();
    if mode.is_visual() && !selection.reversed && !selection.is_empty() {
        cursor = buffer.clip_point(
            Point::new(cursor.row, cursor.column.saturating_sub(1)),
            Bias::Left,
        );
    }

    let mut targets = Vec::new();
    let mut scores = Vec::new();
    for row in visible_start.row..=visible_end.row {
        if display.is_line_folded(MultiBufferRow(row)) {
            continue;
        }
        let line_start = Point::new(row, 0);
        let classifier = buffer.char_classifier_at(line_start);
        let line_len = buffer.line_len(MultiBufferRow(row));
        let line: String = buffer
            .text_for_range(line_start..Point::new(row, line_len))
            .collect();
        for column in word_starts(&line, |c| classifier.is_word(c)) {
            let point = Point::new(row, column);
            let display_point = point.to_display_point(display);
            if display_point.row().0 < first_row || display_point.row().0 >= end_row {
                continue;
            }
            if let Some(columns) = &columns
                && !columns.contains(&(display_point.column() as f64))
            {
                continue;
            }
            let score = manhattan_score(cursor, point);
            if score == 0 {
                continue;
            }
            targets.push(buffer.anchor_before(point));
            scores.push(score);
        }
    }

    HopTargets {
        targets,
        scores,
        visible: buffer.anchor_before(visible_start)..buffer.anchor_after(visible_end),
    }
}

/// Byte columns where a run of word characters starts, matching hop's `\k\+`.
fn word_starts(line: &str, is_word: impl Fn(char) -> bool) -> Vec<u32> {
    let mut starts = Vec::new();
    let mut previous_is_word = false;
    for (column, c) in line.char_indices() {
        let current_is_word = is_word(c);
        if current_is_word && !previous_is_word {
            starts.push(column as u32);
        }
        previous_is_word = current_is_word;
    }
    starts
}

/// hop.nvim's `manh_distance`, with byte columns like Neovim's cursor columns.
fn manhattan_score(cursor: Point, target: Point) -> u32 {
    HOP_X_BIAS * cursor.row.abs_diff(target.row) + cursor.column.abs_diff(target.column)
}

/// The nearest target gets the first permutation, so close words get the
/// shortest labels. Equal scores keep document order.
fn create_hints(targets: &[Anchor], scores: &[u32]) -> Vec<HopHint> {
    let mut order: Vec<usize> = (0..targets.len()).collect();
    order.sort_by_key(|&index| scores[index]);
    let keys: Vec<char> = HOP_KEYS.chars().collect();
    let labels = permutations(&keys, targets.len());
    let mut hints: Vec<Option<HopHint>> = vec![None; targets.len()];
    for (index, label) in order.into_iter().zip(labels) {
        hints[index] = Some(HopHint {
            label,
            target: targets[index],
        });
    }
    hints.into_iter().flatten().collect()
}

#[derive(Debug, PartialEq)]
enum Reduced {
    Jump(Anchor),
    Narrowed(Vec<HopHint>),
    NoMatch,
}

fn reduce_hints(hints: Vec<HopHint>, key: char) -> Reduced {
    let mut remaining = Vec::new();
    for mut hint in hints {
        if hint.label.starts_with(key) {
            hint.label.remove(0);
            if hint.label.is_empty() {
                return Reduced::Jump(hint.target);
            }
            remaining.push(hint);
        }
    }
    if remaining.is_empty() {
        Reduced::NoMatch
    } else {
        Reduced::Narrowed(remaining)
    }
}

struct TrieNode {
    key: char,
    children: Vec<TrieNode>,
}

impl TrieNode {
    fn new(key: char) -> Self {
        Self {
            key,
            children: Vec::new(),
        }
    }
}

/// hop.nvim's `TrieBacktrackFilling`. Pointers keep hop's one-based indices so
/// the backtracking stays line for line comparable with `perm.lua`.
fn permutations(keys: &[char], n: usize) -> Vec<String> {
    let mut trie = Vec::new();
    let mut pointer = Vec::new();
    for _ in 0..n {
        pointer = next_permutation(keys, &mut trie, pointer);
    }

    fn collect(node: &TrieNode, prefix: &mut String, out: &mut Vec<String>) {
        prefix.push(node.key);
        if node.children.is_empty() {
            out.push(prefix.clone());
        } else {
            for child in &node.children {
                collect(child, prefix, out);
            }
        }
        prefix.pop();
    }

    let mut out = Vec::with_capacity(n);
    for node in &trie {
        collect(node, &mut String::new(), &mut out);
    }
    out
}

fn next_permutation(keys: &[char], trie: &mut Vec<TrieNode>, pointer: Vec<usize>) -> Vec<usize> {
    fn layer<'a>(trie: &'a mut Vec<TrieNode>, pointer: &[usize]) -> &'a mut Vec<TrieNode> {
        pointer
            .iter()
            .fold(trie, |layer, &index| &mut layer[index - 1].children)
    }

    fn next_key(keys: &[char], key: char) -> Option<char> {
        let index = keys.iter().position(|k| *k == key)?;
        keys.get(index + 1).copied()
    }

    fn deepen(depth: usize, fill: usize, mut pointer: Vec<usize>) -> Vec<usize> {
        pointer.resize(depth.max(pointer.len()), fill);
        pointer
    }

    fn add_first_two(keys: &[char], layer: &mut Vec<TrieNode>) {
        layer.push(TrieNode::new(keys[0]));
        if let Some(second) = next_key(keys, keys[0]) {
            layer.push(TrieNode::new(second));
        }
    }

    if trie.is_empty() {
        trie.push(TrieNode::new(keys[0]));
        return pointer;
    }

    let current = layer(trie, &pointer);
    let last_key = current.last().expect("hop trie layers are never empty").key;
    if let Some(key) = next_key(keys, last_key) {
        current.push(TrieNode::new(key));
        return pointer;
    }

    let depth = pointer.len();
    let mut pointer = pointer;
    while let Some(&last_index) = pointer.last() {
        if last_index > 1 {
            *pointer.last_mut().unwrap() = last_index - 1;
            let pointer = deepen(depth, keys.len(), pointer);
            add_first_two(keys, layer(trie, &pointer));
            return pointer;
        }
        pointer.pop();
    }

    let mut pointer = deepen(depth, keys.len(), pointer);
    pointer.push(trie.len());
    add_first_two(keys, layer(trie, &pointer));
    pointer
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{VimAddon, test::VimTestContext};
    use indoc::indoc;

    fn hop_labels(cx: &mut VimTestContext) -> Vec<(String, String)> {
        cx.update_editor(|editor, _, cx| {
            let hints = match editor
                .addon::<VimAddon>()
                .unwrap()
                .entity
                .read(cx)
                .operator_stack
                .last()
                .cloned()
            {
                Some(Operator::Hop { hints }) => hints,
                other => panic!("expected an active hop, got {other:?}"),
            };
            let buffer = editor.buffer().read(cx).snapshot(cx);
            hints
                .into_iter()
                .map(|hint| {
                    let word = buffer
                        .chars_at(hint.target.to_point(&buffer))
                        .take_while(|c| c.is_alphanumeric())
                        .collect();
                    (hint.label, word)
                })
                .collect()
        })
    }

    /// Covered label ranges and dimmed ranges currently drawn by hop.
    fn hop_ui(cx: &mut VimTestContext) -> (usize, usize) {
        cx.update_editor(|editor, window, cx| {
            let snapshot = editor.snapshot(window, cx);
            let count = |key| {
                snapshot
                    .text_highlight_ranges(key)
                    .map_or(0, |ranges| ranges.1.len())
            };
            (
                count(HighlightKey::NavigationOverlay(HOP_OVERLAY_KEY)),
                count(HighlightKey::VimHopDim),
            )
        })
    }

    fn status_label(cx: &mut VimTestContext) -> Option<String> {
        cx.update_editor(|editor, _, cx| {
            editor
                .addon::<VimAddon>()
                .unwrap()
                .entity
                .read(cx)
                .status_label
                .as_ref()
                .map(|label| label.to_string())
        })
    }

    fn labelled(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(label, word)| (label.to_string(), word.to_string()))
            .collect()
    }

    #[gpui::test]
    async fn test_hop_labels_nearest_words_and_jumps(cx: &mut gpui::TestAppContext) {
        let mut cx = VimTestContext::new(cx, true).await;
        cx.set_state("ˇfoo bar baz\nqux", Mode::Normal);

        cx.simulate_keystrokes("g w");
        assert_eq!(
            hop_labels(&mut cx),
            labelled(&[("a", "bar"), ("s", "baz"), ("d", "qux")])
        );
        assert_eq!(hop_ui(&mut cx), (3, 1));

        cx.simulate_keystrokes("s");
        cx.assert_state("foo bar ˇbaz\nqux", Mode::Normal);
        assert_eq!(cx.active_operator(), None);
        assert_eq!(hop_ui(&mut cx), (0, 0));
    }

    #[gpui::test]
    async fn test_hop_far_words_take_two_keys(cx: &mut gpui::TestAppContext) {
        let mut cx = VimTestContext::new(cx, true).await;
        let words: Vec<String> = (0..30).map(|i| format!("w{i:02}")).collect();
        cx.set_state(&format!("ˇ{}", words.join(" ")), Mode::Normal);

        cx.simulate_keystrokes("g w");
        let labels = hop_labels(&mut cx);
        assert_eq!(labels.len(), 29);
        assert_eq!(labels[0], ("a".to_string(), "w01".to_string()));
        assert_eq!(labels[24], ("f".to_string(), "w25".to_string()));
        assert_eq!(
            labels[25..],
            labelled(&[("ja", "w26"), ("js", "w27"), ("jd", "w28"), ("jg", "w29")])
        );

        cx.simulate_keystrokes("j");
        assert_eq!(
            hop_labels(&mut cx),
            labelled(&[("a", "w26"), ("s", "w27"), ("d", "w28"), ("g", "w29")])
        );
        assert_eq!(hop_ui(&mut cx), (4, 1));

        cx.simulate_keystrokes("d");
        let mut expected = words.clone();
        expected[28] = format!("ˇ{}", expected[28]);
        cx.assert_state(&expected.join(" "), Mode::Normal);
    }

    #[gpui::test]
    async fn test_hop_key_without_label_keeps_hinting(cx: &mut gpui::TestAppContext) {
        let mut cx = VimTestContext::new(cx, true).await;
        cx.set_state("ˇfoo bar baz\nqux", Mode::Normal);

        cx.simulate_keystrokes("g w z");
        assert_eq!(
            status_label(&mut cx).as_deref(),
            Some("no remaining sequence starts with z")
        );
        assert_eq!(hop_labels(&mut cx).len(), 3);

        cx.simulate_keystrokes("a");
        cx.assert_state("foo ˇbar baz\nqux", Mode::Normal);
    }

    #[gpui::test]
    async fn test_hop_quits_and_replays_other_keys(cx: &mut gpui::TestAppContext) {
        let mut cx = VimTestContext::new(cx, true).await;
        cx.set_state("ˇfoo bar baz\nqux", Mode::Normal);

        cx.simulate_keystrokes("g w $");
        cx.run_until_parked();
        cx.assert_state("foo bar baˇz\nqux", Mode::Normal);
        assert_eq!(cx.active_operator(), None);
        assert_eq!(hop_ui(&mut cx), (0, 0));

        cx.simulate_keystrokes("g w escape");
        cx.assert_state("foo bar baˇz\nqux", Mode::Normal);
        assert_eq!(cx.active_operator(), None);
        assert_eq!(hop_ui(&mut cx), (0, 0));
    }

    // Expected states below were recorded by running hop.nvim in Neovim.
    #[gpui::test]
    async fn test_hop_as_operator_motion(cx: &mut gpui::TestAppContext) {
        let mut cx = VimTestContext::new(cx, true).await;

        cx.set_state("ˇfoo bar baz\nqux", Mode::Normal);
        cx.simulate_keystrokes("d g w s");
        cx.assert_state("ˇaz\nqux", Mode::Normal);

        cx.set_state("ˇfoo bar baz\nqux", Mode::Normal);
        cx.simulate_keystrokes("d g w d");
        cx.assert_state("ˇux", Mode::Normal);

        cx.set_state("foo bar ˇbaz\nqux", Mode::Normal);
        cx.simulate_keystrokes("d g w a");
        cx.assert_state("foo bˇbaz\nqux", Mode::Normal);
        assert_eq!(hop_ui(&mut cx), (0, 0));
    }

    #[gpui::test]
    async fn test_hop_dot_repeat_asks_for_a_new_label(cx: &mut gpui::TestAppContext) {
        let mut cx = VimTestContext::new(cx, true).await;
        cx.set_state("ˇfoo bar baz qux one", Mode::Normal);

        cx.simulate_keystrokes("d g w a");
        cx.assert_state("ˇar baz qux one", Mode::Normal);

        cx.simulate_keystrokes(".");
        cx.run_until_parked();
        assert_eq!(
            hop_labels(&mut cx),
            labelled(&[("a", "baz"), ("s", "qux"), ("d", "one")])
        );

        cx.simulate_keystrokes("s");
        cx.assert_state("ˇux one", Mode::Normal);
        assert_eq!(hop_ui(&mut cx), (0, 0));

        cx.simulate_keystrokes(".");
        cx.run_until_parked();
        cx.assert_state("ˇne", Mode::Normal);
        assert_eq!(cx.active_operator(), None);
    }

    #[gpui::test]
    async fn test_hop_extends_visual_selection(cx: &mut gpui::TestAppContext) {
        let mut cx = VimTestContext::new(cx, true).await;
        cx.set_state("ˇfoo bar baz\nqux", Mode::Normal);

        cx.simulate_keystrokes("v g w s");
        cx.assert_state("«foo bar bˇ»az\nqux", Mode::Visual);
    }

    #[gpui::test]
    async fn test_hop_count_and_sole_target_jump_directly(cx: &mut gpui::TestAppContext) {
        let mut cx = VimTestContext::new(cx, true).await;

        cx.set_state("ˇfoo bar baz qux", Mode::Normal);
        cx.simulate_keystrokes("3 g w");
        cx.assert_state("foo bar baz ˇqux", Mode::Normal);
        assert_eq!(cx.active_operator(), None);

        cx.set_state("ˇfoo bar baz\nqux", Mode::Normal);
        cx.simulate_keystrokes("d 3 g w");
        cx.assert_state("ˇux", Mode::Normal);

        cx.set_state("ˇfoo bar", Mode::Normal);
        cx.simulate_keystrokes("g w");
        cx.assert_state("foo ˇbar", Mode::Normal);
        assert_eq!(cx.active_operator(), None);
        assert_eq!(hop_ui(&mut cx), (0, 0));
    }

    #[gpui::test]
    async fn test_hop_without_targets_reports_and_cancels(cx: &mut gpui::TestAppContext) {
        let mut cx = VimTestContext::new(cx, true).await;

        cx.set_state("ˇfoo", Mode::Normal);
        cx.simulate_keystrokes("d g w");
        cx.assert_state("ˇfoo", Mode::Normal);
        assert_eq!(cx.active_operator(), None);
        assert_eq!(
            status_label(&mut cx).as_deref(),
            Some(" -> there’s no such thing we can see…")
        );

        cx.simulate_keystrokes("x");
        cx.assert_state("ˇoo", Mode::Normal);
    }

    #[gpui::test]
    async fn test_hop_skips_folded_lines(cx: &mut gpui::TestAppContext) {
        let mut cx = VimTestContext::new(cx, true).await;
        cx.set_state(
            indoc! {"
                ˇfn main() {
                    hidden();
                }
                last
            "},
            Mode::Normal,
        );
        cx.simulate_keystrokes("j shift-v j z f g g g w");
        assert_eq!(
            hop_labels(&mut cx),
            labelled(&[("a", "main"), ("s", "last")])
        );
    }

    #[test]
    fn labels_use_hop_highlight_groups() {
        let color = |hex: u32| Some(Hsla::from(rgb(hex)));
        let single = hop_label("a");
        assert_eq!(single.highlights.len(), 1);
        assert_eq!(single.highlights[0].0, 0..1);
        assert_eq!(single.highlights[0].1.color, color(HOP_NEXT_KEY));
        assert_eq!(single.highlights[0].1.font_weight, Some(FontWeight::BOLD));

        let double = hop_label("js");
        assert_eq!(double.highlights[0].0, 0..1);
        assert_eq!(double.highlights[0].1.color, color(HOP_NEXT_KEY_1));
        assert_eq!(double.highlights[0].1.font_weight, Some(FontWeight::BOLD));
        assert_eq!(double.highlights[1].0, 1..2);
        assert_eq!(double.highlights[1].1.color, color(HOP_NEXT_KEY_2));
        assert_eq!(double.highlights[1].1.font_weight, None);
    }

    #[test]
    fn permutations_match_hop_nvim() {
        let keys: Vec<char> = HOP_KEYS.chars().collect();
        // Generated by running hop.nvim 707049f's own `perm.lua` in Neovim.
        let golden = include_str!("../test_data/hop_permutations.txt");
        let mut checked = 0;
        for line in golden.lines() {
            let (n, labels) = line.split_once(": ").unwrap();
            let expected: Vec<&str> = labels.split(' ').collect();
            let n: usize = n.parse().unwrap();
            assert_eq!(permutations(&keys, n), expected, "n = {n}");
            checked += 1;
        }
        assert_eq!(checked, 17);
        assert!(permutations(&keys, 0).is_empty());
    }

    #[test]
    fn word_starts_follow_keyword_runs() {
        let is_word = |c: char| c.is_alphanumeric() || c == '_';
        assert_eq!(
            word_starts("  foo_bar(baz, 42) é", is_word),
            vec![2, 10, 15, 19]
        );
        assert_eq!(word_starts("", is_word), Vec::<u32>::new());
    }

    #[test]
    fn score_weights_rows_ten_times_columns() {
        let cursor = Point::new(5, 4);
        assert_eq!(manhattan_score(cursor, Point::new(5, 4)), 0);
        assert_eq!(manhattan_score(cursor, Point::new(5, 0)), 4);
        assert_eq!(manhattan_score(cursor, Point::new(6, 4)), 10);
        assert_eq!(manhattan_score(cursor, Point::new(3, 9)), 25);
    }
}

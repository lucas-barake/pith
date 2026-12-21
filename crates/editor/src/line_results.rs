use gpui::{Context, SharedString};
use multi_buffer::{Anchor, MultiBufferSnapshot, ToPoint as _};
use ui::Color;

use crate::Editor;

/// What running a file printed at one of its lines, shown after the end of that line.
#[derive(Clone)]
pub struct LineResult {
    pub text: SharedString,
    /// Shown when the mouse is over the text.
    pub details: SharedString,
    pub color: Color,
}

#[derive(Default)]
pub(crate) struct LineResults {
    results: Vec<(Anchor, LineResult)>,
    /// The file was edited since it ran.
    pub(crate) outdated: bool,
}

impl LineResults {
    pub(crate) fn by_row<'a>(
        &'a self,
        snapshot: &'a MultiBufferSnapshot,
    ) -> impl Iterator<Item = (u32, &'a LineResult)> {
        self.results
            .iter()
            .map(|(anchor, result)| (anchor.to_point(snapshot).row, result))
    }
}

impl Editor {
    /// Shows each result after the line that its anchor is on, in place of earlier results.
    pub fn set_line_results(&mut self, results: Vec<(Anchor, LineResult)>, cx: &mut Context<Self>) {
        self.line_results.results = results;
        cx.notify();
    }

    pub fn clear_line_results(&mut self, cx: &mut Context<Self>) {
        self.line_results = LineResults::default();
        cx.notify();
    }

    /// The results with the row each is on now.
    pub fn line_results(&self, cx: &gpui::App) -> Vec<(u32, LineResult)> {
        let snapshot = self.buffer.read(cx).snapshot(cx);
        self.line_results
            .by_row(&snapshot)
            .map(|(row, result)| (row, result.clone()))
            .collect()
    }
}

use editor::Editor;
use git::repository::RepoPath;
use gpui::{App, Entity, Subscription};
use language::{Anchor, Buffer, OffsetRangeExt as _, Point};
use serde::{Deserialize, Serialize};
use std::{fmt::Write as _, ops::RangeInclusive};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Side {
    /// The file as it is now.
    New,
    /// The file at the base of the review, for lines that were removed.
    Old,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct CommentRecord {
    pub path: String,
    pub side: Side,
    /// Rows counted from 0, both included.
    pub start_row: u32,
    pub end_row: u32,
    /// The lines as they were when the comment was written.
    pub code: String,
    pub text: String,
    /// Whether the commented lines are no longer what they were.
    pub outdated: bool,
}

pub(super) struct Comment {
    pub id: usize,
    pub path: RepoPath,
    pub record: CommentRecord,
    /// Follows the lines while the file is edited.
    pub position: Option<(Entity<Buffer>, std::ops::Range<Anchor>)>,
    pub composer: Option<Composer>,
}

pub(super) struct Composer {
    pub editor: Entity<Editor>,
    /// The text to go back to when the edit is cancelled.
    pub original: String,
    pub _subscription: Subscription,
}

impl Comment {
    pub fn is_empty(&self) -> bool {
        self.record.text.trim().is_empty()
    }

    /// Whether nothing was ever written in it.
    pub fn is_blank_draft(&self) -> bool {
        self.is_empty()
            && self
                .composer
                .as_ref()
                .is_some_and(|composer| composer.original.is_empty())
    }

    /// Finds the commented lines in the buffer, which may have changed since the
    /// comment was saved, and follows them from now on.
    pub fn attach(&mut self, buffer: Entity<Buffer>, cx: &App) {
        let snapshot = buffer.read(cx).snapshot();
        self.record.locate(&snapshot.text());
        let last_row = snapshot.max_point().row;
        let start = Point::new(self.record.start_row.min(last_row), 0);
        let end_row = self.record.end_row.min(last_row);
        let end = Point::new(end_row, snapshot.line_len(end_row));
        let range = snapshot.anchor_after(start)..snapshot.anchor_before(end);
        self.position = Some((buffer, range));
    }

    /// Brings the saved rows up to date with the edits made to the file.
    pub fn update_position(&mut self, cx: &App) {
        let Some((buffer, range)) = &self.position else {
            return;
        };
        let buffer = buffer.read(cx);
        let range = range.to_point(buffer);
        self.record.start_row = range.start.row;
        self.record.end_row = range.end.row.max(range.start.row);
        let start = Point::new(self.record.start_row, 0);
        let end = Point::new(self.record.end_row, buffer.line_len(self.record.end_row));
        self.record.outdated = !buffer
            .text_for_range(start..end)
            .flat_map(str::chars)
            .eq(self.record.code.chars());
    }
}

impl CommentRecord {
    pub fn rows(&self) -> RangeInclusive<u32> {
        self.start_row..=self.end_row
    }

    pub fn line_label(&self) -> String {
        let old = match self.side {
            Side::New => "",
            Side::Old => "old ",
        };
        if self.start_row == self.end_row {
            format!("{old}line {}", self.start_row + 1)
        } else {
            format!("{old}lines {}–{}", self.start_row + 1, self.end_row + 1)
        }
    }

    /// Moves the comment to the closest place in the text with the same lines.
    /// When there is none, it stays where it was and is marked as outdated.
    pub fn locate(&mut self, text: &str) {
        let lines = text.split('\n').collect::<Vec<_>>();
        let code = self.code.split('\n').collect::<Vec<_>>();
        let row = lines
            .windows(code.len())
            .enumerate()
            .filter(|(_, window)| *window == code.as_slice())
            .map(|(row, _)| row as u32)
            .min_by_key(|row| row.abs_diff(self.start_row));
        self.outdated = row.is_none();
        if let Some(row) = row {
            self.start_row = row;
            self.end_row = row + code.len() as u32 - 1;
        }
    }
}

/// What the comments are about, for an agent that may work in another folder.
pub(super) struct MessageContext<'a> {
    pub branch: Option<&'a str>,
    pub base: &'a str,
    pub root: &'a str,
}

/// The comments as a message that an agent can act on without the editor.
pub(super) fn message(context: MessageContext, comments: &[CommentRecord], note: &str) -> String {
    let mut message = String::from("Review comments on ");
    match context.branch {
        Some(branch) => write!(message, "`{branch}`").ok(),
        None => write!(message, "a detached commit").ok(),
    };
    let compared_with = match context.base {
        "HEAD" => "uncommitted changes".to_string(),
        base => format!("compared with `{base}`"),
    };
    writeln!(message, " ({compared_with}) in `{}`:", context.root).ok();

    for (index, comment) in comments.iter().enumerate() {
        let lines = if comment.start_row == comment.end_row {
            format!("{}", comment.start_row + 1)
        } else {
            format!("{}-{}", comment.start_row + 1, comment.end_row + 1)
        };
        let mut remarks = Vec::new();
        if comment.side == Side::Old {
            remarks.push("removed lines, numbered as in the base version");
        }
        if comment.outdated {
            remarks.push("these lines have changed since the comment was written");
        }
        let remarks = if remarks.is_empty() {
            String::new()
        } else {
            format!(" ({})", remarks.join("; "))
        };
        writeln!(
            message,
            "\n{}. `{}:{lines}`{remarks}",
            index + 1,
            comment.path
        )
        .ok();
        let fence = fence(&comment.code);
        let language = comment
            .path
            .rsplit_once('/')
            .map_or(comment.path.as_str(), |(_, name)| name)
            .rsplit_once('.')
            .map_or("", |(_, extension)| extension);
        writeln!(message, "{fence}{language}\n{}\n{fence}", comment.code).ok();
        writeln!(message, "{}", comment.text.trim()).ok();
    }

    if !note.trim().is_empty() {
        writeln!(message, "\nOverall: {}", note.trim()).ok();
    }
    message
}

/// A code fence longer than any run of backticks in the code.
fn fence(code: &str) -> String {
    let longest = code
        .split(|character| character != '`')
        .map(str::len)
        .max()
        .unwrap_or(0);
    "`".repeat(longest.max(2) + 1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    fn record(code: &str, start_row: u32) -> CommentRecord {
        CommentRecord {
            path: "src/main.rs".into(),
            side: Side::New,
            start_row,
            end_row: start_row + code.matches('\n').count() as u32,
            code: code.into(),
            text: "Why?".into(),
            outdated: false,
        }
    }

    #[test]
    fn test_locate_follows_the_closest_copy_of_the_lines() {
        let mut comment = record("b\nc", 5);
        comment.locate("b\nc\n\n\n\n\n\nb\nc\nd");
        assert_eq!((comment.rows(), comment.outdated), (7..=8, false));

        comment.locate("b\nx");
        assert_eq!((comment.rows(), comment.outdated), (7..=8, true));

        comment.locate("a\nb\nc");
        assert_eq!((comment.rows(), comment.outdated), (1..=2, false));
    }

    #[test]
    fn test_message() {
        let removed = CommentRecord {
            side: Side::Old,
            outdated: true,
            text: "Keep this.\n".into(),
            ..record("let a = \"```\";", 9)
        };
        let context = MessageContext {
            branch: Some("feature"),
            base: "main",
            root: "/repo",
        };
        assert_eq!(
            message(context, &[record("a\nb", 2), removed], "Nice\n"),
            "Review comments on `feature` (compared with `main`) in `/repo`:

1. `src/main.rs:3-4`
```rs
a
b
```
Why?

2. `src/main.rs:10` (removed lines, numbered as in the base version; these lines have changed since the comment was written)
````rs
let a = \"```\";
````
Keep this.

Overall: Nice
"
        );
    }
}

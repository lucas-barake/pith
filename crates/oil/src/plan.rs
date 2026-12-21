use std::collections::{HashMap, HashSet};
use std::fmt;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ListedEntry {
    pub name: String,
    pub is_dir: bool,
}

/// An entry on disk that a line stands for.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Source {
    pub path: PathBuf,
    pub is_dir: bool,
}

/// A line of an edited directory buffer. `source` is the entry the line stands for, however
/// it was renamed or wherever it was pasted, or `None` when the line names something new.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EditedLine {
    pub text: String,
    pub source: Option<Source>,
}

impl EditedLine {
    /// Whether the line has no name. A name can be nothing but spaces, so a line that still
    /// reads like its entry is not blank.
    pub fn is_blank(&self) -> bool {
        self.text.trim().is_empty() && self.kept_name().is_none()
    }

    /// The name of the entry if the line still ends in it, after the folder in front of it.
    pub fn kept_name(&self) -> Option<(&str, &str)> {
        let source = self.source.as_ref()?;
        let name = source.path.file_name()?.to_str()?;
        let folder = self.text.strip_suffix(&line_text(name, source.is_dir))?;
        (folder.is_empty() || folder.ends_with('/')).then_some((folder, name))
    }
}

#[derive(Clone, Debug)]
pub struct EditedDir {
    pub dir: PathBuf,
    /// The project folder that contains `dir`. A `../` in a line cannot climb out of it.
    pub root: Option<PathBuf>,
    pub listed: Vec<ListedEntry>,
    pub lines: Vec<EditedLine>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Op {
    Create { path: PathBuf, is_dir: bool },
    Move { from: PathBuf, to: PathBuf, is_dir: bool },
    Copy { from: PathBuf, to: PathBuf, is_dir: bool },
    Delete { path: PathBuf, is_dir: bool },
}

impl Op {
    /// Whether the user should confirm this operation before it runs: anything that
    /// removes or relocates existing data outside a plain in-place rename.
    pub fn needs_confirmation(&self) -> bool {
        match self {
            Op::Create { .. } => false,
            Op::Move { from, to, .. } => from.parent() != to.parent(),
            Op::Copy { .. } | Op::Delete { .. } => true,
        }
    }

    /// The path this operation fills.
    pub fn target(&self) -> Option<&PathBuf> {
        match self {
            Op::Create { path, .. } => Some(path),
            Op::Move { to, .. } | Op::Copy { to, .. } => Some(to),
            Op::Delete { .. } => None,
        }
    }

    /// The operation in words, with paths relative to the project folder.
    pub fn describe(&self, root: Option<&Path>) -> String {
        let show = |path: &Path, is_dir: bool| {
            let relative = root.and_then(|root| path.strip_prefix(root).ok());
            let slash = if is_dir { "/" } else { "" };
            format!("{}{slash}", relative.unwrap_or(path).display())
        };
        match self {
            Op::Create { path, is_dir } => format!("Create {}", show(path, *is_dir)),
            Op::Move { from, to, is_dir } => {
                let verb = if from.parent() == to.parent() { "Rename" } else { "Move" };
                format!("{verb} {} to {}", show(from, *is_dir), show(to, *is_dir))
            }
            Op::Copy { from, to, is_dir } => {
                format!("Copy {} to {}", show(from, *is_dir), show(to, *is_dir))
            }
            Op::Delete { path, is_dir } => format!("Trash {}", show(path, *is_dir)),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PlanError {
    InvalidName { dir: PathBuf, name: String },
    Duplicate { path: PathBuf },
    AlreadyExists { path: PathBuf },
    IntoItself { path: PathBuf },
}

impl fmt::Display for PlanError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = |path: &Path| path.file_name().unwrap_or_default().display().to_string();
        let folder = |path: &Path| path.parent().map(name).unwrap_or_default();
        match self {
            PlanError::InvalidName { dir, name: text } => {
                write!(f, "{text} is not a valid name in {}", name(dir))
            }
            PlanError::Duplicate { path } => {
                write!(f, "{} is listed twice in {}", name(path), folder(path))
            }
            PlanError::AlreadyExists { path } => {
                write!(f, "{} already exists in {}", name(path), folder(path))
            }
            PlanError::IntoItself { path } => write!(f, "{} cannot go inside itself", name(path)),
        }
    }
}

impl std::error::Error for PlanError {}

/// The name of an entry as a line shows it. Line breaks are legal in file names (`Icon\r` is
/// the file macOS keeps custom folder icons in) but would split the line.
pub fn shown_name(name: &str) -> String {
    name.replace('\n', "␤").replace('\r', "␍")
}

pub fn line_text(name: &str, is_dir: bool) -> String {
    let slash = if is_dir { "/" } else { "" };
    format!("{}{slash}", shown_name(name))
}

/// Resolves a line to the path it asks for and whether it names a directory, or `None` for a
/// blank line. A trailing slash marks a directory. Absolute paths and empty or `.` parts are
/// rejected. Leading `..` parts are only accepted for a line that stands for an existing
/// entry, and only while they stay inside the project folder.
pub fn target(
    dir: &Path,
    root: Option<&Path>,
    line: &EditedLine,
) -> Result<Option<(PathBuf, bool)>, PlanError> {
    let trimmed = line.text.trim();
    // An untouched name is kept exactly, even where the line cannot show it exactly.
    let kept = line.kept_name();
    // A lone slash is a new folder that has no name yet.
    if kept.is_none() && matches!(trimmed, "" | "/") {
        return Ok(None);
    }
    let invalid = || PlanError::InvalidName {
        dir: dir.to_path_buf(),
        name: trimmed.to_string(),
    };
    let (parts, kept_name, is_dir) = match (kept, &line.source) {
        (Some((folder, name)), Some(source)) => {
            (folder.trim_start().strip_suffix('/'), Some(name), source.is_dir)
        }
        _ => (Some(trimmed.trim_end_matches('/')), None, trimmed.ends_with('/')),
    };
    if parts.is_some_and(|parts| parts.is_empty() || parts.contains('\0')) {
        return Err(invalid());
    }
    let mut path = dir.to_path_buf();
    let mut climbing = true;
    for part in parts.into_iter().flat_map(|parts| parts.split('/')) {
        match part {
            "" | "." => return Err(invalid()),
            ".." => {
                let inside_root = root.is_some_and(|root| path != root && path.starts_with(root));
                if !climbing || line.source.is_none() || !inside_root {
                    return Err(invalid());
                }
                path.pop();
            }
            part => {
                climbing = false;
                path.push(part);
            }
        }
    }
    match kept_name {
        Some(name) => path.push(name),
        None if climbing => return Err(invalid()),
        None => {}
    }
    Ok(Some((path, is_dir)))
}

/// Where `path` is once `ops` are done, or `None` when it went to the Trash. An entry follows
/// the closest folder above it that an operation names.
pub fn final_path(ops: &[Op], path: &Path) -> Option<PathBuf> {
    let closest = ops
        .iter()
        .filter_map(|op| match op {
            Op::Move { from, to, .. } => Some((from, Some(to))),
            Op::Delete { path, .. } => Some((path, None)),
            Op::Copy { .. } | Op::Create { .. } => None,
        })
        .filter(|(from, _)| path.starts_with(from))
        .max_by_key(|(from, _)| from.components().count());
    match closest {
        None => Some(path.to_path_buf()),
        Some((from, to)) => match path.strip_prefix(from) {
            Ok(rest) if rest.as_os_str().is_empty() => to.cloned(),
            Ok(rest) => Some(to?.join(rest)),
            Err(_) => Some(path.to_path_buf()),
        },
    }
}

/// Indexes of a listing and a line in it.
type LineId = (usize, usize);

/// Works out where every listed entry ends up. A line is read against the place its own folder
/// ends up in, so renaming a folder carries along what was edited inside it.
struct Planner<'a> {
    dirs: &'a [EditedDir],
    is_listed: HashMap<PathBuf, bool>,
    lines_of: HashMap<&'a Path, Vec<LineId>>,
    /// `None` while an entry is being worked out, which it only meets again inside itself.
    finals: HashMap<PathBuf, Option<Option<PathBuf>>>,
    /// The line each entry follows. Its other lines are copies.
    followed: HashSet<LineId>,
}

impl<'a> Planner<'a> {
    fn new(dirs: &'a [EditedDir]) -> Self {
        let mut is_listed = HashMap::default();
        let mut lines_of: HashMap<&Path, Vec<LineId>> = HashMap::default();
        for (dir_index, edited) in dirs.iter().enumerate() {
            for entry in &edited.listed {
                is_listed.insert(edited.dir.join(&entry.name), entry.is_dir);
            }
            for (line_index, line) in edited.lines.iter().enumerate() {
                if let Some(source) = &line.source {
                    lines_of
                        .entry(source.path.as_path())
                        .or_default()
                        .push((dir_index, line_index));
                }
            }
        }
        Self {
            dirs,
            is_listed,
            lines_of,
            finals: HashMap::default(),
            followed: HashSet::default(),
        }
    }

    fn line(&self, (dir, line): LineId) -> (&'a EditedDir, &'a EditedLine) {
        (&self.dirs[dir], &self.dirs[dir].lines[line])
    }

    /// The path a line asks for, or `None` when it is blank or its folder goes to the Trash.
    fn target(&mut self, id: LineId) -> Result<Option<(PathBuf, bool)>, PlanError> {
        let (edited, line) = self.line(id);
        match self.final_path(&edited.dir)? {
            Some(dir) => target(&dir, edited.root.as_deref(), line),
            None => Ok(None),
        }
    }

    /// Where an entry is when it only goes along with its folder.
    fn carried(&mut self, path: &Path) -> Result<Option<PathBuf>, PlanError> {
        match (path.parent(), path.file_name()) {
            (Some(parent), Some(name)) => {
                Ok(self.final_path(parent)?.map(|parent| parent.join(name)))
            }
            _ => Ok(Some(path.to_path_buf())),
        }
    }

    fn final_path(&mut self, path: &Path) -> Result<Option<PathBuf>, PlanError> {
        match self.finals.get(path) {
            Some(Some(known)) => return Ok(known.clone()),
            Some(None) => {
                return Err(PlanError::IntoItself {
                    path: path.to_path_buf(),
                });
            }
            None => {}
        }
        self.finals.insert(path.to_path_buf(), None);
        let found = match self.is_listed.get(path) {
            Some(&is_dir) => self.follow(path, is_dir)?,
            None => self.carried(path)?,
        };
        self.finals.insert(path.to_path_buf(), Some(found.clone()));
        Ok(found)
    }

    /// Picks the line an entry follows: the one that leaves it alone, else one in its own
    /// folder, else the last one elsewhere.
    fn follow(&mut self, path: &Path, is_dir: bool) -> Result<Option<PathBuf>, PlanError> {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let own_text = line_text(&name, is_dir);
        let is_own = |dirs: &[EditedDir], id: LineId| Some(dirs[id.0].dir.as_path()) == path.parent();
        let mut candidates = self.lines_of.get(path).cloned().unwrap_or_default();
        candidates.reverse();
        candidates.sort_by_key(|&id| {
            let own = is_own(self.dirs, id);
            (!(own && self.line(id).1.text == own_text), !own)
        });
        // The same name typed again where it was deleted leaves the entry as it was.
        if let Some(dir) = self.dirs.iter().position(|edited| Some(edited.dir.as_path()) == path.parent()) {
            candidates.extend(
                self.dirs[dir]
                    .lines
                    .iter()
                    .position(|line| line.source.is_none() && line.text == own_text)
                    .map(|line| (dir, line)),
            );
        }
        for id in candidates {
            if let Some((target, _)) = self.target(id)? {
                self.followed.insert(id);
                return Ok(Some(target));
            }
        }
        Ok(None)
    }
}

/// Computes the operations that turn the listed directories into the edited ones.
///
/// An entry with no line left is deleted. With lines elsewhere it moves to one of them and is
/// copied to the others, and when its own line is still there it is copied to all of them. A
/// line that stands for nothing on disk creates an entry. Sources are where entries are now
/// and targets where they are once everything is done, so the order carries no meaning:
/// [`steps`] finds one that works.
pub fn plan(dirs: &[EditedDir]) -> Result<Vec<Op>, PlanError> {
    let mut planner = Planner::new(dirs);
    let mut moves = Vec::new();
    let mut deletes = Vec::new();
    for edited in dirs {
        for entry in &edited.listed {
            let from = edited.dir.join(&entry.name);
            let is_dir = entry.is_dir;
            let carried = planner.carried(&from)?;
            match (planner.final_path(&from)?, carried) {
                (None, None) => {}
                (None, Some(_)) => deletes.push(Op::Delete { path: from, is_dir }),
                (Some(to), carried) if carried.as_ref() == Some(&to) => {}
                (Some(to), carried) => {
                    if carried.is_some_and(|carried| to.starts_with(carried)) {
                        return Err(PlanError::IntoItself { path: from });
                    }
                    moves.push(Op::Move { from, to, is_dir });
                }
            }
        }
    }

    let mut copies = Vec::new();
    let mut creates = Vec::new();
    let mut taken: HashMap<PathBuf, usize> = HashMap::default();
    for (dir_index, edited) in dirs.iter().enumerate() {
        for (line_index, line) in edited.lines.iter().enumerate() {
            let id = (dir_index, line_index);
            let Some((path, is_dir)) = planner.target(id)? else {
                continue;
            };
            if let Some(other) = taken.insert(path.clone(), dir_index) {
                return Err(if other == dir_index {
                    PlanError::Duplicate { path }
                } else {
                    PlanError::AlreadyExists { path }
                });
            }
            if planner.followed.contains(&id) {
                continue;
            }
            match &line.source {
                Some(source) => {
                    let stays_at = planner.final_path(&source.path)?;
                    if stays_at.as_ref() == Some(&path) {
                        continue;
                    }
                    if stays_at.is_some_and(|stays_at| path.starts_with(stays_at)) {
                        return Err(PlanError::IntoItself {
                            path: source.path.clone(),
                        });
                    }
                    copies.push(Op::Copy {
                        from: source.path.clone(),
                        to: path,
                        is_dir: source.is_dir,
                    });
                }
                None => creates.push(Op::Create { path, is_dir }),
            }
        }
    }

    let mut ops = copies;
    ops.extend(moves);
    ops.extend(deletes);
    ops.extend(creates);
    Ok(ops)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    Create { path: PathBuf, is_dir: bool },
    Rename { from: PathBuf, to: PathBuf },
    Copy { from: PathBuf, to: PathBuf, is_dir: bool },
    Delete { path: PathBuf, is_dir: bool },
}

/// Orders operations so that none can disturb another. Copies read the original contents, then
/// everything that leaves its place does so from the deepest folder up, and only then are the
/// new places filled from the top down. An entry whose new place depends on another operation
/// waits under a temporary name outside every folder that is copied or about to go away.
///
/// `tag` sets the temporary names of one save apart from any other file.
pub fn steps(ops: &[Op], tag: u64) -> Vec<Step> {
    let depth = |path: &Path| path.components().count();
    // Names that differ only in case are one file on the disks Macs come with.
    let overlap = |a: &Path, b: &Path| {
        let lowercase = |path: &Path| PathBuf::from(path.to_string_lossy().to_lowercase());
        let (a, b) = (lowercase(a), lowercase(b));
        a.starts_with(&b) || b.starts_with(&a)
    };
    let leaving = |op: &Op| match op {
        Op::Move { from, .. } => Some(from.clone()),
        Op::Delete { path, .. } => Some(path.clone()),
        Op::Copy { .. } | Op::Create { .. } => None,
    };
    let copied = |op: &Op| match op {
        Op::Copy { from, .. } => Some(from.clone()),
        _ => None,
    };
    let has_to_wait = |index: usize, to: &Path| {
        ops.iter().enumerate().any(|(other, op)| {
            other != index
                && (leaving(op)
                    .into_iter()
                    .chain(op.target().cloned())
                    .any(|path| overlap(&path, to))
                    || copied(op).is_some_and(|folder| to.starts_with(folder)))
        })
    };
    let waiting_place = |index: usize, from: &Path| {
        let name = from.file_name().unwrap_or_default().to_string_lossy();
        let settled = from
            .ancestors()
            .skip(1)
            .find(|dir| {
                !ops.iter()
                    .filter_map(|op| leaving(op).or_else(|| copied(op)))
                    .any(|busy| dir.starts_with(busy))
            })
            .unwrap_or(from);
        settled.join(format!(".oil-{tag:x}-{index}-{name}"))
    };

    let mut result = Vec::new();
    let mut placements = Vec::new();
    let mut departures = Vec::new();
    for (index, op) in ops.iter().enumerate() {
        match op {
            Op::Copy { from, to, is_dir } => {
                let waits = has_to_wait(index, to);
                let first_stop = if waits { waiting_place(index, from) } else { to.clone() };
                result.push(Step::Copy {
                    from: from.clone(),
                    to: first_stop.clone(),
                    is_dir: *is_dir,
                });
                if waits {
                    placements.push((to, Step::Rename { from: first_stop, to: to.clone() }));
                }
            }
            Op::Move { from, to, .. } => {
                let waits = has_to_wait(index, to);
                let first_stop = if waits { waiting_place(index, from) } else { to.clone() };
                departures.push((from, Step::Rename { from: from.clone(), to: first_stop.clone() }));
                if waits {
                    placements.push((to, Step::Rename { from: first_stop, to: to.clone() }));
                }
            }
            Op::Delete { path, is_dir } => departures.push((
                path,
                Step::Delete { path: path.clone(), is_dir: *is_dir },
            )),
            Op::Create { path, is_dir } => placements.push((
                path,
                Step::Create { path: path.clone(), is_dir: *is_dir },
            )),
        }
    }
    departures.sort_by_key(|(path, _)| std::cmp::Reverse(depth(path)));
    placements.sort_by_key(|(path, _)| depth(path));
    result.extend(departures.into_iter().map(|(_, step)| step));
    result.extend(placements.into_iter().map(|(_, step)| step));
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(name: &str, is_dir: bool) -> ListedEntry {
        ListedEntry {
            name: name.into(),
            is_dir,
        }
    }

    /// A line and the index of the listed entry it stands for, if any.
    fn line(text: &str, origin: Option<usize>) -> (String, Option<usize>) {
        (text.into(), origin)
    }

    fn dir(
        path: &str,
        listed: Vec<ListedEntry>,
        lines: Vec<(String, Option<usize>)>,
    ) -> EditedDir {
        let lines = lines
            .into_iter()
            .map(|(text, origin)| EditedLine {
                text,
                source: origin.map(|index| source(path, &listed[index])),
            })
            .collect();
        EditedDir {
            dir: PathBuf::from(path),
            root: Some("/p".into()),
            listed,
            lines,
        }
    }

    fn source(dir: &str, entry: &ListedEntry) -> Source {
        Source {
            path: Path::new(dir).join(&entry.name),
            is_dir: entry.is_dir,
        }
    }

    fn unchanged(path: &str, listed: Vec<ListedEntry>) -> EditedDir {
        let lines = listed
            .iter()
            .enumerate()
            .map(|(index, entry)| {
                let text = if entry.is_dir {
                    format!("{}/", entry.name)
                } else {
                    entry.name.clone()
                };
                line(&text, Some(index))
            })
            .collect();
        dir(path, listed, lines)
    }

    #[test]
    fn unchanged_listing_has_no_ops() {
        let edited = unchanged("/p", vec![entry("src", true), entry("a.rs", false)]);
        assert_eq!(plan(&[edited]), Ok(vec![]));
    }

    #[test]
    fn rename_create_and_delete_in_one_directory() {
        let edited = dir(
            "/p",
            vec![entry("a.rs", false), entry("b.rs", false), entry("src", true)],
            vec![
                line("renamed.rs", Some(0)),
                line("src/", Some(2)),
                line("new.rs", None),
                line("nested/dir/", None),
                line("   ", None),
            ],
        );
        assert_eq!(
            plan(&[edited]),
            Ok(vec![
                Op::Move {
                    from: "/p/a.rs".into(),
                    to: "/p/renamed.rs".into(),
                    is_dir: false
                },
                Op::Delete {
                    path: "/p/b.rs".into(),
                    is_dir: false
                },
                Op::Create {
                    path: "/p/new.rs".into(),
                    is_dir: false
                },
                Op::Create {
                    path: "/p/nested/dir".into(),
                    is_dir: true
                },
            ])
        );
    }

    #[test]
    fn deleting_and_pasting_in_the_same_directory_is_no_change() {
        let edited = dir(
            "/p",
            vec![entry("a.rs", false), entry("b.rs", false)],
            vec![line("b.rs", Some(1)), line("a.rs", None)],
        );
        assert_eq!(plan(&[edited]), Ok(vec![]));
    }

    #[test]
    fn delete_in_one_directory_and_paste_in_another_moves() {
        let from = dir("/p/a", vec![entry("x.rs", false)], vec![]);
        let mut to = dir("/p/b", vec![], vec![line("x.rs", None)]);
        to.lines[0].source = Some(source("/p/a", &from.listed[0]));
        assert_eq!(
            plan(&[from, to]),
            Ok(vec![Op::Move {
                from: "/p/a/x.rs".into(),
                to: "/p/b/x.rs".into(),
                is_dir: false
            }])
        );
    }

    #[test]
    fn yank_in_one_directory_and_paste_in_another_copies() {
        let from = unchanged("/p/a", vec![entry("lib", true)]);
        let mut to = dir("/p/b", vec![], vec![line("lib/", None)]);
        to.lines[0].source = Some(source("/p/a", &from.listed[0]));
        assert_eq!(
            plan(&[from, to]),
            Ok(vec![Op::Copy {
                from: "/p/a/lib".into(),
                to: "/p/b/lib".into(),
                is_dir: true
            }])
        );
    }

    #[test]
    fn file_line_does_not_pair_with_a_directory() {
        let from = dir("/p/a", vec![entry("x", true)], vec![]);
        let to = dir("/p/b", vec![], vec![line("x", None)]);
        assert_eq!(
            plan(&[from, to]),
            Ok(vec![
                Op::Delete {
                    path: "/p/a/x".into(),
                    is_dir: true
                },
                Op::Create {
                    path: "/p/b/x".into(),
                    is_dir: false
                },
            ])
        );
    }

    #[test]
    fn rejects_duplicates_existing_targets_and_escaping_names() {
        let duplicate = dir(
            "/p",
            vec![entry("a", false)],
            vec![line("a", Some(0)), line("a", None)],
        );
        assert_eq!(
            plan(&[duplicate]),
            Err(PlanError::Duplicate {
                path: "/p/a".into()
            })
        );

        let onto_existing = dir(
            "/p",
            vec![entry("a", false), entry("b", false)],
            vec![line("b", Some(0)), line("b", Some(1))],
        );
        assert!(plan(&[onto_existing]).is_err());

        let rename_onto_kept = dir(
            "/p",
            vec![entry("a", false), entry("b", false)],
            vec![line("b", Some(0))],
        );
        // `b` was deleted from the buffer, so renaming `a` onto it is allowed. `a` steps aside
        // until `b` is gone.
        assert_eq!(
            steps(&plan(&[rename_onto_kept]).unwrap(), 1),
            vec![
                Step::Rename {
                    from: "/p/a".into(),
                    to: "/p/.oil-1-0-a".into()
                },
                Step::Delete {
                    path: "/p/b".into(),
                    is_dir: false
                },
                Step::Rename {
                    from: "/p/.oil-1-0-a".into(),
                    to: "/p/b".into()
                },
            ]
        );

        for name in ["../x", "/etc/passwd", "a/./b", ".", "a\0b"] {
            let escaping = dir("/p", vec![], vec![line(name, None)]);
            assert!(
                matches!(plan(&[escaping]), Err(PlanError::InvalidName { .. })),
                "{name}"
            );
        }
    }

    #[test]
    fn swapping_two_names_goes_through_a_temporary_name() {
        let edited = dir(
            "/p",
            vec![entry("a", false), entry("b", false)],
            vec![line("b", Some(0)), line("a", Some(1))],
        );
        let ops = plan(&[edited]).unwrap();
        assert_eq!(
            steps(&ops, 1),
            vec![
                Step::Rename {
                    from: "/p/a".into(),
                    to: "/p/.oil-1-0-a".into()
                },
                Step::Rename {
                    from: "/p/b".into(),
                    to: "/p/.oil-1-1-b".into()
                },
                Step::Rename {
                    from: "/p/.oil-1-0-a".into(),
                    to: "/p/b".into()
                },
                Step::Rename {
                    from: "/p/.oil-1-1-b".into(),
                    to: "/p/a".into()
                },
            ]
        );
    }

    #[test]
    fn only_destructive_or_relocating_ops_need_confirmation() {
        let rename = Op::Move {
            from: "/p/a".into(),
            to: "/p/b".into(),
            is_dir: false,
        };
        let relocate = Op::Move {
            from: "/p/a".into(),
            to: "/q/a".into(),
            is_dir: false,
        };
        assert!(!rename.needs_confirmation());
        assert!(relocate.needs_confirmation());
        assert!(
            Op::Delete {
                path: "/p/a".into(),
                is_dir: false
            }
            .needs_confirmation()
        );
        assert!(
            !Op::Create {
                path: "/p/a".into(),
                is_dir: false
            }
            .needs_confirmation()
        );
    }

    #[test]
    fn a_pasted_line_keeps_its_source_after_a_rename() {
        let from = dir("/p/a", vec![entry("x.rs", false)], vec![]);
        let mut to = dir("/p/b", vec![], vec![line("y.rs", None), line("z.rs", None)]);
        for line in &mut to.lines {
            line.source = Some(source("/p/a", &entry("x.rs", false)));
        }
        assert_eq!(
            plan(&[from, to]),
            Ok(vec![
                Op::Copy {
                    from: "/p/a/x.rs".into(),
                    to: "/p/b/y.rs".into(),
                    is_dir: false
                },
                Op::Move {
                    from: "/p/a/x.rs".into(),
                    to: "/p/b/z.rs".into(),
                    is_dir: false
                },
            ])
        );
    }

    #[test]
    fn an_entry_can_climb_only_within_the_project() {
        let climb = |text| {
            plan(&[dir("/p/a", vec![entry("x", false)], vec![line(text, Some(0))])])
        };
        assert_eq!(
            climb("../b/x"),
            Ok(vec![Op::Move {
                from: "/p/a/x".into(),
                to: "/p/b/x".into(),
                is_dir: false
            }])
        );
        for text in ["../../x", "..", "b/../../x", "../../p/x"] {
            assert!(
                matches!(climb(text), Err(PlanError::InvalidName { .. })),
                "{text}"
            );
        }
        let mut outside_a_project = dir("/p/a", vec![entry("x", false)], vec![line("../x", Some(0))]);
        outside_a_project.root = None;
        assert!(plan(&[outside_a_project]).is_err());
    }

    #[test]
    fn a_directory_cannot_move_into_itself() {
        let edited = dir("/p", vec![entry("a", true)], vec![line("a/b/", Some(0))]);
        assert_eq!(
            plan(&[edited]),
            Err(PlanError::IntoItself { path: "/p/a".into() })
        );
    }

    #[test]
    fn entries_inside_a_moving_directory_are_handled_before_it() {
        let parent = dir("/p", vec![entry("a", true)], vec![line("b/", Some(0))]);
        let child = dir(
            "/p/a",
            vec![entry("gone", false), entry("x", false)],
            vec![line("y", Some(1))],
        );
        let ops = plan(&[parent, child]).unwrap();
        assert_eq!(
            ops,
            vec![
                Op::Move { from: "/p/a".into(), to: "/p/b".into(), is_dir: true },
                Op::Move { from: "/p/a/x".into(), to: "/p/b/y".into(), is_dir: false },
                Op::Delete { path: "/p/a/gone".into(), is_dir: false },
            ]
        );
        assert_eq!(
            steps(&ops, 1),
            vec![
                Step::Rename { from: "/p/a/x".into(), to: "/p/.oil-1-1-x".into() },
                Step::Delete { path: "/p/a/gone".into(), is_dir: false },
                Step::Rename { from: "/p/a".into(), to: "/p/.oil-1-0-a".into() },
                Step::Rename { from: "/p/.oil-1-0-a".into(), to: "/p/b".into() },
                Step::Rename { from: "/p/.oil-1-1-x".into(), to: "/p/b/y".into() },
            ]
        );
    }
}

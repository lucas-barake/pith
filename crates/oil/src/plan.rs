use std::collections::{HashMap, HashSet};
use std::fmt;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ListedEntry {
    pub name: String,
    pub is_dir: bool,
}

/// A line of an edited directory buffer. `origin` is the index of the listed entry the
/// line still belongs to, or `None` when the line was typed or pasted in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EditedLine {
    pub text: String,
    pub origin: Option<usize>,
}

#[derive(Clone, Debug)]
pub struct EditedDir {
    pub dir: PathBuf,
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
}

impl fmt::Display for Op {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let show = |path: &Path, is_dir: bool| {
            let mut text = path.display().to_string();
            if is_dir {
                text.push('/');
            }
            text
        };
        match self {
            Op::Create { path, is_dir } => write!(f, "CREATE {}", show(path, *is_dir)),
            Op::Move { from, to, is_dir } => {
                write!(f, "MOVE {} -> {}", show(from, *is_dir), show(to, *is_dir))
            }
            Op::Copy { from, to, is_dir } => {
                write!(f, "COPY {} -> {}", show(from, *is_dir), show(to, *is_dir))
            }
            Op::Delete { path, is_dir } => write!(f, "DELETE {}", show(path, *is_dir)),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PlanError {
    InvalidName { dir: PathBuf, name: String },
    Duplicate { path: PathBuf },
    AlreadyExists { path: PathBuf },
}

impl fmt::Display for PlanError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PlanError::InvalidName { dir, name } => {
                write!(f, "invalid name {name:?} in {}", dir.display())
            }
            PlanError::Duplicate { path } => {
                write!(f, "{} appears more than once", path.display())
            }
            PlanError::AlreadyExists { path } => write!(f, "{} already exists", path.display()),
        }
    }
}

impl std::error::Error for PlanError {}

/// Parses a buffer line into a relative path and whether it names a directory.
/// Blank lines yield `None`; a trailing slash marks a directory. Absolute paths, empty
/// parts and `.`/`..` parts are rejected so an edit can never reach outside its directory.
fn parse_line(dir: &Path, text: &str) -> Result<Option<(PathBuf, bool)>, PlanError> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let is_dir = trimmed.ends_with('/');
    let name = trimmed.trim_end_matches('/');
    let invalid = || PlanError::InvalidName {
        dir: dir.to_path_buf(),
        name: trimmed.to_string(),
    };
    if name.is_empty() || name.contains('\0') {
        return Err(invalid());
    }
    // Checked on the raw text because `Path::components` silently drops inner `.` parts.
    if name
        .split('/')
        .any(|part| part.is_empty() || part == "." || part == "..")
    {
        return Err(invalid());
    }
    let relative = PathBuf::from(name);
    Ok(Some((relative, is_dir)))
}

/// Computes the filesystem operations that turn the listed directories into the edited ones.
///
/// Within one directory, an edited line that still belongs to a listed entry renames it,
/// a new line creates an entry, and a listed entry with no line left is deleted. Across
/// directories, deleting an entry and adding a line with the same name elsewhere moves it,
/// and adding a line named like an entry that is kept elsewhere copies it.
///
/// The result is ordered so it can be applied front to back: copies, deletes that free a
/// move target, moves, the remaining deletes, then creates.
pub fn plan(dirs: &[EditedDir]) -> Result<Vec<Op>, PlanError> {
    let mut creates = Vec::new();
    let mut moves = Vec::new();
    let mut deletes = Vec::new();
    let mut kept_paths: HashMap<String, Vec<(PathBuf, bool)>> = HashMap::default();

    for edited in dirs {
        let mut kept = vec![false; edited.listed.len()];
        let mut targets = HashSet::<PathBuf>::default();
        for line in &edited.lines {
            let Some((relative, is_dir_hint)) = parse_line(&edited.dir, &line.text)? else {
                continue;
            };
            let path = edited.dir.join(&relative);
            if !targets.insert(path.clone()) {
                return Err(PlanError::Duplicate { path });
            }
            match line.origin {
                Some(index) if index < kept.len() && !kept[index] => {
                    kept[index] = true;
                    let entry = &edited.listed[index];
                    if relative != Path::new(&entry.name) {
                        moves.push(Op::Move {
                            from: edited.dir.join(&entry.name),
                            to: path,
                            is_dir: entry.is_dir,
                        });
                    } else {
                        kept_paths
                            .entry(entry.name.clone())
                            .or_default()
                            .push((path, entry.is_dir));
                    }
                }
                _ => creates.push(Op::Create {
                    path,
                    is_dir: is_dir_hint,
                }),
            }
        }
        for (entry, kept) in edited.listed.iter().zip(kept) {
            if !kept {
                deletes.push(Op::Delete {
                    path: edited.dir.join(&entry.name),
                    is_dir: entry.is_dir,
                });
            }
        }
    }

    // A deleted entry re-added under the same name in another directory is a move, and
    // re-added in its own directory (a `dd` followed by `p`) is no change at all.
    let mut remaining_creates = Vec::new();
    for create in creates {
        let Op::Create { path, is_dir } = &create else {
            unreachable!()
        };
        let file_name = path.file_name();
        let paired = deletes.iter().position(|delete| {
            matches!(delete, Op::Delete { path: deleted, is_dir: deleted_is_dir }
                if deleted_is_dir == is_dir && deleted.file_name() == file_name)
        });
        if let Some(index) = paired {
            let Op::Delete { path: from, .. } = deletes.remove(index) else {
                unreachable!()
            };
            if &from != path {
                moves.push(Op::Move {
                    from,
                    to: path.clone(),
                    is_dir: *is_dir,
                });
            }
            continue;
        }
        remaining_creates.push(create);
    }

    let mut copies = Vec::new();
    let mut creates = Vec::new();
    for create in remaining_creates {
        let Op::Create { path, is_dir } = &create else {
            unreachable!()
        };
        let source = path
            .file_name()
            .and_then(|name| kept_paths.get(name.to_str()?))
            .and_then(|candidates| {
                candidates.iter().find(|(source, source_is_dir)| {
                    source_is_dir == is_dir && source.parent() != path.parent()
                })
            });
        match source {
            Some((from, _)) => copies.push(Op::Copy {
                from: from.clone(),
                to: path.clone(),
                is_dir: *is_dir,
            }),
            None => creates.push(create),
        }
    }

    check_targets_are_free(dirs, &moves, &copies, &creates, &deletes)?;

    let move_targets: HashSet<&PathBuf> = moves
        .iter()
        .filter_map(|op| match op {
            Op::Move { to, .. } => Some(to),
            _ => None,
        })
        .collect();
    let (freeing_deletes, other_deletes): (Vec<Op>, Vec<Op>) =
        deletes.into_iter().partition(|op| match op {
            Op::Delete { path, .. } => move_targets.contains(path),
            _ => false,
        });

    let mut ops = copies;
    ops.extend(freeing_deletes);
    ops.extend(moves);
    ops.extend(other_deletes);
    ops.extend(creates);
    Ok(ops)
}

/// Rejects operations that would land on a listed entry that stays where it is.
fn check_targets_are_free(
    dirs: &[EditedDir],
    moves: &[Op],
    copies: &[Op],
    creates: &[Op],
    deletes: &[Op],
) -> Result<(), PlanError> {
    let mut occupied: HashSet<PathBuf> = dirs
        .iter()
        .flat_map(|edited| {
            edited
                .listed
                .iter()
                .map(|entry| edited.dir.join(&entry.name))
        })
        .collect();
    for op in deletes.iter().chain(moves) {
        match op {
            Op::Delete { path, .. } => {
                occupied.remove(path);
            }
            Op::Move { from, .. } => {
                occupied.remove(from);
            }
            _ => {}
        }
    }
    let mut seen = HashSet::<PathBuf>::default();
    for op in moves.iter().chain(copies).chain(creates) {
        let target = match op {
            Op::Move { to, .. } | Op::Copy { to, .. } => to,
            Op::Create { path, .. } => path,
            Op::Delete { .. } => continue,
        };
        if occupied.contains(target) {
            return Err(PlanError::AlreadyExists {
                path: target.clone(),
            });
        }
        if !seen.insert(target.clone()) {
            return Err(PlanError::Duplicate {
                path: target.clone(),
            });
        }
    }
    Ok(())
}

/// One filesystem step. Moves that form a chain or cycle (renaming `a` to `b` while `b`
/// becomes `c`, or swapping two names) go through a temporary name first.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    Create { path: PathBuf, is_dir: bool },
    Rename { from: PathBuf, to: PathBuf },
    Copy { from: PathBuf, to: PathBuf, is_dir: bool },
    Delete { path: PathBuf, is_dir: bool },
}

pub fn steps(ops: &[Op]) -> Vec<Step> {
    let sources: HashSet<&PathBuf> = ops
        .iter()
        .filter_map(|op| match op {
            Op::Move { from, .. } => Some(from),
            _ => None,
        })
        .collect();
    let mut result = Vec::new();
    let mut deferred = Vec::new();
    for (index, op) in ops.iter().enumerate() {
        match op {
            Op::Create { path, is_dir } => result.push(Step::Create {
                path: path.clone(),
                is_dir: *is_dir,
            }),
            Op::Copy { from, to, is_dir } => result.push(Step::Copy {
                from: from.clone(),
                to: to.clone(),
                is_dir: *is_dir,
            }),
            Op::Delete { path, is_dir } => result.push(Step::Delete {
                path: path.clone(),
                is_dir: *is_dir,
            }),
            Op::Move { from, to, .. } if sources.contains(to) => {
                let file_name = from
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let temporary = from.with_file_name(format!(".oil-move-{index}-{file_name}"));
                result.push(Step::Rename {
                    from: from.clone(),
                    to: temporary.clone(),
                });
                deferred.push(Step::Rename {
                    from: temporary,
                    to: to.clone(),
                });
            }
            Op::Move { from, to, .. } => result.push(Step::Rename {
                from: from.clone(),
                to: to.clone(),
            }),
        }
    }
    // Temporary renames finish before the first delete or create that follows the moves,
    // so later steps see every moved entry at its final path.
    let first_after_moves = result
        .iter()
        .rposition(|step| matches!(step, Step::Rename { .. }))
        .map_or(result.len(), |index| index + 1);
    result.splice(first_after_moves..first_after_moves, deferred);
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

    fn line(text: &str, origin: Option<usize>) -> EditedLine {
        EditedLine {
            text: text.into(),
            origin,
        }
    }

    fn dir(path: &str, listed: Vec<ListedEntry>, lines: Vec<EditedLine>) -> EditedDir {
        EditedDir {
            dir: PathBuf::from(path),
            listed,
            lines,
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
        let to = dir("/p/b", vec![], vec![line("x.rs", None)]);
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
        let to = dir("/p/b", vec![], vec![line("lib/", None)]);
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
        // `b` was deleted from the buffer, so renaming `a` onto it is allowed and the
        // delete runs first.
        assert_eq!(
            plan(&[rename_onto_kept]),
            Ok(vec![
                Op::Delete {
                    path: "/p/b".into(),
                    is_dir: false
                },
                Op::Move {
                    from: "/p/a".into(),
                    to: "/p/b".into(),
                    is_dir: false
                },
            ])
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
            steps(&ops),
            vec![
                Step::Rename {
                    from: "/p/a".into(),
                    to: "/p/.oil-move-0-a".into()
                },
                Step::Rename {
                    from: "/p/b".into(),
                    to: "/p/.oil-move-1-b".into()
                },
                Step::Rename {
                    from: "/p/.oil-move-0-a".into(),
                    to: "/p/b".into()
                },
                Step::Rename {
                    from: "/p/.oil-move-1-b".into(),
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
}

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context as _, Result, bail};
use fs::{CopyOptions, CreateOptions, Fs, RemoveOptions, RenameOptions, TrashId};
use gpui::{AsyncWindowContext, Entity};
use project::Project;

use crate::plan::Step;

/// A save that did not go through.
pub(crate) struct Failure {
    error: anyhow::Error,
    /// What could not be put back the way it was.
    left_over: Vec<String>,
}

impl Failure {
    pub(crate) fn is_undone(&self) -> bool {
        self.left_over.is_empty()
    }
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:#}. ", self.error)?;
        if self.is_undone() {
            write!(f, "Nothing was changed.")
        } else {
            write!(
                f,
                "Not everything could be put back: {}.",
                self.left_over.join(", ")
            )
        }
    }
}

/// Something a save did, with what it takes to undo it.
enum Done {
    Created { path: PathBuf, is_dir: bool },
    Copied { path: PathBuf, is_dir: bool },
    Renamed { from: PathBuf, to: PathBuf },
    Trashed { path: PathBuf, id: TrashId },
}

struct Save<'a> {
    fs: Arc<dyn Fs>,
    project: Entity<Project>,
    cx: &'a mut AsyncWindowContext,
    done: Vec<Done>,
}

/// Runs all steps, or none: when one fails, the ones before it are undone.
pub(crate) async fn run(
    steps: &[Step],
    fs: Arc<dyn Fs>,
    project: Entity<Project>,
    cx: &mut AsyncWindowContext,
) -> Result<(), Failure> {
    let mut save = Save {
        fs,
        project,
        cx,
        done: Vec::new(),
    };
    for step in steps {
        if let Err(error) = save.run(step).await {
            let left_over = save.undo().await;
            return Err(Failure { error, left_over });
        }
    }
    Ok(())
}

impl Save<'_> {
    async fn run(&mut self, step: &Step) -> Result<()> {
        match step {
            Step::Create { path, is_dir } => {
                self.make_room(path, None).await?;
                if *is_dir {
                    self.fs.create_dir(path).await
                } else {
                    self.fs.create_file(path, CreateOptions::default()).await
                }
                .with_context(|| format!("Could not create {}", path.display()))?;
                self.done.push(Done::Created {
                    path: path.clone(),
                    is_dir: *is_dir,
                });
                Ok(())
            }
            Step::Copy { from, to, is_dir } => {
                self.make_room(to, None).await?;
                // A copy that fails halfway has to be cleaned up as well.
                self.done.push(Done::Copied {
                    path: to.clone(),
                    is_dir: *is_dir,
                });
                if *is_dir {
                    fs::copy_recursive(self.fs.as_ref(), from, to, CopyOptions::default()).await
                } else {
                    self.fs.copy_file(from, to, CopyOptions::default()).await
                }
                .with_context(|| format!("Could not copy {}", from.display()))
            }
            Step::Rename { from, to } => {
                self.make_room(to, Some(from)).await?;
                self.rename(from, to)
                    .await
                    .with_context(|| format!("Could not move {}", from.display()))?;
                self.done.push(Done::Renamed {
                    from: from.clone(),
                    to: to.clone(),
                });
                Ok(())
            }
            Step::Delete { path, is_dir } => {
                let options = RemoveOptions {
                    recursive: *is_dir,
                    ignore_if_not_exists: false,
                };
                let id =
                    self.fs.trash(path, options).await.with_context(|| {
                        format!("Could not move {} to the Trash", path.display())
                    })?;
                self.done.push(Done::Trashed {
                    path: path.clone(),
                    id,
                });
                Ok(())
            }
        }
    }

    /// Checks that `path` is free and adds the folders above it. An entry may take a name that
    /// is its own already, which is how a change of case looks on most Mac disks.
    async fn make_room(&mut self, path: &Path, own: Option<&Path>) -> Result<()> {
        if let Some(existing) = self.fs.metadata(path).await? {
            let own = match own {
                Some(own) => self.fs.metadata(own).await?,
                None => None,
            };
            if own.is_none_or(|own| own.inode != existing.inode) {
                bail!("{} already exists", path.display());
            }
        }
        let mut missing = Vec::new();
        for folder in path.ancestors().skip(1) {
            if let Some(existing) = self.fs.metadata(folder).await? {
                if !existing.is_dir {
                    bail!("{} is not a folder", folder.display());
                }
                break;
            }
            missing.push(folder.to_path_buf());
        }
        for folder in missing.into_iter().rev() {
            self.fs
                .create_dir(&folder)
                .await
                .with_context(|| format!("Could not create {}", folder.display()))?;
            self.done.push(Done::Created {
                path: folder,
                is_dir: true,
            });
        }
        Ok(())
    }

    async fn rename(&mut self, from: &Path, to: &Path) -> Result<()> {
        // Renaming through the project keeps open buffers attached to the file.
        let project_rename = self.project.update(self.cx, |project, cx| {
            let source = project.find_project_path(from, cx)?;
            let target = project.find_project_path(to, cx)?;
            if source.worktree_id != target.worktree_id {
                return None;
            }
            let entry = project.entry_for_path(&source, cx)?.id;
            Some(project.rename_entry(entry, target, cx))
        });
        match project_rename {
            Some(task) => task.await.map(|_| ()),
            None => self.fs.rename(from, to, RenameOptions::default()).await,
        }
    }

    async fn remove(&self, path: &Path, is_dir: bool, recursive: bool) -> Result<()> {
        let options = RemoveOptions {
            recursive,
            ignore_if_not_exists: true,
        };
        if is_dir {
            self.fs.remove_dir(path, options).await
        } else {
            self.fs.remove_file(path, options).await
        }
    }

    /// Takes back what was done, last things first, and names what could not be.
    async fn undo(&mut self) -> Vec<String> {
        let mut left_over = Vec::new();
        while let Some(done) = self.done.pop() {
            match done {
                Done::Created { path, is_dir } => {
                    if self.remove(&path, is_dir, false).await.is_err() {
                        left_over.push(format!("{} was added", path.display()));
                    }
                }
                Done::Copied { path, is_dir } => {
                    if self.remove(&path, is_dir, true).await.is_err() {
                        left_over.push(format!("{} was added", path.display()));
                    }
                }
                Done::Renamed { from, to } => {
                    if self.rename(&to, &from).await.is_err() {
                        left_over.push(format!("{} is now {}", from.display(), to.display()));
                    }
                }
                Done::Trashed { path, id } => {
                    if self.fs.restore(id).await.is_err() {
                        left_over.push(format!("{} is in the Trash", path.display()));
                    }
                }
            }
        }
        left_over
    }
}

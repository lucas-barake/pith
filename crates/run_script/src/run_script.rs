//! Runs the open TypeScript file with Node and shows what it prints and throws next to the lines
//! that did it.

use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
    process::Stdio,
    sync::Arc,
    time::Duration,
};

use anyhow::{Context as _, Result};
use base64::{Engine as _, prelude::BASE64_STANDARD};
use collections::{BTreeMap, HashMap};
use editor::{Addon, Editor, LineResult, MultiBufferSnapshot};
use futures::{
    AsyncBufReadExt as _, AsyncReadExt as _, StreamExt as _, channel::mpsc, io::BufReader,
};
use gpui::{
    AnyElement, App, AppContext as _, AsyncApp, Context, Entity, Task, WeakEntity, Window, actions,
};
use language::{File as _, Point};
use multi_buffer::MultiBufferRow;
use project::Project;
use serde::Deserialize;
use ui::{Tooltip, prelude::*};
use util::{ResultExt as _, process::Child, truncate_and_trailoff};
use workspace::{SaveIntent, Workspace};

actions!(
    run_script,
    [
        /// Runs the open TypeScript file and shows what it prints next to its lines.
        Run,
        /// Stops the TypeScript file that is running.
        Stop,
    ]
);

const REPORT: &str = include_str!("report.mjs");
/// How many of a line's most recent results are kept, for lines in loops.
const RESULTS_PER_LINE: usize = 50;
const MAX_LINE_CHARS: usize = 400;
const MAX_DETAILS_CHARS: usize = 4000;
const UPDATE_INTERVAL: Duration = Duration::from_millis(30);

pub fn init(cx: &mut App) {
    cx.observe_new(|workspace: &mut Workspace, _, _| {
        workspace.register_action(|workspace, _: &Run, window, cx| run(workspace, window, cx));
        workspace.register_action(|workspace, _: &Stop, _, cx| {
            if let Some(editor) = workspace.active_item_as::<Editor>(cx) {
                editor.update(cx, |editor, cx| {
                    editor.unregister_addon::<RunningScript>();
                    cx.notify();
                });
                cx.notify();
            }
        });
    })
    .detach();
}

/// The button that runs or stops the active file, for files that can run.
pub fn render_button(workspace: &Workspace, cx: &App) -> Option<AnyElement> {
    let editor = workspace.active_item_as::<Editor>(cx)?;
    script_path(&editor, workspace.project(), cx)?;
    let is_running = editor.read(cx).addon::<RunningScript>().is_some();
    let (label, icon, color) = if is_running {
        ("Stop", IconName::Stop, Color::Error)
    } else {
        ("Run", IconName::PlayFilled, Color::Success)
    };
    Some(
        Button::new("run-script", label)
            .label_size(LabelSize::Small)
            .start_icon(Icon::new(icon).size(IconSize::XSmall).color(color))
            .tooltip(move |_, cx| {
                if is_running {
                    Tooltip::for_action("Stop This File", &Stop, cx)
                } else {
                    Tooltip::for_action("Run This File", &Run, cx)
                }
            })
            .on_click(move |_, window, cx| {
                if is_running {
                    window.dispatch_action(Box::new(Stop), cx)
                } else {
                    window.dispatch_action(Box::new(Run), cx)
                }
            })
            .into_any_element(),
    )
}

/// Held by the editor while its file runs. Dropping it stops the file.
struct RunningScript {
    _task: Task<()>,
}

impl Addon for RunningScript {
    fn to_any(&self) -> &dyn std::any::Any {
        self
    }
}

struct KillOnDrop(Child);

impl Drop for KillOnDrop {
    fn drop(&mut self) {
        self.0.kill().log_err();
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Level {
    Note,
    Log,
    Warning,
    Error,
}

#[derive(Deserialize)]
struct Report {
    level: Level,
    /// Counted from 1. Missing when the output has no line in the script, such as output from a
    /// callback that only a library called.
    line: Option<u32>,
    text: String,
    details: String,
}

impl Report {
    fn whole_file(level: Level, text: String) -> Self {
        Self {
            level,
            line: None,
            details: text.clone(),
            text,
        }
    }
}

fn script_path(editor: &Entity<Editor>, project: &Entity<Project>, cx: &App) -> Option<PathBuf> {
    if !project.read(cx).is_local() {
        return None;
    }
    let buffer = editor.read(cx).buffer().read(cx).as_singleton()?;
    let path = project::File::from_dyn(buffer.read(cx).file())?
        .as_local()?
        .abs_path(cx);
    let name = path.file_name()?.to_str()?;
    (name.ends_with(".ts") && !name.ends_with(".d.ts")).then_some(path)
}

fn run(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    let Some(editor) = workspace.active_item_as::<Editor>(cx) else {
        return;
    };
    let project = workspace.project().clone();
    let Some(script) = script_path(&editor, &project, cx) else {
        return;
    };
    let save = if editor.read(cx).buffer().read(cx).is_dirty(cx) {
        workspace.save_active_item(SaveIntent::Save, window, cx)
    } else {
        Task::ready(Ok(()))
    };
    let workspace = cx.weak_entity();
    let task = cx.spawn({
        let editor = editor.downgrade();
        async move |_, cx| {
            let result = async {
                save.await?;
                run_and_show(&script, &project, &editor, cx).await
            }
            .await;
            if let Err(error) = result {
                editor
                    .update(cx, |editor, cx| {
                        let snapshot = editor.buffer().read(cx).snapshot(cx);
                        let mut output = Output::new(snapshot);
                        output.add(Report::whole_file(Level::Error, format!("{error:#}")));
                        editor.set_line_results(output.line_results(), cx);
                    })
                    .ok();
            }
            editor
                .update(cx, |editor, cx| {
                    editor.unregister_addon::<RunningScript>();
                    cx.notify();
                })
                .ok();
            workspace.update(cx, |_, cx| cx.notify()).ok();
        }
    });
    editor.update(cx, |editor, cx| {
        editor.clear_line_results(cx);
        editor.register_addon(RunningScript { _task: task });
    });
    cx.notify();
}

async fn run_and_show(
    script: &Path,
    project: &Entity<Project>,
    editor: &WeakEntity<Editor>,
    cx: &mut AsyncApp,
) -> Result<()> {
    let (snapshot, is_dirty) = editor.update(cx, |editor, cx| {
        editor.clear_line_results(cx);
        let buffer = editor.buffer().read(cx);
        (buffer.snapshot(cx), buffer.is_dirty(cx))
    })?;
    // The user was asked how to save the file, and cancelled.
    if is_dirty {
        return Ok(());
    }

    let folder: Arc<Path> = project
        .read_with(cx, |project, cx| {
            let (worktree, _) = project.find_worktree(script, cx)?;
            let root = worktree.read(cx).root_dir()?;
            Some(root)
        })
        .or_else(|| script.parent().map(Arc::from))
        .context("the file is not in a folder")?;
    let environment = project
        .update(cx, |project, cx| {
            project.environment().update(cx, |environment, cx| {
                environment.directory_environment(folder.clone(), cx)
            })
        })
        .await
        .unwrap_or_else(|| std::env::vars().collect());

    let (reports_tx, mut reports) = mpsc::unbounded();
    let process = cx.background_spawn({
        let script = script.to_path_buf();
        async move { run_node(&script, &folder, environment, reports_tx).await }
    });

    let mut output = Output::new(snapshot);
    while let Some(report) = reports.next().await {
        output.add(report);
        while let Ok(report) = reports.try_recv() {
            output.add(report);
        }
        editor.update(cx, |editor, cx| {
            editor.set_line_results(output.line_results(), cx)
        })?;
        cx.background_executor().timer(UPDATE_INTERVAL).await;
    }
    process.await
}

/// Runs the script to its end and sends what it reports.
async fn run_node(
    script: &Path,
    folder: &Path,
    environment: HashMap<String, String>,
    reports: mpsc::UnboundedSender<Report>,
) -> Result<()> {
    let node = which::which_in("node", environment.get("PATH"), folder)
        .context("Node.js was not found. Install it to run TypeScript files")?;
    // Node reports the real path of the script in its stack traces.
    let script = script.canonicalize()?;
    let marker = uuid::Uuid::new_v4().to_string();

    let mut command = util::command::new_std_command(node);
    command
        .arg("--import")
        .arg(format!(
            "data:text/javascript;base64,{}",
            BASE64_STANDARD.encode(REPORT)
        ))
        .arg(&script)
        .current_dir(folder)
        .env_clear()
        .envs(environment)
        .env("PITH_SCRIPT", &script)
        .env("PITH_SCRIPT_MARKER", &marker);
    let mut child = KillOnDrop(Child::spawn(
        command,
        Stdio::null(),
        Stdio::piped(),
        Stdio::piped(),
    )?);
    let stdout = child.0.stdout.take().context("no output from Node.js")?;
    let mut stderr = child.0.stderr.take().context("no errors from Node.js")?;

    let mut has_reports = false;
    let read_reports = async {
        let mut lines = BufReader::new(stdout);
        let mut line = Vec::new();
        while lines.read_until(b'\n', &mut line).await? > 0 {
            let text = String::from_utf8_lossy(&line);
            let report = match text.strip_prefix(&marker) {
                Some(report) => Some(serde_json::from_str(report)?),
                None if text.trim().is_empty() => None,
                None => Some(Report::whole_file(Level::Log, text.into_owned())),
            };
            line.clear();
            if let Some(report) = report {
                has_reports = true;
                reports.unbounded_send(report).ok();
            }
        }
        anyhow::Ok(())
    };
    let mut errors = Vec::new();
    let (read, read_errors) = futures::join!(read_reports, stderr.read_to_end(&mut errors));
    read?;
    read_errors?;

    let status = child.0.status().await?;
    if !has_reports {
        reports
            .unbounded_send(if status.success() {
                Report::whole_file(Level::Note, "Finished without printing anything".into())
            } else {
                let errors = String::from_utf8_lossy(&errors);
                let mut report =
                    Report::whole_file(Level::Error, format!("Node.js stopped with {status}"));
                if !errors.trim().is_empty() {
                    report.details = errors.into_owned();
                }
                report
            })
            .ok();
    }
    Ok(())
}

/// What a run printed so far, by line.
struct Output {
    /// The file as it was when it started, so that results stay on their lines while it is edited.
    snapshot: MultiBufferSnapshot,
    last_row: u32,
    lines: BTreeMap<u32, LineOutput>,
}

#[derive(Default)]
struct LineOutput {
    recent: VecDeque<Report>,
    count: usize,
}

impl Output {
    fn new(snapshot: MultiBufferSnapshot) -> Self {
        let last_row = (0..=snapshot.max_row().0)
            .rev()
            .find(|row| !snapshot.is_line_blank(MultiBufferRow(*row)))
            .unwrap_or(0);
        Self {
            snapshot,
            last_row,
            lines: BTreeMap::default(),
        }
    }

    fn add(&mut self, report: Report) {
        let row = report
            .line
            .map_or(self.last_row, |line| line.saturating_sub(1))
            .min(self.snapshot.max_row().0);
        let line = self.lines.entry(row).or_default();
        line.count += 1;
        line.recent.push_back(report);
        if line.recent.len() > RESULTS_PER_LINE {
            line.recent.pop_front();
        }
    }

    fn line_results(&self) -> Vec<(editor::Anchor, LineResult)> {
        self.lines
            .iter()
            .map(|(row, line)| {
                let anchor = self.snapshot.anchor_after(Point::new(*row, 0));
                (anchor, line.result())
            })
            .collect()
    }
}

impl LineOutput {
    fn result(&self) -> LineResult {
        let texts: Vec<String> = self
            .recent
            .iter()
            .map(|report| report.text.split_whitespace().collect::<Vec<_>>().join(" "))
            .collect();
        let mut text = texts.join(" · ");
        if self.count > self.recent.len() {
            text = format!("({} times) … {text}", self.count);
        }
        let details: Vec<&str> = self
            .recent
            .iter()
            .map(|report| report.details.trim_end())
            .collect();
        let level = self.recent.iter().map(|report| report.level).max();
        LineResult {
            text: truncate_and_trailoff(&text, MAX_LINE_CHARS).into(),
            details: truncate_and_trailoff(&details.join("\n"), MAX_DETAILS_CHARS).into(),
            color: match level {
                Some(Level::Error) => Color::Error,
                Some(Level::Warning) => Color::Warning,
                Some(Level::Log) => Color::Accent,
                Some(Level::Note) | None => Color::Muted,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fs::RealFs;
    use gpui::{Focusable as _, TestAppContext, VisualTestContext};
    use workspace::{AppState, MultiWorkspace, OpenOptions};

    /// Runs the first of `files` with the real Node.js and returns each result as `line: text`.
    async fn results_of(files: &[(&str, &str)], cx: &mut TestAppContext) -> Vec<String> {
        let (_folder, editor, cx) = start(files, cx).await;
        finished(&editor, cx).await;
        shown(&editor, cx)
    }

    async fn start<'a>(
        files: &[(&str, &str)],
        cx: &'a mut TestAppContext,
    ) -> (tempfile::TempDir, Entity<Editor>, &'a mut VisualTestContext) {
        cx.executor().allow_parking();
        let temp = tempfile::tempdir().unwrap();
        let folder = temp.path().canonicalize().unwrap();
        for (name, text) in files {
            std::fs::write(folder.join(name), text).unwrap();
        }
        let app_state = cx.update(|cx| {
            let app_state = AppState::test(cx);
            editor::init(cx);
            workspace::init(app_state.clone(), cx);
            init(cx);
            app_state
        });
        let project = cx.update(|cx| {
            Project::local(
                app_state.client.clone(),
                app_state.managed_resources.clone(),
                app_state.user_store.clone(),
                app_state.languages.clone(),
                RealFs::new(None, cx.background_executor().clone()),
                Some(std::env::vars().collect()),
                Default::default(),
                cx,
            )
        });
        project
            .update(cx, |project, cx| {
                project.find_or_create_worktree(&folder, true, cx)
            })
            .await
            .unwrap();
        let (window, cx) = cx.add_window_view(|window, cx| {
            let workspace = cx.new(|cx| Workspace::new(None, project, app_state, window, cx));
            MultiWorkspace::new(workspace, window, cx)
        });
        let workspace = window.read_with(cx, |window, _| window.workspace().clone());
        let editor = workspace
            .update_in(cx, |workspace, window, cx| {
                workspace.open_abs_path(folder.join(files[0].0), OpenOptions::default(), window, cx)
            })
            .await
            .unwrap()
            .downcast::<Editor>()
            .unwrap();
        editor.update_in(cx, |editor, window, cx| {
            window.focus(&editor.focus_handle(cx), cx)
        });
        cx.run_until_parked();
        cx.dispatch_action(Run);
        (temp, editor, cx)
    }

    async fn finished(editor: &Entity<Editor>, cx: &mut VisualTestContext) {
        wait_until(cx, |cx| {
            editor.read_with(cx, |editor, _| editor.addon::<RunningScript>().is_none())
        })
        .await;
    }

    async fn wait_until(cx: &mut VisualTestContext, done: impl Fn(&mut VisualTestContext) -> bool) {
        for _ in 0..1000 {
            cx.executor().advance_clock(UPDATE_INTERVAL);
            cx.run_until_parked();
            if done(cx) {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("the script did not get there within 10 seconds");
    }

    fn shown(editor: &Entity<Editor>, cx: &mut VisualTestContext) -> Vec<String> {
        editor.read_with(cx, |editor, cx| {
            editor
                .line_results(cx)
                .into_iter()
                .map(|(row, result)| format!("{}: {}", row + 1, result.text))
                .collect()
        })
    }

    #[gpui::test]
    async fn test_shows_logs_and_the_thrown_error_on_their_lines(cx: &mut TestAppContext) {
        let main = r#"import { double } from "./double.ts";
type Point = { x: number };
const point: Point = { x: double(2) };
console.log("point", point);
for (const i of [1, 2, 3]) {
  console.log(i);
}
await Promise.resolve();
console.warn("careful");
process.stdout.write("raw\n");
function fail(): never {
  throw new TypeError("no good");
}
fail();
"#;
        let double = "export const double = (n: number) => n * 2;\nconsole.log('loaded');\n";
        assert_eq!(
            results_of(&[("main.ts", main), ("double.ts", double)], cx).await,
            [
                "1: loaded",
                "4: point { x: 4 }",
                "6: 1 · 2 · 3",
                "9: careful",
                "10: raw",
                "12: TypeError: no good",
            ]
        );
    }

    #[gpui::test]
    async fn test_shows_a_missing_import_on_its_line(cx: &mut TestAppContext) {
        let main = "const a = 1;\nimport { b } from \"./gone.ts\";\nconsole.log(a, b);\n";
        assert_eq!(
            results_of(&[("main.ts", main)], cx).await,
            ["2: Error: Cannot find module './gone.ts'"]
        );
    }

    #[gpui::test]
    async fn test_says_when_nothing_was_printed(cx: &mut TestAppContext) {
        assert_eq!(
            results_of(&[("main.ts", "const a = 1;\nexport { a };\n\n")], cx).await,
            ["2: Finished without printing anything"]
        );
    }

    #[gpui::test]
    async fn test_keeps_running_until_stopped(cx: &mut TestAppContext) {
        let main = "console.log(process.pid);\nsetInterval(() => {}, 1000);\n";
        let (_folder, editor, cx) = start(&[("main.ts", main)], cx).await;
        wait_until(cx, |cx| !shown(&editor, cx).is_empty()).await;
        let pid = shown(&editor, cx)[0].replace("1: ", "");
        let is_alive = || {
            futures::executor::block_on(
                util::command::new_command("ps").args(["-p", &pid]).output(),
            )
            .unwrap()
            .status
            .success()
        };
        assert!(is_alive());

        editor.update_in(cx, |editor, window, cx| {
            editor.insert("// new first line\n", window, cx)
        });
        assert_eq!(shown(&editor, cx), [format!("2: {pid}")]);

        cx.dispatch_action(Stop);
        wait_until(cx, |_| !is_alive()).await;
    }

    #[gpui::test]
    async fn test_runs_unsaved_changes(cx: &mut TestAppContext) {
        let (_folder, editor, cx) = start(&[("main.ts", "console.log('old');\n")], cx).await;
        finished(&editor, cx).await;
        assert_eq!(shown(&editor, cx), ["1: old"]);

        editor.update_in(cx, |editor, window, cx| {
            editor.set_text("\nconsole.log('new');\n", window, cx)
        });
        cx.dispatch_action(Run);
        finished(&editor, cx).await;
        assert_eq!(shown(&editor, cx), ["2: new"]);
    }
}

use std::path::Path;

use fs::Fs as _;
use gpui::{Entity, TestAppContext, UpdateGlobal as _, VisualTestContext};
use project::{FakeFs, Project};
use serde_json::json;
use settings::SettingsStore;
use util::path;
use workspace::{AppState, MultiWorkspace, OpenOptions, OpenVisible, Workspace};

use crate::Oil;

fn init_test(cx: &mut TestAppContext) {
    cx.update(|cx| {
        let app_state = AppState::test(cx);
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        release_channel::init(semver::Version::new(0, 0, 0), cx);
        editor::init(cx);
        workspace::init(app_state, cx);
        command_palette::init(cx);
        vim::init(cx);
        crate::init(cx);
        zed_actions::init();
        for keymap in ["keymaps/default-macos.json", "keymaps/vim.json"] {
            let bindings =
                settings::KeymapFile::load_asset_allow_partial_failure(keymap, cx).unwrap();
            cx.bind_keys(bindings);
        }
    });
    // Vim's settings observer from `vim::init` misses changes made in the same update, and
    // without it the `:` command line never resolves `:w`.
    cx.update(|cx| {
        SettingsStore::update_global(cx, |store, cx| {
            store.update_user_settings(cx, |settings| settings.vim_mode = Some(true));
        });
    });
}

async fn open_workspace(
    cx: &mut TestAppContext,
) -> (Entity<Workspace>, std::sync::Arc<FakeFs>, &mut VisualTestContext) {
    let (workspace, fs, cx) = open_empty_workspace(cx).await;
    workspace
        .update_in(cx, |workspace, window, cx| {
            workspace.open_abs_path(
                path!("/root/src/main.rs").into(),
                OpenOptions {
                    visible: Some(OpenVisible::None),
                    ..Default::default()
                },
                window,
                cx,
            )
        })
        .await
        .unwrap();
    cx.run_until_parked();
    (workspace, fs, cx)
}

async fn open_empty_workspace(
    cx: &mut TestAppContext,
) -> (Entity<Workspace>, std::sync::Arc<FakeFs>, &mut VisualTestContext) {
    let fs = FakeFs::new(cx.executor());
    fs.insert_tree(
        path!("/root"),
        json!({
            "src": {
                "main.rs": "fn main() {}",
                "lib.rs": "pub fn lib() {}",
            },
            "README.md": "# readme",
            ".hidden": "",
        }),
    )
    .await;
    let project = Project::test(fs.clone(), [path!("/root").as_ref()], cx).await;
    let window = cx.add_window(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
    let workspace = window
        .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
        .unwrap();
    let cx = VisualTestContext::from_window(window.into(), cx).into_mut();
    cx.run_until_parked();
    (workspace, fs, cx)
}

fn oil(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> Option<Entity<Oil>> {
    workspace.read_with(cx, |workspace, _| Oil::active(workspace))
}

/// The listing text of the directory on screen, with `|` marking the cursor line.
fn listing(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> (String, String) {
    let oil = oil(workspace, cx).expect("file explorer is open");
    oil.update(cx, |oil, cx| {
        let view = oil.active_dir().expect("a directory is shown");
        let cursor_line = view.cursor_line(cx);
        let text = view.buffer.read(cx).text();
        let marked = text
            .lines()
            .map(|line| {
                if line == cursor_line {
                    format!("{line} |")
                } else {
                    line.to_string()
                }
            })
            .collect::<Vec<_>>()
            .join("\n");
        (oil.current.display().to_string(), marked)
    })
}

fn active_file(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> Option<String> {
    workspace.read_with(cx, |workspace, cx| {
        let project_path = workspace.active_item(cx)?.project_path(cx)?;
        Some(project_path.path.as_unix_str().to_string())
    })
}

#[gpui::test]
async fn test_navigate_and_open(cx: &mut TestAppContext) {
    init_test(cx);
    let (workspace, _fs, cx) = open_workspace(cx).await;

    cx.simulate_keystrokes("-");
    cx.run_until_parked();
    assert_eq!(
        listing(&workspace, cx),
        (path!("/root/src").into(), "lib.rs\nmain.rs |".into())
    );

    cx.simulate_keystrokes("-");
    cx.run_until_parked();
    assert_eq!(
        listing(&workspace, cx),
        (path!("/root").into(), "src/ |\nREADME.md".into())
    );

    cx.simulate_keystrokes("g .");
    cx.run_until_parked();
    assert_eq!(
        listing(&workspace, cx),
        (path!("/root").into(), "src/ |\n.hidden\nREADME.md".into())
    );
    cx.simulate_keystrokes("g .");
    cx.run_until_parked();

    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(
        listing(&workspace, cx),
        (path!("/root/src").into(), "lib.rs |\nmain.rs".into())
    );

    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert!(oil(&workspace, cx).is_none(), "opening a file closes the explorer");
    assert_eq!(active_file(&workspace, cx).as_deref(), Some("src/lib.rs"));

    cx.simulate_keystrokes("-");
    cx.run_until_parked();
    assert_eq!(
        listing(&workspace, cx),
        (path!("/root/src").into(), "lib.rs |\nmain.rs".into())
    );
    cx.simulate_keystrokes("q");
    cx.run_until_parked();
    assert!(oil(&workspace, cx).is_none());
    assert_eq!(active_file(&workspace, cx).as_deref(), Some("src/lib.rs"));
}

#[gpui::test]
async fn test_edit_and_write(cx: &mut TestAppContext) {
    init_test(cx);
    let (workspace, fs, cx) = open_workspace(cx).await;

    cx.simulate_keystrokes("-");
    cx.run_until_parked();
    // Rename main.rs, add a file and a nested directory, delete lib.rs.
    cx.simulate_keystrokes("c c a p p . r s escape");
    cx.simulate_keystrokes("o n e w . r s escape");
    cx.simulate_keystrokes("o d i r / s u b / escape");
    cx.simulate_keystrokes("g g d d");
    cx.run_until_parked();
    assert_eq!(listing(&workspace, cx).1, "app.rs |\nnew.rs\ndir/sub/");

    cx.simulate_keystrokes(": w enter");
    cx.run_until_parked();
    assert!(cx.has_pending_prompt(), "deleting asks for confirmation");
    cx.simulate_prompt_answer("Apply");
    cx.run_until_parked();

    assert_eq!(
        fs.load(Path::new(path!("/root/src/app.rs"))).await.unwrap(),
        "fn main() {}"
    );
    assert_eq!(fs.load(Path::new(path!("/root/src/new.rs"))).await.unwrap(), "");
    assert!(fs.is_dir(Path::new(path!("/root/src/dir/sub"))).await);
    assert!(!fs.is_file(Path::new(path!("/root/src/lib.rs"))).await);
    assert!(!fs.is_file(Path::new(path!("/root/src/main.rs"))).await);
    assert_eq!(
        listing(&workspace, cx).1,
        "dir/\napp.rs |\nnew.rs",
        "the listing is reloaded from disk"
    );

    // Move app.rs to the parent directory with `dd`, `-`, `p`.
    cx.simulate_keystrokes("d d -");
    cx.run_until_parked();
    cx.simulate_keystrokes("p");
    cx.run_until_parked();
    assert_eq!(listing(&workspace, cx).1, "src/\napp.rs |\nREADME.md");
    cx.simulate_keystrokes(": w enter");
    cx.run_until_parked();
    cx.simulate_prompt_answer("Apply");
    cx.run_until_parked();
    assert_eq!(
        fs.load(Path::new(path!("/root/app.rs"))).await.unwrap(),
        "fn main() {}"
    );
    assert!(!fs.is_file(Path::new(path!("/root/src/app.rs"))).await);

    // A plain rename applies without a prompt, and cancelling a delete changes nothing.
    cx.simulate_keystrokes("c c m a i n . r s escape : w enter");
    cx.run_until_parked();
    assert!(!cx.has_pending_prompt());
    assert!(fs.is_file(Path::new(path!("/root/main.rs"))).await);
    cx.simulate_keystrokes("d d : w enter");
    cx.run_until_parked();
    cx.simulate_prompt_answer("Cancel");
    cx.run_until_parked();
    assert!(fs.is_file(Path::new(path!("/root/main.rs"))).await);
}

#[gpui::test]
async fn test_invalid_edit_is_rejected(cx: &mut TestAppContext) {
    init_test(cx);
    let (workspace, fs, cx) = open_workspace(cx).await;

    cx.simulate_keystrokes("-");
    cx.run_until_parked();
    cx.simulate_keystrokes("c c . . / e s c a p e d escape : w enter");
    cx.run_until_parked();
    assert!(!cx.has_pending_prompt());
    assert_eq!(
        workspace.read_with(cx, |workspace, _| workspace.notification_ids().len()),
        1,
        "the rejected edit is reported"
    );
    assert!(fs.is_file(Path::new(path!("/root/src/main.rs"))).await);
    assert!(!fs.is_file(Path::new(path!("/root/escaped"))).await);
    assert!(oil(&workspace, cx).is_some(), "unapplied edits keep the explorer open");
}

#[gpui::test]
async fn test_opens_without_a_file(cx: &mut TestAppContext) {
    init_test(cx);
    let (workspace, _fs, cx) = open_empty_workspace(cx).await;

    cx.simulate_keystrokes("-");
    cx.run_until_parked();
    assert_eq!(
        listing(&workspace, cx),
        (path!("/root").into(), "src/ |\nREADME.md".into())
    );
    cx.simulate_keystrokes("q");
    cx.run_until_parked();
    assert!(oil(&workspace, cx).is_none());

    // Closing the last file leaves an empty pane, where `-` must still work.
    cx.simulate_keystrokes("-");
    cx.run_until_parked();
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(active_file(&workspace, cx).as_deref(), Some("src/lib.rs"));
    cx.simulate_keystrokes(": q enter");
    cx.run_until_parked();
    assert_eq!(active_file(&workspace, cx), None);
    cx.simulate_keystrokes("-");
    cx.run_until_parked();
    assert_eq!(
        listing(&workspace, cx),
        (path!("/root").into(), "src/ |\nREADME.md".into())
    );
}

#[gpui::test]
async fn test_closing_refocuses_the_editor(cx: &mut TestAppContext) {
    init_test(cx);
    let (workspace, _fs, cx) = open_workspace(cx).await;
    let editor = workspace
        .read_with(cx, |workspace, cx| workspace.active_item_as::<editor::Editor>(cx))
        .expect("main.rs is open in an editor");

    // Vim's status bar mode follows the editor's Focused event, so closing the explorer
    // must deliver it again or the mode indicator goes blank.
    let focused_events = std::rc::Rc::new(std::cell::Cell::new(0));
    let _subscription = cx.update(|_, cx| {
        let focused_events = focused_events.clone();
        cx.subscribe(&editor, move |_, event: &editor::EditorEvent, _| {
            if matches!(event, editor::EditorEvent::Focused) {
                focused_events.set(focused_events.get() + 1);
            }
        })
    });

    for close in ["q", "escape"] {
        cx.simulate_keystrokes("-");
        cx.run_until_parked();
        assert!(oil(&workspace, cx).is_some());
        let before = focused_events.get();

        cx.simulate_keystrokes(close);
        cx.run_until_parked();
        assert!(oil(&workspace, cx).is_none(), "{close} closes the explorer");
        assert_eq!(focused_events.get(), before + 1, "{close} refocuses main.rs");
        assert!(cx.update(|window, cx| gpui::Focusable::focus_handle(editor.read(cx), cx).is_focused(window)));
    }
}

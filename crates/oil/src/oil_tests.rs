use std::path::Path;

use fs::Fs as _;
use gpui::{
    AppContext as _, Entity, Modifiers, MouseButton, MouseDownEvent, MouseUpEvent, Pixels, Point,
    TestAppContext, UpdateGlobal as _, VisualTestContext, point, px,
};
use project::{FakeFs, Project};
use serde_json::json;
use settings::SettingsStore;
use util::path;
use workspace::{AppState, MultiWorkspace, OpenOptions, OpenVisible, Workspace};

use crate::Oil;
use crate::save_tests::keys;

pub(crate) fn init_test(cx: &mut TestAppContext) {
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
) -> (
    Entity<Workspace>,
    std::sync::Arc<FakeFs>,
    &mut VisualTestContext,
) {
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
) -> (
    Entity<Workspace>,
    std::sync::Arc<FakeFs>,
    &mut VisualTestContext,
) {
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

pub(crate) fn oil(
    workspace: &Entity<Workspace>,
    cx: &mut VisualTestContext,
) -> Option<Entity<Oil>> {
    workspace.read_with(cx, |workspace, _| Oil::active(workspace))
}

/// The listing text of the directory on screen, with `|` marking the cursor line.
pub(crate) fn listing(
    workspace: &Entity<Workspace>,
    cx: &mut VisualTestContext,
) -> (String, String) {
    let oil = oil(workspace, cx).expect("file explorer is open");
    oil.update(cx, |oil, cx| {
        let view = oil.active_dir().expect("a directory is shown");
        let cursor_row = view.cursor_row(cx) as usize;
        let text = view.buffer.read(cx).text();
        let marked = text
            .lines()
            .enumerate()
            .map(|(row, line)| {
                if row == cursor_row {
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
    assert!(
        oil(&workspace, cx).is_none(),
        "opening a file closes the explorer"
    );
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
    assert_eq!(
        fs.load(Path::new(path!("/root/src/new.rs"))).await.unwrap(),
        ""
    );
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
    cx.simulate_keystrokes("c c . . / . . / e s c a p e d escape : w enter");
    cx.run_until_parked();
    assert!(!cx.has_pending_prompt());
    assert!(
        cx.debug_bounds("OIL-PENDING").is_some(),
        "the rejected edit is reported"
    );
    assert!(fs.is_file(Path::new(path!("/root/src/main.rs"))).await);
    assert!(!fs.is_file(Path::new(path!("/escaped"))).await);
    assert!(
        oil(&workspace, cx).is_some(),
        "unapplied edits keep the explorer open"
    );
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
        .read_with(cx, |workspace, cx| {
            workspace.active_item_as::<editor::Editor>(cx)
        })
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
        assert_eq!(
            focused_events.get(),
            before + 1,
            "{close} refocuses main.rs"
        );
        assert!(cx.update(|window, cx| {
            gpui::Focusable::focus_handle(editor.read(cx), cx).is_focused(window)
        }));
    }
}

#[gpui::test]
async fn test_renamed_entry_keeps_its_contents_when_moved(cx: &mut TestAppContext) {
    init_test(cx);
    let (workspace, fs, cx) = open_workspace(cx).await;

    cx.simulate_keystrokes("-");
    cx.run_until_parked();
    cx.simulate_keystrokes("c c a p p . r s escape d d -");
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
    assert!(!fs.is_file(Path::new(path!("/root/src/main.rs"))).await);
}

fn center(selector: &'static str, cx: &mut VisualTestContext) -> Point<Pixels> {
    cx.run_until_parked();
    cx.debug_bounds(selector)
        .unwrap_or_else(|| panic!("{selector} is on screen"))
        .center()
}

pub(crate) fn click(
    selector: &'static str,
    count: usize,
    modifiers: Modifiers,
    cx: &mut VisualTestContext,
) {
    let position = center(selector, cx);
    cx.simulate_mouse_move(position, None, modifiers);
    for click_count in 1..=count {
        cx.simulate_event(MouseDownEvent {
            position,
            modifiers,
            button: MouseButton::Left,
            click_count,
            first_mouse: false,
        });
        cx.simulate_event(MouseUpEvent {
            position,
            modifiers,
            button: MouseButton::Left,
            click_count,
        });
    }
    cx.run_until_parked();
}

pub(crate) fn start_drag(from: &'static str, cx: &mut VisualTestContext) {
    let start = center(from, cx);
    cx.simulate_mouse_move(start, None, Modifiers::none());
    cx.simulate_mouse_down(start, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(
        start + point(px(8.), px(0.)),
        MouseButton::Left,
        Modifiers::none(),
    );
}

pub(crate) fn drop_on(to: &'static str, cx: &mut VisualTestContext) {
    let end = center(to, cx);
    cx.simulate_mouse_move(end, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_up(end, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
}

fn pending(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> Vec<String> {
    let oil = oil(workspace, cx).expect("file explorer is open");
    oil.read_with(cx, |oil, _| {
        oil.pending
            .as_ref()
            .expect("the edits are valid")
            .iter()
            .map(|op| op.describe(Some(Path::new(path!("/root")))))
            .collect()
    })
}

async fn open_root(
    cx: &mut TestAppContext,
) -> (
    Entity<Workspace>,
    std::sync::Arc<FakeFs>,
    &mut VisualTestContext,
) {
    init_test(cx);
    let (workspace, fs, cx) = open_workspace(cx).await;
    for _ in 0..2 {
        cx.simulate_keystrokes("-");
        cx.run_until_parked();
    }
    assert_eq!(listing(&workspace, cx).1, "src/ |\nREADME.md");
    (workspace, fs, cx)
}

#[gpui::test]
async fn test_clicks_select_and_double_clicks_open(cx: &mut TestAppContext) {
    let (workspace, _fs, cx) = open_root(cx).await;

    click("OIL-ROW-1", 1, Modifiers::none(), cx);
    assert_eq!(listing(&workspace, cx).1, "src/\nREADME.md |");
    // Keys carry on from where the mouse left the cursor.
    cx.simulate_keystrokes("k");
    cx.run_until_parked();
    assert_eq!(listing(&workspace, cx).1, "src/ |\nREADME.md");

    click("OIL-ROW-0", 2, Modifiers::none(), cx);
    assert_eq!(
        listing(&workspace, cx),
        (path!("/root/src").into(), "lib.rs\nmain.rs |".into())
    );
    click("OIL-CRUMB-0", 1, Modifiers::none(), cx);
    assert_eq!(listing(&workspace, cx).0, path!("/root"));
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    click("OIL-ROW-0", 2, Modifiers::none(), cx);
    assert!(oil(&workspace, cx).is_none());
    assert_eq!(active_file(&workspace, cx).as_deref(), Some("src/lib.rs"));
}

#[gpui::test]
async fn test_dragging_onto_a_folder_is_one_undoable_edit(cx: &mut TestAppContext) {
    let (workspace, fs, cx) = open_root(cx).await;

    start_drag("OIL-ROW-1", cx);
    drop_on("OIL-ROW-0", cx);
    assert_eq!(listing(&workspace, cx).1, "src/\nsrc/README.md |");
    assert_eq!(pending(&workspace, cx), ["Move README.md to src/README.md"]);
    assert!(cx.debug_bounds("OIL-PENDING").is_some());

    cx.simulate_keystrokes("u");
    cx.run_until_parked();
    assert_eq!(listing(&workspace, cx).1, "src/\nREADME.md |");
    assert!(pending(&workspace, cx).is_empty());
    assert!(cx.debug_bounds("OIL-PENDING").is_none());

    start_drag("OIL-ROW-1", cx);
    drop_on("OIL-ROW-0", cx);
    cx.simulate_keystrokes("cmd-s");
    cx.run_until_parked();
    cx.simulate_prompt_answer("Apply");
    cx.run_until_parked();
    assert_eq!(
        fs.load(Path::new(path!("/root/src/README.md")))
            .await
            .unwrap(),
        "# readme"
    );
    assert!(!fs.is_file(Path::new(path!("/root/README.md"))).await);
}

#[gpui::test]
async fn test_dragging_a_selection_up_and_through_folders(cx: &mut TestAppContext) {
    let (workspace, fs, cx) = open_root(cx).await;
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    cx.simulate_keystrokes("g g");

    // Shift click makes the selection `V` makes, and dragging takes all of it.
    click("OIL-ROW-1", 1, Modifiers::shift(), cx);
    start_drag("OIL-ROW-0", cx);
    drop_on("OIL-CRUMB-0", cx);
    assert_eq!(listing(&workspace, cx).1, "../lib.rs |\n../main.rs");
    assert_eq!(
        pending(&workspace, cx),
        ["Move src/lib.rs to lib.rs", "Move src/main.rs to main.rs"]
    );
    cx.simulate_keystrokes("u");
    cx.run_until_parked();
    assert!(pending(&workspace, cx).is_empty());

    // Resting on the breadcrumb opens that folder with the drag still going.
    start_drag("OIL-ROW-0", cx);
    let crumb = center("OIL-CRUMB-0", cx);
    cx.simulate_mouse_move(crumb, MouseButton::Left, Modifiers::none());
    cx.executor().advance_clock(crate::DRAG_OPEN_DELAY * 2);
    cx.run_until_parked();
    assert_eq!(listing(&workspace, cx).0, path!("/root"));
    drop_on("OIL-REST", cx);
    // The drop returns to the lines it changed, where one undo takes it back.
    assert_eq!(
        listing(&workspace, cx),
        (path!("/root/src").into(), "../lib.rs |\nmain.rs".into())
    );
    cx.simulate_keystrokes("u");
    cx.run_until_parked();
    assert!(pending(&workspace, cx).is_empty());
    cx.simulate_keystrokes("ctrl-r -");
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("OIL-ARRIVAL-0").is_some(),
        "the folder shows what is coming"
    );
    cx.simulate_keystrokes(": w enter");
    cx.run_until_parked();
    cx.simulate_prompt_answer("Apply");
    cx.run_until_parked();
    assert_eq!(
        fs.load(Path::new(path!("/root/lib.rs"))).await.unwrap(),
        "pub fn lib() {}"
    );
    assert_eq!(listing(&workspace, cx).0, path!("/root"));
}

#[gpui::test]
async fn test_a_folder_cannot_be_dropped_into_itself(cx: &mut TestAppContext) {
    let (workspace, _fs, cx) = open_root(cx).await;
    start_drag("OIL-ROW-0", cx);
    let row = center("OIL-ROW-0", cx);
    cx.simulate_mouse_move(row, MouseButton::Left, Modifiers::none());
    cx.executor().advance_clock(crate::DRAG_OPEN_DELAY * 2);
    drop_on("OIL-ROW-0", cx);
    assert_eq!(
        listing(&workspace, cx),
        (path!("/root").into(), "src/ |\nREADME.md".into())
    );
    assert!(pending(&workspace, cx).is_empty());
}

#[gpui::test]
async fn test_naming_from_the_menu(cx: &mut TestAppContext) {
    let (workspace, fs, cx) = open_root(cx).await;

    let position = center("OIL-ROW-1", cx);
    cx.simulate_mouse_move(position, None, Modifiers::none());
    cx.simulate_mouse_down(position, MouseButton::Right, Modifiers::none());
    cx.simulate_mouse_up(position, MouseButton::Right, Modifiers::none());
    cx.run_until_parked();
    assert!(
        oil(&workspace, cx).is_some(),
        "the menu keeps the explorer open"
    );
    let rename = cx
        .debug_bounds("MENU_ITEM-Rename")
        .expect("the menu offers Rename")
        .center();
    cx.simulate_click(rename, Modifiers::none());
    cx.run_until_parked();
    // The stem is selected, so typing replaces it and keeps the extension.
    cx.simulate_input("NOTES");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(listing(&workspace, cx).1, "src/\nNOTES.md |");
    assert_eq!(pending(&workspace, cx), ["Rename README.md to NOTES.md"]);

    cx.simulate_keystrokes("cmd-d");
    cx.run_until_parked();
    cx.simulate_input("COPY");
    cx.simulate_keystrokes("enter cmd-shift-n");
    cx.run_until_parked();
    cx.simulate_input("docs");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(
        listing(&workspace, cx).1,
        "src/\nNOTES.md\nCOPY.md\ndocs/ |"
    );

    // Leaving a new entry without a name leaves nothing behind.
    cx.simulate_keystrokes("cmd-n escape");
    cx.run_until_parked();
    assert_eq!(
        listing(&workspace, cx).1.replace(" |", ""),
        "src/\nNOTES.md\nCOPY.md\ndocs/"
    );

    cx.simulate_keystrokes("cmd-s");
    cx.run_until_parked();
    cx.simulate_prompt_answer("Apply");
    cx.run_until_parked();
    for name in ["NOTES.md", "COPY.md"] {
        assert_eq!(
            fs.load(&Path::new(path!("/root")).join(name))
                .await
                .unwrap(),
            "# readme",
            "{name}"
        );
    }
    assert!(fs.is_dir(Path::new(path!("/root/docs"))).await);
    assert!(!fs.is_file(Path::new(path!("/root/README.md"))).await);
}

#[gpui::test]
async fn test_opening_a_file_keeps_unsaved_edits(cx: &mut TestAppContext) {
    let (workspace, _fs, cx) = open_root(cx).await;
    cx.simulate_keystrokes("j c c N E W escape");
    cx.run_until_parked();
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(active_file(&workspace, cx).as_deref(), Some("README.md"));
    assert_eq!(pending(&workspace, cx), ["Rename README.md to NEW"]);
}

#[gpui::test]
async fn test_a_new_line_never_takes_over_a_deleted_entry(cx: &mut TestAppContext) {
    let (workspace, _fs, cx) = open_root(cx).await;
    cx.simulate_keystrokes("j O n e w escape k d d");
    cx.run_until_parked();
    assert_eq!(listing(&workspace, cx).1, "new |\nREADME.md");
    assert_eq!(pending(&workspace, cx), ["Trash src/", "Create new"]);
}

#[gpui::test]
async fn test_hidden_files_wait_for_unsaved_edits(cx: &mut TestAppContext) {
    let (workspace, _fs, cx) = open_root(cx).await;
    // A blank line is an edit that asks for nothing, so only the refusal brings up the bar.
    cx.simulate_keystrokes("o escape");
    cx.run_until_parked();
    assert!(cx.debug_bounds("OIL-PENDING").is_none());
    cx.simulate_keystrokes("g .");
    cx.run_until_parked();
    assert!(cx.debug_bounds("OIL-PENDING").is_some());
    assert!(!listing(&workspace, cx).1.contains(".hidden"));

    cx.simulate_keystrokes("u");
    cx.run_until_parked();
    assert!(cx.debug_bounds("OIL-PENDING").is_none());
    cx.simulate_keystrokes("g .");
    cx.run_until_parked();
    assert!(listing(&workspace, cx).1.contains(".hidden"));
}

#[gpui::test]
async fn test_clicking_around_the_listing_keeps_the_keyboard(cx: &mut TestAppContext) {
    let (workspace, _fs, cx) = open_root(cx).await;
    // The folder on screen is the last breadcrumb, and clicking it does nothing.
    click("OIL-CRUMB-0", 1, Modifiers::none(), cx);
    cx.simulate_keystrokes("j");
    cx.run_until_parked();
    assert_eq!(listing(&workspace, cx).1, "src/\nREADME.md |");

    cx.simulate_keystrokes("g g cmd-d escape");
    let bar = cx.debug_bounds("OIL-PENDING").unwrap();
    let edge = bar.bottom_left() + point(px(4.), px(-2.));
    for _ in 0..2 {
        cx.simulate_click(edge, Modifiers::none());
        cx.simulate_keystrokes("j");
    }
    assert_eq!(listing(&workspace, cx).1, "src/\nsrc copy/\nREADME.md |");
}

#[gpui::test]
async fn test_repeating_a_rename_stays_in_the_listing(cx: &mut TestAppContext) {
    init_test(cx);
    let (workspace, _fs, cx) = open_workspace(cx).await;
    let file = workspace.read_with(cx, |workspace, cx| {
        let item = workspace.active_item(cx).unwrap();
        item.act_as::<editor::Editor>(cx).unwrap()
    });
    let before = file.read_with(cx, |editor, cx| editor.text(cx));
    cx.simulate_keystrokes("-");
    cx.run_until_parked();
    cx.simulate_keystrokes("g g shift-a x escape j .");
    cx.run_until_parked();
    assert_eq!(file.read_with(cx, |editor, cx| editor.text(cx)), before);
    assert_eq!(listing(&workspace, cx).1, "lib.rsx\nmain.rsx |");
    cx.simulate_keystrokes("k");
    assert_eq!(listing(&workspace, cx).1, "lib.rsx |\nmain.rsx");
}

#[gpui::test]
async fn test_searching_stays_in_the_listing(cx: &mut TestAppContext) {
    init_test(cx);
    let (workspace, _fs, cx) = open_workspace(cx).await;
    let file = workspace.read_with(cx, |workspace, cx| {
        let item = workspace.active_item(cx).unwrap();
        item.act_as::<editor::Editor>(cx).unwrap()
    });
    let before = file.read_with(cx, |editor, cx| editor.text(cx));
    keys("- g g", cx);

    keys("/ m a i n enter", cx);
    assert_eq!(listing(&workspace, cx).1, "lib.rs\nmain.rs |");
    keys("g g / \\ . r s enter n n", cx);
    assert_eq!(listing(&workspace, cx).1, "lib.rs |\nmain.rs");
    keys("/ m a escape", cx);
    assert_eq!(listing(&workspace, cx).1, "lib.rs |\nmain.rs");

    keys(": % s / \\ . r s / . t s enter", cx);
    assert_eq!(listing(&workspace, cx).1, "lib.ts\nmain.ts |");
    keys("u", cx);
    assert_eq!(listing(&workspace, cx).1, "lib.rs\nmain.rs |");

    // As in a file, the match stays selected, and escape leaves visual mode.
    keys("cmd-f l i b escape escape", cx);
    assert_eq!(listing(&workspace, cx).1, "lib.rs |\nmain.rs");

    // The first escape puts the search away, the next one the explorer.
    keys("/ m a i n enter escape", cx);
    assert_eq!(listing(&workspace, cx).1, "lib.rs\nmain.rs |");
    assert_eq!(file.read_with(cx, |editor, cx| editor.text(cx)), before);
    keys("escape", cx);
    assert!(oil(&workspace, cx).is_none());
}

#[gpui::test]
async fn test_closing_the_explorer_keeps_the_vim_mode_visible(cx: &mut TestAppContext) {
    init_test(cx);
    let (workspace, _fs, cx) = open_empty_workspace(cx).await;
    workspace.update_in(cx, |workspace, window, cx| {
        let mode_indicator = cx.new(|cx| vim::ModeIndicator::new(window, cx));
        workspace.status_bar().update(cx, |status_bar, cx| {
            status_bar.add_left_item(mode_indicator, window, cx)
        });
    });
    workspace
        .update_in(cx, |workspace, window, cx| {
            workspace.open_abs_path(
                path!("/root/src/main.rs").into(),
                OpenOptions::default(),
                window,
                cx,
            )
        })
        .await
        .unwrap();
    cx.run_until_parked();
    assert!(cx.debug_bounds("vim_mode_indicator").is_some());

    cx.simulate_keystrokes("-");
    assert!(oil(&workspace, cx).is_some());
    cx.simulate_keystrokes("q");
    assert!(oil(&workspace, cx).is_none());
    assert!(cx.debug_bounds("vim_mode_indicator").is_some());
}

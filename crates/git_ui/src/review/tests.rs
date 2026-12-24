use super::*;
use editor::test::editor_test_context::assert_state_with_diff;
use gpui::{TestAppContext, VisualTestContext};
use pretty_assertions::assert_eq;
use project::FakeFs;
use serde_json::json;
use settings::DiffViewStyle;
use unindent::Unindent as _;
use util::path;
use workspace::MultiWorkspace;

fn init_test(cx: &mut TestAppContext) {
    zlog::init_test();
    cx.update(|cx| {
        let store = SettingsStore::test(cx);
        cx.set_global(store);
        cx.set_global(db::AppDatabase::test_new());
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |settings| {
                settings.editor.diff_view_style = Some(DiffViewStyle::Unified);
            });
        });
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        editor::init(cx);
        crate::init(cx);
    });
}

const LONG_FILE: &str = "one\ntwo\nthree\nfour\nfive\nsix\nseven\neight\nnine\nten\n";

/// A branch that changed four files, one of them a test, and added another.
async fn open_project(
    cx: &mut TestAppContext,
) -> (Arc<FakeFs>, Entity<Workspace>, &mut VisualTestContext) {
    init_test(cx);
    let fs = FakeFs::new(cx.executor());
    fs.insert_tree(
        path!("/project"),
        json!({
            ".git": {},
            "lib": { "removed_line.rs": "a\nc\n" },
            "src": {
                "long.rs": LONG_FILE.replace("two", "2").replace("nine", "9"),
                "new.rs": "fresh\n",
                "same.rs": "same\n",
            },
            "tests": { "long.rs": "after\n" },
        }),
    )
    .await;
    let dot_git = Path::new(path!("/project/.git"));
    let head = [
        ("lib/removed_line.rs", "a\nc\n".to_string()),
        (
            "src/long.rs",
            LONG_FILE.replace("two", "2").replace("nine", "9"),
        ),
        ("src/same.rs", "same\n".to_string()),
        ("tests/long.rs", "after\n".to_string()),
    ];
    fs.set_branch_name(dot_git, Some("feature"));
    fs.set_head_and_index_for_repo(dot_git, &head);
    fs.set_merge_base_content_for_repo(
        dot_git,
        &[
            ("lib/removed_line.rs", "a\nb\nc\n".into()),
            ("src/long.rs", LONG_FILE.into()),
            ("src/same.rs", "same\n".into()),
            ("tests/long.rs", "before\n".into()),
        ],
    );
    let project = Project::test(fs.clone(), [path!("/project").as_ref()], cx).await;
    let (multi_workspace, cx) =
        cx.add_window_view(|window, cx| MultiWorkspace::test_new(project, window, cx));
    let workspace = multi_workspace.read_with(cx, |this, _| this.workspace().clone());
    cx.run_until_parked();
    (fs, workspace, cx)
}

async fn open_review(
    workspace: &Entity<Workspace>,
    request: Option<ReviewRequest>,
    cx: &mut VisualTestContext,
) -> Entity<Review> {
    let review = workspace
        .update_in(cx, |workspace, window, cx| {
            let repository = workspace.project().read(cx).active_repository(cx).unwrap();
            Review::open(workspace, repository, request, window, cx)
        })
        .await
        .unwrap();
    review
        .update(cx, |review, cx| review.listed(cx))
        .await
        .unwrap();
    cx.run_until_parked();
    review
}

fn shown_files(review: &Entity<Review>, cx: &mut VisualTestContext) -> Vec<String> {
    review.read_with(cx, |review, _| {
        review
            .shown
            .iter()
            .map(|index| review.files[*index].path.as_unix_str().to_string())
            .collect()
    })
}

fn selected_file(review: &Entity<Review>, cx: &mut VisualTestContext) -> String {
    review.read_with(cx, |review, _| {
        let open = review.open.as_ref().unwrap();
        assert_eq!(Some(&open.path), review.selected.as_ref());
        open.path.as_unix_str().to_string()
    })
}

fn rhs_editor(review: &Entity<Review>, cx: &mut VisualTestContext) -> Entity<Editor> {
    review.read_with(cx, |review, cx| review.editor.read(cx).rhs_editor().clone())
}

fn select_row(editor: &Entity<Editor>, rows: Range<u32>, cx: &mut VisualTestContext) {
    editor.update_in(cx, |editor, window, cx| {
        editor.change_selections(Default::default(), window, cx, |selections| {
            selections.select_ranges([Point::new(rows.start, 0)..Point::new(rows.end, 0)])
        });
        editor.focus_handle(cx).focus(window, cx);
    });
}

fn write_comment(text: &str, cx: &mut VisualTestContext) {
    cx.dispatch_action(AddComment);
    cx.run_until_parked();
    cx.simulate_input(text);
    cx.dispatch_action(SaveComment);
    cx.run_until_parked();
}

fn records(review: &Entity<Review>, cx: &mut VisualTestContext) -> Vec<CommentRecord> {
    review.update(cx, |review, cx| review.current_session(cx).comments)
}

#[gpui::test]
async fn test_reading_every_change_without_tests(cx: &mut TestAppContext) {
    let (_, workspace, cx) = open_project(cx).await;
    let review = open_review(&workspace, None, cx).await;

    assert_eq!(
        shown_files(&review, cx),
        ["lib/removed_line.rs", "src/long.rs", "src/new.rs"]
    );
    review.read_with(cx, |review, _| {
        assert_eq!(review.hidden_count(Hidden::Test), 1)
    });
    assert_eq!(selected_file(&review, cx), "lib/removed_line.rs");
    let editor = rhs_editor(&review, cx);
    assert_state_with_diff(
        &editor,
        cx,
        &"
          a
        - ˇb
          c
        "
        .unindent(),
    );

    // The next change is in the next file.
    cx.dispatch_action(GoToHunk);
    cx.run_until_parked();
    assert_eq!(selected_file(&review, cx), "src/long.rs");
    let row = |cx: &mut VisualTestContext| {
        editor.update(cx, |editor, cx| {
            let snapshot = editor.display_snapshot(cx);
            let head = editor.selections.newest::<Point>(&snapshot).head();
            snapshot
                .buffer_snapshot()
                .point_to_buffer_point(head)
                .unwrap()
                .1
                .row
        })
    };
    assert_eq!(row(cx), 1);
    cx.dispatch_action(GoToHunk);
    cx.run_until_parked();
    assert_eq!(
        (selected_file(&review, cx), row(cx)),
        ("src/long.rs".into(), 8)
    );
    cx.dispatch_action(GoToHunk);
    cx.run_until_parked();
    assert_eq!(selected_file(&review, cx), "src/new.rs");
    cx.dispatch_action(GoToPreviousHunk);
    cx.run_until_parked();
    assert_eq!(
        (selected_file(&review, cx), row(cx)),
        ("src/long.rs".into(), 8)
    );

    cx.dispatch_action(ToggleTests);
    cx.run_until_parked();
    assert_eq!(
        shown_files(&review, cx),
        [
            "lib/removed_line.rs",
            "src/long.rs",
            "src/new.rs",
            "tests/long.rs"
        ]
    );
}

#[gpui::test]
async fn test_a_new_file_is_not_split(cx: &mut TestAppContext) {
    let (_, workspace, cx) = open_project(cx).await;
    cx.update(|_, cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |settings| {
                settings.editor.diff_view_style = Some(DiffViewStyle::Split);
            });
        });
    });
    let review = open_review(&workspace, None, cx).await;
    let style = |cx: &mut VisualTestContext| {
        review.read_with(cx, |review, cx| review.editor.read(cx).diff_view_style())
    };

    assert_eq!(selected_file(&review, cx), "lib/removed_line.rs");
    assert_eq!(style(cx), DiffViewStyle::Split);
    cx.dispatch_action(NextFile);
    cx.dispatch_action(NextFile);
    cx.run_until_parked();
    assert_eq!(selected_file(&review, cx), "src/new.rs");
    assert_eq!(style(cx), DiffViewStyle::Unified);
    cx.dispatch_action(PreviousFile);
    cx.run_until_parked();
    assert_eq!(selected_file(&review, cx), "src/long.rs");
    assert_eq!(style(cx), DiffViewStyle::Split);
}

#[gpui::test]
async fn test_a_request_filters_and_orders_the_files(cx: &mut TestAppContext) {
    let (_, workspace, cx) = open_project(cx).await;
    let request = ReviewRequest {
        include: vec!["src".into(), "lib".into(), "typo".into()],
        exclude: vec!["new.rs".into()],
        ..Default::default()
    };
    let review = open_review(&workspace, Some(request), cx).await;
    assert_eq!(
        shown_files(&review, cx),
        ["src/long.rs", "lib/removed_line.rs"]
    );
    let summary = review.read_with(cx, |review, cx| review.summary(cx));
    assert_eq!(
        summary,
        format!(
            "Opened the review of `feature` against `origin/main` in {}\n\
             2 files shown, 2 files left out by the filter\n\
             No changed file matches: `typo`\n\
             No T3 thread is linked (pass --thread ID)",
            path!("/project")
        )
    );

    // Asking again changes the open review.
    let request = ReviewRequest {
        show_tests: true,
        ..Default::default()
    };
    let same_review = open_review(&workspace, Some(request), cx).await;
    assert_eq!(same_review, review);
    assert_eq!(shown_files(&review, cx).len(), 4);
}

#[gpui::test]
async fn test_the_review_follows_the_files(cx: &mut TestAppContext) {
    let (fs, workspace, cx) = open_project(cx).await;
    let review = open_review(&workspace, None, cx).await;

    cx.dispatch_action(MarkViewedAndContinue);
    cx.run_until_parked();
    assert_eq!(selected_file(&review, cx), "src/long.rs");
    let viewed_path = RepoPath::new("lib/removed_line.rs").unwrap();
    review.read_with(cx, |review, _| assert!(review.is_viewed(&viewed_path)));

    // An agent changes the viewed file, adds one, and changes the open one.
    fs.save(
        path!("/project/lib/removed_line.rs").as_ref(),
        &"a\nd\n".into(),
        Default::default(),
    )
    .await
    .unwrap();
    fs.insert_file(path!("/project/src/another.rs"), b"more\n".to_vec())
        .await;
    fs.save(
        path!("/project/src/long.rs").as_ref(),
        &LONG_FILE.replace("two", "TWO").into(),
        Default::default(),
    )
    .await
    .unwrap();
    cx.executor().advance_clock(Duration::from_secs(1));
    cx.run_until_parked();

    review.read_with(cx, |review, _| {
        assert!(!review.is_viewed(&viewed_path));
        assert!(review.has_changed_since_viewed(&viewed_path));
    });
    assert_eq!(
        shown_files(&review, cx),
        [
            "lib/removed_line.rs",
            "src/another.rs",
            "src/long.rs",
            "src/new.rs"
        ]
    );
    assert_eq!(selected_file(&review, cx), "src/long.rs");
    let editor = rhs_editor(&review, cx);
    let text = editor.read_with(cx, |editor, cx| editor.text(cx));
    assert!(text.contains("TWO"), "{text}");
}

#[gpui::test]
async fn test_comments_stay_with_their_lines(cx: &mut TestAppContext) {
    let (fs, workspace, cx) = open_project(cx).await;
    let review = open_review(&workspace, None, cx).await;
    let editor = rhs_editor(&review, cx);

    select_row(&editor, 1..1, cx);
    write_comment("Why remove b?", cx);
    cx.dispatch_action(NextFile);
    cx.run_until_parked();
    // Rows 1 and 2 are the old and the new version of the second line.
    select_row(&editor, 2..4, cx);
    write_comment("Explain", cx);

    let comments = records(&review, cx);
    assert_eq!(
        comments
            .iter()
            .map(|comment| (
                comment.path.as_str(),
                comment.side,
                comment.rows(),
                comment.code.as_str(),
                comment.text.as_str()
            ))
            .collect::<Vec<_>>(),
        [
            (
                "lib/removed_line.rs",
                Side::Old,
                1..=1,
                "b",
                "Why remove b?"
            ),
            ("src/long.rs", Side::New, 1..=2, "2\nthree", "Explain"),
        ]
    );

    // A comment that was left empty is dropped, one with text is kept.
    select_row(&editor, 0..0, cx);
    cx.dispatch_action(AddComment);
    cx.dispatch_action(DismissComment);
    review.read_with(cx, |review, _| assert_eq!(review.comments.len(), 2));
    cx.dispatch_action(AddComment);
    cx.simulate_input("Draft");
    cx.dispatch_action(DismissComment);
    cx.run_until_parked();
    assert_eq!(records(&review, cx).len(), 3);

    // So is an empty one when another file opens.
    select_row(&editor, 5..5, cx);
    cx.dispatch_action(AddComment);
    review.read_with(cx, |review, _| assert_eq!(review.comments.len(), 4));
    review.update_in(cx, |review, window, cx| {
        review.next_file(&NextFile, window, cx)
    });
    cx.run_until_parked();
    review.read_with(cx, |review, _| assert_eq!(review.comments.len(), 3));

    // Closing the tab keeps them, and so does a change made in the meantime.
    workspace
        .update_in(cx, |workspace, window, cx| {
            let pane = workspace.active_pane().clone();
            pane.update(cx, |pane, cx| {
                pane.close_item_by_id(review.entity_id(), workspace::SaveIntent::Close, window, cx)
            })
        })
        .await
        .unwrap();
    drop(review);
    drop(editor);
    cx.run_until_parked();
    fs.save(
        path!("/project/src/long.rs").as_ref(),
        &format!("zero\n{}", LONG_FILE.replace("two", "2")).into(),
        Default::default(),
    )
    .await
    .unwrap();
    cx.run_until_parked();

    let review = open_review(&workspace, None, cx).await;
    let comments = records(&review, cx);
    assert_eq!(comments.len(), 3);
    assert_eq!((comments[1].rows(), comments[1].outdated), (2..=3, false));

    fs.save(
        path!("/project/src/long.rs").as_ref(),
        &"zero\none\nother\nthree\n".into(),
        Default::default(),
    )
    .await
    .unwrap();
    cx.run_until_parked();
    let comments = records(&review, cx);
    assert!(comments[1].outdated);
    assert_eq!(comments[1].code, "2\nthree");
}

#[gpui::test]
async fn test_the_editor_has_the_focus_once_a_file_opens(cx: &mut TestAppContext) {
    let (_, workspace, cx) = open_project(cx).await;
    let review = open_review(&workspace, None, cx).await;
    let editor = rhs_editor(&review, cx);
    editor.update_in(cx, |editor, window, cx| {
        assert!(editor.focus_handle(cx).is_focused(window))
    });
}

#[gpui::test]
async fn test_commenting_on_a_deleted_file(cx: &mut TestAppContext) {
    let (fs, workspace, cx) = open_project(cx).await;
    fs.remove_file(
        path!("/project/lib/removed_line.rs").as_ref(),
        Default::default(),
    )
    .await
    .unwrap();
    cx.run_until_parked();
    let review = open_review(&workspace, None, cx).await;
    assert_eq!(selected_file(&review, cx), "lib/removed_line.rs");

    let editor = rhs_editor(&review, cx);
    select_row(&editor, 1..1, cx);
    write_comment("Still needed", cx);
    let comments = records(&review, cx);
    assert_eq!(comments.len(), 1);
    assert_eq!(comments[0].text, "Still needed");
    assert_eq!((comments[0].side, comments[0].rows()), (Side::Old, 1..=1));
    // The comment is right below the line it is about.
    review.update(cx, |review, cx| {
        let block = *review.comment_blocks.values().next().unwrap();
        editor.update(cx, |editor, cx| {
            assert_eq!(editor.row_for_block(block, cx).unwrap().0, 2)
        });
    });
}

#[gpui::test]
async fn test_a_comment_scrolls_into_view(cx: &mut TestAppContext) {
    let (fs, workspace, cx) = open_project(cx).await;
    let text = (0..200).map(|row| format!("{row}\n")).collect::<String>();
    fs.save(
        path!("/project/src/new.rs").as_ref(),
        &text.as_str().into(),
        Default::default(),
    )
    .await
    .unwrap();
    cx.run_until_parked();
    let review = open_review(&workspace, None, cx).await;
    cx.dispatch_action(PreviousFile);
    cx.dispatch_action(NextFile);
    cx.dispatch_action(NextFile);
    cx.run_until_parked();
    assert_eq!(selected_file(&review, cx), "src/new.rs");

    let editor = rhs_editor(&review, cx);
    let last_visible_row = editor.update_in(cx, |editor, window, cx| {
        let top = editor.snapshot(window, cx).scroll_position().y;
        (top + editor.visible_line_count().unwrap()) as u32 - 1
    });
    editor.update_in(cx, |editor, window, cx| {
        editor.change_selections(SelectionEffects::no_scroll(), window, cx, |selections| {
            let point = Point::new(last_visible_row, 0);
            selections.select_ranges([point..point])
        });
    });
    write_comment("Below", cx);
    assert_eq!(records(&review, cx)[0].text, "Below");

    // The label follows the lines.
    let position = |cx: &mut VisualTestContext| {
        review.read_with(cx, |review, _| review.comments[0].record.start_row)
    };
    assert_eq!(position(cx), last_visible_row);
    fs.save(
        path!("/project/src/new.rs").as_ref(),
        &format!("first\n{text}").as_str().into(),
        Default::default(),
    )
    .await
    .unwrap();
    cx.run_until_parked();
    assert_eq!(position(cx), last_visible_row + 1);
}

#[gpui::test]
async fn test_commenting_on_the_left_side(cx: &mut TestAppContext) {
    let (_, workspace, cx) = open_project(cx).await;
    let review = open_review(&workspace, None, cx).await;
    review.update_in(cx, |review, window, cx| {
        review
            .editor
            .update(cx, |editor, cx| editor.split(window, cx))
    });
    cx.run_until_parked();
    let left = review.read_with(cx, |review, cx| {
        review.editor.read(cx).lhs_editor().unwrap().clone()
    });

    for (row, text) in [(1, "removed"), (2, "unchanged")] {
        left.update_in(cx, |editor, window, cx| {
            editor.change_selections(Default::default(), window, cx, |selections| {
                selections.select_ranges([Point::new(row, 0)..Point::new(row, 0)])
            });
            editor.request_diff_review_for_selection(window, cx);
        });
        cx.run_until_parked();
        cx.simulate_input(text);
        cx.dispatch_action(SaveComment);
        cx.run_until_parked();
    }
    let comments = records(&review, cx);
    assert_eq!(
        comments
            .iter()
            .map(|comment| (comment.side, comment.rows(), comment.code.as_str()))
            .collect::<Vec<_>>(),
        [(Side::Old, 1..=1, "b"), (Side::New, 1..=1, "c")]
    );
}

#[cfg(unix)]
#[gpui::test]
async fn test_sending_comments_to_a_thread(cx: &mut TestAppContext) {
    use std::os::unix::fs::PermissionsExt as _;

    cx.executor().allow_parking();
    let dir = tempfile::tempdir().unwrap();
    let cli = dir.path().join("t3");
    let sent = dir.path().join("sent");
    std::fs::write(
        &cli,
        format!(
            "#!/bin/sh\n\
             if [ \"$2\" = show ]; then echo '{{\"thread\":{{\"title\":\"Cluster\"}}}}'; exit; fi\n\
             if [ -e '{0}.fail' ]; then echo 'no server' >&2; exit 1; fi\n\
             echo \"$@\" > '{0}'; cat >> '{0}'\n",
            sent.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o755)).unwrap();
    let thread = ThreadLink::find("thread-1".into(), cli.to_string_lossy().into_owned())
        .await
        .unwrap();
    assert_eq!(thread.name(), "Cluster");

    let (_, workspace, cx) = open_project(cx).await;
    let request = ReviewRequest {
        thread: Some(thread),
        ..Default::default()
    };
    let review = open_review(&workspace, Some(request), cx).await;
    write_comment("Why remove b?", cx);

    let wait_until_sent = async |cx: &mut VisualTestContext| {
        cx.dispatch_action(SendComments);
        review.condition(cx, |review, _| !review.is_sending).await;
    };
    // Nothing is lost when the message can't be sent.
    let fail = dir.path().join("sent.fail");
    std::fs::write(&fail, "").unwrap();
    wait_until_sent(cx).await;
    review.read_with(cx, |review, _| {
        assert_eq!(review.comments.len(), 1);
        assert_eq!(
            review.send_error.as_deref(),
            Some("the t3 command failed: no server")
        );
    });

    std::fs::remove_file(&fail).unwrap();
    wait_until_sent(cx).await;
    review.read_with(cx, |review, _| {
        assert_eq!(review.comments.len(), 0);
        assert_eq!(review.send_error, None);
    });
    assert_eq!(
        std::fs::read_to_string(&sent).unwrap(),
        "thread send thread-1 -\n\
         Review comments on `feature` (compared with `origin/main`) in `/project`:\n\n\
         1. `lib/removed_line.rs:2` (removed lines, numbered as in the base version)\n\
         ```rs\nb\n```\nWhy remove b?\n"
    );
}

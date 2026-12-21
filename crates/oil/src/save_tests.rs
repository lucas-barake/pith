use std::collections::HashSet;
use std::path::Path;

use fs::Fs as _;
use gpui::{Entity, Modifiers, TestAppContext, VisualTestContext};
use project::{FakeFs, Project};
use rand::{Rng as _, rngs::StdRng, seq::IndexedRandom as _};
use serde_json::json;
use util::path;
use workspace::{MultiWorkspace, Workspace};

use crate::Oil;
use crate::oil_tests::{click, drop_on, listing, oil, start_drag};
use crate::plan::Op;

type Ctx<'a> = (
    Entity<Workspace>,
    std::sync::Arc<FakeFs>,
    &'a mut VisualTestContext,
);

/// Opens the explorer at /root.
async fn open(tree: serde_json::Value, cx: &mut TestAppContext) -> Ctx<'_> {
    crate::oil_tests::init_test(cx);
    let fs = FakeFs::new(cx.executor());
    fs.insert_tree(path!("/root"), tree).await;
    let project = Project::test(fs.clone(), [path!("/root").as_ref()], cx).await;
    let window = cx.add_window(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
    let workspace = window
        .read_with(cx, |multi, _| multi.workspace().clone())
        .unwrap();
    let cx = VisualTestContext::from_window(window.into(), cx).into_mut();
    cx.run_until_parked();
    keys("-", cx);
    (workspace, fs, cx)
}

pub(crate) fn keys(keys: &str, cx: &mut VisualTestContext) {
    for key in keys.split_whitespace() {
        cx.simulate_keystrokes(key);
        cx.run_until_parked();
    }
}

fn save(cx: &mut VisualTestContext) {
    keys(": w enter", cx);
    if cx.has_pending_prompt() {
        cx.simulate_prompt_answer("Apply");
        cx.run_until_parked();
    }
}

async fn files(fs: &FakeFs) -> Vec<String> {
    let mut found = Vec::new();
    for path in fs.files() {
        if let Ok(relative) = path.strip_prefix(path!("/root")) {
            found.push(format!(
                "{}={}",
                relative.display(),
                fs.load(&path).await.unwrap()
            ));
        }
    }
    found.sort();
    found
}

#[gpui::test]
async fn test_trash_in_replaced_folder_hits_the_new_folder(cx: &mut TestAppContext) {
    let (_, fs, cx) = open(
        json!({"a": {"mod.rs": "A"}, "b": {"mod.rs": "B"}, "z": "Z"}),
        cx,
    )
    .await;
    keys("j enter d d - d d g g c c b / escape", cx);
    save(cx);
    assert_eq!(files(&fs).await, ["b/mod.rs=A", "z=Z"]);
}

#[gpui::test]
async fn test_unwrap_folder_of_same_name(cx: &mut TestAppContext) {
    let (_, fs, cx) = open(json!({"foo": {"foo": "F"}, "z": ""}), cx).await;
    keys("enter d d - P j d d", cx);
    save(cx);
    assert_eq!(files(&fs).await, ["foo=F", "z="]);
}

#[gpui::test]
async fn test_rescue_child_when_folder_name_reused(cx: &mut TestAppContext) {
    let (_, fs, cx) = open(json!({"foo": {"keep": "K"}, "z": "Z"}), cx).await;
    keys("enter d d - p", cx);
    keys("g g d d", cx);
    keys("G c c f o o escape", cx);
    save(cx);
    assert_eq!(files(&fs).await, ["foo=Z", "keep=K"]);
}

#[gpui::test]
async fn test_swap_inside_renamed_folder(cx: &mut TestAppContext) {
    let (_, fs, cx) = open(json!({"a": {"x": "X", "y": "Y"}}), cx).await;
    keys("enter c c y escape j c c x escape", cx);
    keys("- c c b / escape", cx);
    save(cx);
    assert_eq!(files(&fs).await, ["b/x=Y", "b/y=X"]);
}

#[gpui::test]
async fn test_new_file_in_renamed_folder(cx: &mut TestAppContext) {
    let (_, fs, cx) = open(json!({"a": {"x": "X"}}), cx).await;
    keys("enter o n e w escape - c c b / escape", cx);
    save(cx);
    assert_eq!(files(&fs).await, ["b/new=", "b/x=X"]);
}

#[gpui::test]
async fn test_new_file_in_swapped_folder(cx: &mut TestAppContext) {
    let (_, fs, cx) = open(json!({"a": {"x": "X"}, "b": {"y": "Y"}}), cx).await;
    keys("enter o n e w escape - c c b / escape j c c a / escape", cx);
    save(cx);
    assert_eq!(files(&fs).await, ["a/y=Y", "b/new=", "b/x=X"]);
}

#[gpui::test]
async fn test_paste_into_renamed_folder(cx: &mut TestAppContext) {
    let (_, fs, cx) = open(json!({"a": {"x": "X"}, "f": "F", "z": "Z"}), cx).await;
    keys("j d d g g enter p - c c b / escape", cx);
    save(cx);
    assert_eq!(files(&fs).await, ["b/f=F", "b/x=X", "z=Z"]);
}

#[gpui::test]
async fn test_move_into_folder_then_trash_it(cx: &mut TestAppContext) {
    let (_, fs, cx) = open(json!({"a": {"x": "X"}, "f": "F"}), cx).await;
    keys("j c c a / f escape g g d d", cx);
    save(cx);
    assert_eq!(files(&fs).await, ["a/f=F"]);
}

#[gpui::test]
async fn test_trash_child_then_parent(cx: &mut TestAppContext) {
    let (_, fs, cx) = open(json!({"a": {"x": "X"}, "f": "F"}), cx).await;
    keys("enter d d - d d o n e w escape", cx);
    save(cx);
    assert_eq!(files(&fs).await, ["f=F", "new="]);
}

#[gpui::test]
async fn test_copy_replaces_trashed(cx: &mut TestAppContext) {
    let (_, fs, cx) = open(json!({"a": "A", "b": "B"}), cx).await;
    keys("y y p c c b escape j d d", cx);
    save(cx);
    assert_eq!(files(&fs).await, ["a=A", "b=A"]);
}

#[gpui::test]
async fn test_copy_takes_name_of_renamed(cx: &mut TestAppContext) {
    let (_, fs, cx) = open(json!({"a": "A", "b": "B"}), cx).await;
    keys("y y p c c b escape j c c c escape", cx);
    save(cx);
    assert_eq!(files(&fs).await, ["a=A", "b=A", "c=B"]);
}

#[gpui::test]
async fn test_a_failed_save_changes_nothing(cx: &mut TestAppContext) {
    let (_, fs, cx) = open(json!({"a": "A", "b": "B"}), cx).await;
    keys("c c b escape j c c a escape", cx);
    fs.remove_file(Path::new(path!("/root/b")), Default::default())
        .await
        .unwrap();
    cx.run_until_parked();
    save(cx);
    let found = files(&fs).await;
    assert!(found == ["a=A"] || found == ["b=A"], "{found:?}");
}

#[gpui::test]
async fn test_sub_move_into_renamed_folder_order(cx: &mut TestAppContext) {
    let (_, fs, cx) = open(json!({"a": {"x": "X"}, "sub": {"f": "F"}}), cx).await;
    keys("j enter c c . . / b / f escape - g g c c b / escape", cx);
    save(cx);
    assert_eq!(files(&fs).await, ["b/f=F", "b/x=X"]);
}

#[gpui::test]
async fn test_line_above_a_renamed_entry(cx: &mut TestAppContext) {
    let (_, fs, cx) = open(json!({"a": "A", "b": "B"}), cx).await;
    keys("j c c r e n a m e d escape O n e w escape", cx);
    save(cx);
    assert_eq!(files(&fs).await, ["a=A", "new=", "renamed=B"]);
}

#[gpui::test]
async fn test_line_below_previous_of_renamed(cx: &mut TestAppContext) {
    let (_, fs, cx) = open(json!({"a": "A", "b": "B"}), cx).await;
    keys("j c c r e n a m e d escape k o n e w escape", cx);
    save(cx);
    assert_eq!(files(&fs).await, ["a=A", "new=", "renamed=B"]);
}

#[gpui::test]
async fn test_paste_above_a_renamed_entry(cx: &mut TestAppContext) {
    let (_, fs, cx) = open(json!({"a": "A", "b": "B", "c": "C", "d": "D"}), cx).await;
    keys("j c c r e n a m e d escape j d d k P", cx);
    save(cx);
    assert_eq!(files(&fs).await, ["a=A", "c=C", "d=D", "renamed=B"]);
}

#[gpui::test]
async fn test_new_file_in_emptied_folder(cx: &mut TestAppContext) {
    let (_, fs, cx) = open(json!({"old": "secret"}), cx).await;
    keys("cmd-backspace", cx);
    keys("cmd-n n e w enter", cx);
    save(cx);
    assert_eq!(files(&fs).await, ["new="]);
}

#[gpui::test]
async fn test_dd_then_i_in_emptied_folder(cx: &mut TestAppContext) {
    let (_, fs, cx) = open(json!({"old": "secret"}), cx).await;
    keys("d d i n e w escape", cx);
    save(cx);
    assert_eq!(files(&fs).await, ["new="]);
}

#[gpui::test]
async fn test_visual_paste_over(cx: &mut TestAppContext) {
    let (_, fs, cx) = open(json!({"s": {"x": "X"}, "f": "F"}), cx).await;
    keys("enter y y - j V p", cx);
    save(cx);
    assert_eq!(files(&fs).await, ["s/x=X", "x=X"]);
}

#[gpui::test]
async fn test_sort(cx: &mut TestAppContext) {
    let (_, fs, cx) = open(json!({"b": "B", "a": "A", "C": "C"}), cx).await;
    keys(": s o r t enter", cx);
    save(cx);
    assert_eq!(files(&fs).await, ["C=C", "a=A", "b=B"]);
}

#[gpui::test]
async fn test_move_line_up(cx: &mut TestAppContext) {
    let (_, fs, cx) = open(json!({"b": "B", "a": "A", "c": "C"}), cx).await;
    keys("j alt-up", cx);
    save(cx);
    assert_eq!(files(&fs).await, ["a=A", "b=B", "c=C"]);
}

#[gpui::test]
async fn test_cut_twice_same_name(cx: &mut TestAppContext) {
    let (_, fs, cx) = open(
        json!({"a": {"mod.rs": "A"}, "b": {"mod.rs": "B"}, "c": {}, "d": {}}),
        cx,
    )
    .await;
    keys("enter d d - j j enter p - k enter d d - j j enter p", cx);
    save(cx);
    assert_eq!(files(&fs).await, ["c/mod.rs=A", "d/mod.rs=B"]);
}

#[gpui::test]
async fn test_cut_twice_same_name_reverse(cx: &mut TestAppContext) {
    let (_, fs, cx) = open(
        json!({"a": {"mod.rs": "A"}, "b": {"mod.rs": "B"}, "c": {}, "d": {}}),
        cx,
    )
    .await;
    keys(
        "j enter d d - j enter p - g g enter d d - j j j enter p",
        cx,
    );
    save(cx);
    assert_eq!(files(&fs).await, ["c/mod.rs=B", "d/mod.rs=A"]);
}

#[gpui::test]
async fn test_yank_same_name_after_trash(cx: &mut TestAppContext) {
    let (_, fs, cx) = open(
        json!({"a": {"mod.rs": "A"}, "b": {"mod.rs": "B"}, "c": {}}),
        cx,
    )
    .await;
    keys("enter d d - j enter y y - j enter p", cx);
    save(cx);
    assert_eq!(files(&fs).await, ["b/mod.rs=B", "c/mod.rs=B"]);
}

#[gpui::test]
async fn test_yank_same_name(cx: &mut TestAppContext) {
    let (_, fs, cx) = open(
        json!({"a": {"mod.rs": "A"}, "b": {"mod.rs": "B"}, "c": {}}),
        cx,
    )
    .await;
    keys("enter y y - j enter - j enter p", cx);
    save(cx);
    assert_eq!(files(&fs).await, ["a/mod.rs=A", "b/mod.rs=B", "c/mod.rs=A"]);
}

#[gpui::test]
async fn test_yank_same_name_reverse(cx: &mut TestAppContext) {
    let (_, fs, cx) = open(
        json!({"a": {"mod.rs": "A"}, "b": {"mod.rs": "B"}, "c": {}}),
        cx,
    )
    .await;
    keys("enter - j enter y y - j enter p", cx);
    save(cx);
    assert_eq!(files(&fs).await, ["a/mod.rs=A", "b/mod.rs=B", "c/mod.rs=B"]);
}

#[gpui::test]
async fn test_typed_name_is_new_even_when_known_elsewhere(cx: &mut TestAppContext) {
    let (_, fs, cx) = open(json!({"a": {"mod.rs": "A"}, "c": {}}), cx).await;
    keys("enter - j enter i m o d . r s escape", cx);
    save(cx);
    assert_eq!(files(&fs).await, ["a/mod.rs=A", "c/mod.rs="]);
}

#[gpui::test]
async fn test_typed_folder_inside_its_namesake_is_new(cx: &mut TestAppContext) {
    let (_, fs, cx) = open(json!({"src": {"x": "X"}}), cx).await;
    keys("o s r c / s r c / escape", cx);
    save(cx);
    assert_eq!(files(&fs).await, ["src/x=X"]);
}

#[gpui::test]
async fn test_names_that_do_not_fit_a_line(cx: &mut TestAppContext) {
    let (_, fs, cx) = open(json!({"a\nb": "AB", "c": "C", "d": "D"}), cx).await;
    keys("G o n e w escape", cx);
    save(cx);
    assert_eq!(files(&fs).await, ["a\nb=AB", "c=C", "d=D", "new="]);
}

#[gpui::test]
async fn test_names_with_outer_space(cx: &mut TestAppContext) {
    let (_, fs, cx) = open(json!({"notes ": "N", "Icon\r": "I", "z": "Z"}), cx).await;
    keys("G o n e w escape", cx);
    save(cx);
    assert_eq!(files(&fs).await, ["Icon\r=I", "new=", "notes =N", "z=Z"]);
}

#[gpui::test]
async fn test_typing_is_refused_while_saving(cx: &mut TestAppContext) {
    let (w, fs, cx) = open(json!({"a": "A", "b": "B"}), cx).await;
    keys("c c x escape", cx);
    let oil = oil(&w, cx).unwrap();
    oil.update_in(cx, |oil: &mut Oil, window, cx| {
        oil.apply(false, window, cx);
        let editor = oil.active_dir().unwrap().editor.clone();
        editor.update(cx, |editor, cx| {
            assert!(editor.read_only(cx));
        });
    });
    cx.run_until_parked();
    keys("g g c c y escape", cx);
    save(cx);
    assert_eq!(files(&fs).await, ["x=A", "y=B"]);
}

#[gpui::test]
async fn test_undo_redo_paste_across(cx: &mut TestAppContext) {
    let (_, fs, cx) = open(json!({"s": {"x": "X"}, "f": "F"}), cx).await;
    keys("enter d d - p u ctrl-r c c q escape", cx);
    save(cx);
    assert_eq!(files(&fs).await, ["f=F", "q=X"]);
}

#[gpui::test]
async fn test_trash_last_then_rename_previous(cx: &mut TestAppContext) {
    let (_, fs, cx) = open(json!({"a": "A", "b": "B"}), cx).await;
    keys("j d d c c n e w escape", cx);
    save(cx);
    assert_eq!(files(&fs).await, ["new=A"]);
}

#[gpui::test]
async fn test_ciw_after_trashing_last(cx: &mut TestAppContext) {
    let (_, fs, cx) = open(json!({"a": "A", "b": "B"}), cx).await;
    keys("j d d c i w n e w escape", cx);
    save(cx);
    assert_eq!(files(&fs).await, ["new=A"]);
}

#[gpui::test]
async fn test_dd_middle_then_cc_next(cx: &mut TestAppContext) {
    let (_, fs, cx) = open(json!({"a": "A", "b": "B", "c": "C"}), cx).await;
    keys("j d d c c n e w escape", cx);
    save(cx);
    assert_eq!(files(&fs).await, ["a=A", "new=C"]);
}

#[gpui::test]
async fn test_rename_onto_hidden(cx: &mut TestAppContext) {
    let (_, fs, cx) = open(json!({"a": "A", ".b": "B"}), cx).await;
    keys("c c . b escape", cx);
    save(cx);
    assert_eq!(files(&fs).await, [".b=B", "a=A"]);
}

#[gpui::test]
async fn test_three_cycle(cx: &mut TestAppContext) {
    let (_, fs, cx) = open(json!({"a": "A", "b": "B", "c": "C"}), cx).await;
    keys("c c b escape j c c c escape j c c a escape", cx);
    save(cx);
    assert_eq!(files(&fs).await, ["a=C", "b=A", "c=B"]);
}

#[gpui::test]
async fn test_a_failed_save_keeps_the_edits(cx: &mut TestAppContext) {
    let (w, fs, cx) = open(json!({"s": {"x": "old"}, "x": "X", "y": "Y"}), cx).await;
    keys("j c c s / x escape j c c r e n a m e d escape", cx);
    save(cx);
    assert_eq!(files(&fs).await, ["s/x=old", "x=X", "y=Y"]);
    assert!(
        listing(&w, cx).1.contains("renamed"),
        "the edits are still there to correct"
    );
}

#[gpui::test]
async fn test_child_name_equals_folder_renamed(cx: &mut TestAppContext) {
    let (_, fs, cx) = open(json!({"foo": {"foo": "F"}, "z": "Z"}), cx).await;
    keys("enter d d - p k c c o l d / escape", cx);
    save(cx);
    assert_eq!(files(&fs).await, ["foo=F", "z=Z"]);
}

#[gpui::test]
async fn test_drag_the_duplicate(cx: &mut TestAppContext) {
    let (_, fs, cx) = open(json!({"s": {}, "f": "F"}), cx).await;
    keys("j cmd-d enter", cx);
    start_drag("OIL-ROW-2", cx);
    drop_on("OIL-ROW-0", cx);
    save(cx);
    assert_eq!(files(&fs).await, ["f=F", "s/f copy=F"]);
}

#[gpui::test]
async fn test_drag_original_and_duplicate(cx: &mut TestAppContext) {
    let (_, fs, cx) = open(json!({"s": {}, "f": "F"}), cx).await;
    keys("j cmd-d enter k V j", cx);
    start_drag("OIL-ROW-1", cx);
    drop_on("OIL-ROW-0", cx);
    save(cx);
    assert_eq!(files(&fs).await, ["s/f copy=F", "s/f=F"]);
}

#[gpui::test]
async fn test_drop_on_renamed_folder(cx: &mut TestAppContext) {
    let (_, fs, cx) = open(json!({"s": {"x": "X"}, "f": "F"}), cx).await;
    keys("c c t / escape", cx);
    start_drag("OIL-ROW-1", cx);
    drop_on("OIL-ROW-0", cx);
    save(cx);
    assert_eq!(files(&fs).await, ["t/f=F", "t/x=X"]);
}

#[gpui::test]
async fn test_drop_on_duplicated_folder(cx: &mut TestAppContext) {
    let (_, fs, cx) = open(json!({"s": {"x": "X"}, "f": "F"}), cx).await;
    keys("cmd-d enter", cx);
    start_drag("OIL-ROW-2", cx);
    drop_on("OIL-ROW-1", cx);
    save(cx);
    assert_eq!(files(&fs).await, ["s copy/f=F", "s copy/x=X", "s/x=X"]);
}

#[gpui::test]
async fn test_drag_in_then_trash_folder(cx: &mut TestAppContext) {
    let (_, fs, cx) = open(json!({"s": {"x": "X"}, "f": "F"}), cx).await;
    start_drag("OIL-ROW-1", cx);
    drop_on("OIL-ROW-0", cx);
    click("OIL-ROW-0", 1, Modifiers::none(), cx);
    keys("cmd-backspace", cx);
    save(cx);
    assert_eq!(files(&fs).await, ["s/f=F"]);
}

#[gpui::test]
async fn test_drag_then_open_line_above(cx: &mut TestAppContext) {
    let (_, fs, cx) = open(json!({"s": {}, "f": "F"}), cx).await;
    start_drag("OIL-ROW-1", cx);
    drop_on("OIL-ROW-0", cx);
    keys("O n e w escape", cx);
    save(cx);
    assert_eq!(files(&fs).await, ["new=", "s/f=F"]);
}

#[gpui::test]
async fn test_drag_after_trashing_last(cx: &mut TestAppContext) {
    let (_, fs, cx) = open(json!({"s": {}, "f": "F", "g": "G"}), cx).await;
    click("OIL-ROW-2", 1, Modifiers::none(), cx);
    keys("cmd-backspace", cx);
    start_drag("OIL-ROW-1", cx);
    drop_on("OIL-ROW-0", cx);
    save(cx);
    assert_eq!(files(&fs).await, ["s/f=F"]);
}

#[gpui::test]
async fn test_trash_last_then_f2(cx: &mut TestAppContext) {
    let (_, fs, cx) = open(json!({"s": {}, "f": "F", "g": "G"}), cx).await;
    click("OIL-ROW-2", 1, Modifiers::none(), cx);
    keys("cmd-backspace f2 n e w enter", cx);
    save(cx);
    assert_eq!(files(&fs).await, ["new=F"]);
}

#[gpui::test]
async fn test_drag_from_child_onto_renamed_parent_crumb(cx: &mut TestAppContext) {
    let (_, fs, cx) = open(json!({"s": {"d": {}, "x": "X"}, "f": "F"}), cx).await;
    keys("enter", cx);
    start_drag("OIL-ROW-1", cx);
    drop_on("OIL-ROW-0", cx);
    keys("- c c t / escape", cx);
    save(cx);
    assert_eq!(files(&fs).await, ["f=F", "t/d/x=X"]);
}

#[gpui::test]
async fn test_change_case_of_several_names(cx: &mut TestAppContext) {
    let (_, fs, cx) = open(json!({"Notes.txt": "N", "README": "R", "TODO": "T"}), cx).await;
    keys("V G g u", cx);
    save(cx);
    assert_eq!(files(&fs).await, ["notes.txt=N", "readme=R", "todo=T"]);
}

#[gpui::test]
async fn test_count_up_several_names(cx: &mut TestAppContext) {
    let (_, fs, cx) = open(json!({"1": "one", "2": "two", "3": "three"}), cx).await;
    keys("V G ctrl-a", cx);
    save(cx);
    assert_eq!(files(&fs).await, ["2=one", "3=two", "4=three"]);
}

#[gpui::test]
async fn test_replace_every_character(cx: &mut TestAppContext) {
    let (_, fs, cx) = open(json!({"a": "A", "bb": "B"}), cx).await;
    keys("V G r x", cx);
    save(cx);
    assert_eq!(files(&fs).await, ["x=A", "xx=B"]);
}

#[gpui::test]
async fn test_changed_name_that_matches_an_earlier_copy(cx: &mut TestAppContext) {
    let (_, fs, cx) = open(json!({"d": {"readme": "D"}, "README": "R"}), cx).await;
    keys("enter y y - G g u u", cx);
    save(cx);
    assert_eq!(files(&fs).await, ["d/readme=D", "readme=R"]);
}

#[gpui::test]
async fn test_paste_while_typing(cx: &mut TestAppContext) {
    let (_, fs, cx) = open(json!({"d": {}, "a": "A", "b": "B"}), cx).await;
    keys("j d d g g enter i cmd-v escape", cx);
    save(cx);
    assert_eq!(files(&fs).await, ["b=B", "d/a=A"]);
    keys("- G d d g g enter o ctrl-r \" escape", cx);
    save(cx);
    assert_eq!(files(&fs).await, ["d/a=A", "d/b=B"]);
}

#[gpui::test]
async fn test_paste_a_name_while_renaming(cx: &mut TestAppContext) {
    let (_, fs, cx) = open(json!({"a": "A", "b": "B"}), cx).await;
    keys("y i w j c i w ctrl-r 0 2 escape", cx);
    save(cx);
    assert_eq!(files(&fs).await, ["a2=B", "a=A"]);
}

#[gpui::test]
async fn test_paste_names_edited_elsewhere(cx: &mut TestAppContext) {
    let (_, fs, cx) = open(json!({"a": "A", "b": "B"}), cx).await;
    cx.write_to_clipboard(gpui::ClipboardItem::new_string("a1\nb1".into()));
    keys("V G p", cx);
    save(cx);
    assert_eq!(files(&fs).await, ["a1=A", "b1=B"]);
}

#[gpui::test]
async fn test_duplicated_line_is_a_copy(cx: &mut TestAppContext) {
    let (_, fs, cx) = open(json!({"a": "A", "b": "B"}), cx).await;
    keys("alt-shift-down A 2 escape", cx);
    save(cx);
    assert_eq!(files(&fs).await, ["a2=A", "a=A", "b=B"]);
}

#[gpui::test]
async fn test_blank_names(cx: &mut TestAppContext) {
    let (workspace, fs, cx) = open(json!({" ": "S", "d": {"\u{3000}": "W"}, "x": "X"}), cx).await;
    let is_unchanged = |cx: &mut VisualTestContext| {
        oil(&workspace, cx)
            .unwrap()
            .read_with(cx, |oil, _| oil.pending.as_ref().unwrap().is_empty())
    };
    assert!(is_unchanged(cx));
    keys("enter", cx);
    assert!(is_unchanged(cx));
    keys("- cmd-n n enter", cx);
    save(cx);
    assert_eq!(files(&fs).await, [" =S", "d/\u{3000}=W", "n=", "x=X"]);
}

#[gpui::test]
async fn test_paste_after_the_entry_was_trashed(cx: &mut TestAppContext) {
    let (workspace, fs, cx) = open(json!({"d": {}, "a": "A"}), cx).await;
    keys("G d d", cx);
    save(cx);
    keys("g g enter p", cx);
    save(cx);
    assert_eq!(files(&fs).await, Vec::<String>::new());
    let pending = oil(&workspace, cx)
        .unwrap()
        .read_with(cx, |oil, _| oil.pending.clone());
    assert!(!pending.unwrap().is_empty());
}

#[gpui::test]
async fn test_a_save_below_a_file_keeps_the_edits(cx: &mut TestAppContext) {
    let (workspace, fs, cx) = open(json!({"a": "A", "m": "M", "q": "Q"}), cx).await;
    keys("y y p c c m / x escape G c c q 2 escape", cx);
    save(cx);
    assert_eq!(files(&fs).await, ["a=A", "m=M", "q=Q"]);
    assert_eq!(listing(&workspace, cx).1, "a\nm/x\nm\nq2 |");
}

#[gpui::test]
async fn test_type_a_name_after_emptying_it(cx: &mut TestAppContext) {
    let (_, fs, cx) = open(json!({"a": "A", "foo": "F", "s": "S", "z": "Z"}), cx).await;
    keys("x i q escape j d i w i n e w escape j D A t escape j 0 d $ i o l d escape", cx);
    save(cx);
    assert_eq!(files(&fs).await, ["new=F", "old=Z", "q=A", "t=S"]);
}

#[gpui::test]
async fn test_type_a_name_after_emptying_the_only_one(cx: &mut TestAppContext) {
    let (_, fs, cx) = open(json!({"foo": "F"}), cx).await;
    keys("D i n e w escape", cx);
    save(cx);
    assert_eq!(files(&fs).await, ["new=F"]);
    keys("cmd-backspace i x escape", cx);
    save(cx);
    assert_eq!(files(&fs).await, ["x="]);
}

#[gpui::test]
async fn test_rename_after_emptying_the_name(cx: &mut TestAppContext) {
    let (_, fs, cx) = open(json!({"a": "1", "b": "2"}), cx).await;
    keys("x f2 c enter", cx);
    save(cx);
    assert_eq!(files(&fs).await, ["b=2", "c=1"]);
}

#[gpui::test]
async fn test_clearing_a_name_while_renaming_keeps_it(cx: &mut TestAppContext) {
    let (workspace, _, cx) = open(json!({"d": {}, "foo.rs": "F"}), cx).await;
    keys("G f2 cmd-backspace cmd-delete enter", cx);
    assert_eq!(listing(&workspace, cx).1, "d/\nfoo.rs |");
    let pending = oil(&workspace, cx).unwrap().read_with(cx, |oil, _| oil.pending.clone());
    assert_eq!(pending, Ok(Vec::new()));
}

#[gpui::test]
async fn test_duplicate_upwards_then_rename(cx: &mut TestAppContext) {
    let (_, fs, cx) = open(json!({"aa": "A", "b": "B", "ccccc": "C"}), cx).await;
    keys("j alt-shift-up c w n escape", cx);
    save(cx);
    keys("G $ alt-shift-up c w m escape", cx);
    save(cx);
    let after = files(&fs).await;
    assert_eq!(after.len(), 5, "{after:?}");
    for file in ["aa=A", "b=B", "ccccc=C", "n=B"] {
        assert!(after.contains(&file.to_string()), "{after:?}");
    }
}

const EDITS: &[&str] = &[
    "j",
    "j",
    "k",
    "g g",
    "G",
    "enter",
    "enter",
    "-",
    "d d",
    "d d",
    "y y",
    "p",
    "p",
    "P",
    "u",
    "ctrl-r",
    "d d p",
    "V j d",
    "V j y",
    "V p",
    "V j p",
    "c c NAME escape",
    "c c NAME / escape",
    "o NAME escape",
    "O NAME escape",
    "o NAME / escape",
    "I NAME escape",
    "c i w NAME escape",
    "A NAME escape",
    "D",
    "x",
    "J",
    "2 d d",
    "alt-up",
    "cmd-backspace",
    ".",
    "cmd-d enter",
    "f2 NAME enter",
    "cmd-n NAME enter",
    "cmd-shift-n NAME enter",
    ": s o r t enter",
    "\" a y y",
    "\" a d d",
    "\" shift-a d d",
    "\" a p",
    "V j g shift-u",
    "V j ctrl-a",
    "V j r NAME",
    "alt-shift-down",
    "alt-shift-up",
    "D i NAME escape",
    "x i NAME escape",
    "o cmd-v escape",
    "c i w ctrl-r 0 escape",
];

/// Types a random edit, unless it needs an entry and the cursor is not on one, where enter would
/// open a file and leave the explorer.
fn random_edit(
    workspace: &Entity<Workspace>,
    rng: &mut StdRng,
    cx: &mut VisualTestContext,
) -> Option<String> {
    let name = ["a", "b", "m", "n", "q"].choose(rng)?;
    let edit = EDITS.choose(rng)?.replace("NAME", name);
    let (is_dir, is_entry) = oil(workspace, cx)?.update(cx, |oil, cx| {
        let view = oil.active_dir()?;
        let source = view.source(view.cursor_row(cx));
        Some((source.is_some_and(|source| source.is_dir), source.is_some()))
    })?;
    let applies = match edit.split(' ').next()? {
        "enter" => is_dir,
        "cmd-d" | "f2" => is_entry,
        _ => true,
    };
    applies.then(|| keys(&edit, cx)).map(|()| edit)
}

/// Files anywhere on the disk, as edits can climb out of the project.
async fn all_files(fs: &FakeFs) -> Vec<String> {
    let mut found = Vec::new();
    for path in fs.files() {
        found.push(format!(
            "{}={}",
            path.display(),
            fs.load(&path).await.unwrap()
        ));
    }
    found
}

/// Whatever is typed, a save either does what it announced or nothing at all. A file is only
/// gone when an operation trashed it or a folder it was still in.
#[gpui::test(iterations = 40)]
async fn test_random_edits_never_lose_a_file(cx: &mut TestAppContext, mut rng: StdRng) {
    let (workspace, fs, cx) = open(
        json!({
            "a": {"m": "1", "n": "2", "b": {"m": "3"}},
            "b": {"m": "4", "a": "5"},
            "m": "6",
            "n": "7",
        }),
        cx,
    )
    .await;
    let mut script = Vec::new();
    for _ in 0..rng.random_range(1..25) {
        script.extend(random_edit(&workspace, &mut rng, cx));
    }

    let before = all_files(&fs).await;
    let oil = oil(&workspace, cx).unwrap();
    let pending = oil.read_with(cx, |oil, _| oil.pending.clone());
    save(cx);
    let after = all_files(&fs).await;
    let context = format!("{script:?}\n{pending:#?}\nbefore {before:?}\nafter {after:?}");

    let saved = oil.read_with(
        cx,
        |oil, _| matches!(&oil.pending, Ok(ops) if ops.is_empty()),
    );
    let Ok(ops) = pending.as_ref().map_err(|_| ()) else {
        assert_eq!(before, after, "{context}");
        return;
    };
    if !saved {
        assert_eq!(before, after, "a failed save changed something: {context}");
        return;
    }
    assert!(
        !after.iter().any(|file| file.contains(".oil-")),
        "{context}"
    );
    let contents = |files: &[String]| {
        files
            .iter()
            .filter_map(|file| Some(file.split_once('=')?.1.to_string()))
            .filter(|content| !content.is_empty())
            .collect::<HashSet<_>>()
    };
    let left = contents(&after);
    for file in &before {
        let (path, content) = file.split_once('=').unwrap();
        let path = Path::new(path).to_path_buf();
        let closest = ops
            .iter()
            .filter_map(|op| match op {
                Op::Delete { path, .. } => Some((path, true)),
                Op::Move { from, .. } => Some((from, false)),
                _ => None,
            })
            .filter(|(from, _)| path.starts_with(from))
            .max_by_key(|(from, _)| from.components().count());
        let is_trashed = closest.is_some_and(|(_, is_trashed)| is_trashed);
        assert!(
            is_trashed || left.contains(content),
            "lost {file}: {context}"
        );
        // What stays has to be exactly where the plan puts it.
        if let Some(place) = crate::plan::final_path(ops, &path) {
            let place = place.display();
            assert!(
                after.contains(&format!("{place}={content}")),
                "{file} is not at {place}: {context}"
            );
        }
    }
}

/// Undoing every edit of a folder leaves nothing to save, and redoing them asks for the same
/// changes again.
#[gpui::test(iterations = 40)]
async fn test_undo_and_redo_restore_what_lines_stand_for(cx: &mut TestAppContext, mut rng: StdRng) {
    let (workspace, _fs, cx) = open(json!({"a": "1", "b": "2", "m": "3", "n": "4"}), cx).await;
    let oil = oil(&workspace, cx).unwrap();
    let mut script = Vec::new();
    for _ in 0..rng.random_range(1..12) {
        script.extend(random_edit(&workspace, &mut rng, cx));
        if listing(&workspace, cx).0 != path!("/root") {
            return;
        }
    }
    let edited = oil.read_with(cx, |oil, _| oil.pending.clone());
    let text = listing(&workspace, cx).1.replace(" |", "");
    keys(&"u ".repeat(80), cx);
    assert_eq!(
        oil.read_with(cx, |oil, _| oil.pending.clone()),
        Ok(vec![]),
        "{script:?}"
    );
    keys(&"ctrl-r ".repeat(80), cx);
    if listing(&workspace, cx).1.replace(" |", "") == text {
        assert_eq!(
            oil.read_with(cx, |oil, _| oil.pending.clone()),
            edited,
            "{script:?}"
        );
    }
}

use editor::Editor;
use gpui::{App, Context, Global, Pixels, Window};
use settings::Settings as _;
use theme_settings::{ThemeSettings, record_mode_scale, set_record_mode_scale};
use workspace::Workspace;
use zed_actions::ToggleRecordMode;

/// 28 whole lines, with room for the rounding of line heights.
const VISIBLE_LINES: f32 = 28.4;

/// The height of the bars around a full height editor when record mode is off.
struct BarsHeight(Pixels);

impl Global for BarsHeight {}

pub(super) fn register(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    workspace.register_action(|workspace, _: &ToggleRecordMode, window, cx| {
        if record_mode_scale(cx).is_some() {
            set_record_mode_scale(None, cx);
        } else {
            let bars_height = bars_height(workspace, window, cx);
            cx.set_global(BarsHeight(bars_height));
            fit(window, cx);
        }
    });
    cx.observe_window_bounds(window, |_, window, cx| {
        if record_mode_scale(cx).is_some() && window.is_fullscreen() {
            fit(window, cx);
        }
    })
    .detach();
}

fn bars_height(workspace: &Workspace, window: &Window, cx: &App) -> Pixels {
    let editor_top = workspace
        .panes()
        .iter()
        .filter_map(|pane| {
            let editor = pane.read(cx).active_item()?.act_as::<Editor>(cx)?;
            Some(editor.read(cx).last_bounds()?.top())
        })
        .reduce(Pixels::min)
        .unwrap_or(workspace.bounds().top());
    editor_top + window.viewport_size().height - workspace.bounds().bottom()
}

/// Scales the interface so that a full height editor shows `VISIBLE_LINES` in fullscreen. The bars
/// grow by the same scale as the code.
fn fit(window: &Window, cx: &mut App) {
    let screen_height = if window.is_fullscreen() {
        window.viewport_size().height
    } else {
        window
            .display(cx)
            .map_or(window.viewport_size().height, |display| {
                display.bounds().size.height
            })
    };
    let theme = ThemeSettings::get_global(cx);
    let line_height =
        theme.buffer_font_size(cx) * theme.line_height() / record_mode_scale(cx).unwrap_or(1.);
    let bars = cx.global::<BarsHeight>().0;
    let scale = screen_height / (line_height * VISIBLE_LINES + bars);
    set_record_mode_scale(Some(scale), cx);
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{TestAppContext, VisualTestContext, px, size};
    use project::Project;
    use serde_json::json;
    use util::path;
    use workspace::{MultiWorkspace, OpenOptions};

    #[gpui::test]
    async fn test_record_mode_shows_28_lines_and_returns(cx: &mut TestAppContext) {
        let app_state = crate::zed::tests::init_test(cx);
        app_state
            .fs
            .as_fake()
            .insert_tree(path!("/root"), json!({"a.ts": "line\n".repeat(200)}))
            .await;
        let project = Project::test(app_state.fs.clone(), [path!("/root").as_ref()], cx).await;
        let window = cx.add_window(|window, cx| MultiWorkspace::test_new(project, window, cx));
        let workspace = window
            .read_with(cx, |multi, _| multi.workspace().clone())
            .unwrap();
        let cx = &mut VisualTestContext::from_window(window.into(), cx);
        let editor = workspace
            .update_in(cx, |workspace, window, cx| {
                workspace.open_abs_path(
                    path!("/root/a.ts").into(),
                    OpenOptions::default(),
                    window,
                    cx,
                )
            })
            .await
            .unwrap()
            .downcast::<Editor>()
            .unwrap();
        cx.update(|window, _| window.toggle_fullscreen());

        for height in [900., 1117., 1440.] {
            cx.simulate_resize(size(px(height * 1.6), px(height)));
            cx.run_until_parked();
            let sizes = |cx: &mut VisualTestContext| {
                cx.update(|window, cx| {
                    let theme = ThemeSettings::get_global(cx);
                    (theme.buffer_font_size(cx), window.rem_size())
                })
            };
            let lines = |cx: &mut VisualTestContext| {
                editor.update(cx, |editor, _| editor.visible_line_count().unwrap().floor())
            };
            let before = (sizes(cx), lines(cx));

            cx.dispatch_action(ToggleRecordMode);
            cx.run_until_parked();
            assert_eq!(lines(cx), 28., "at a height of {height}");
            let ((code, interface), _) = before;
            let (recorded_code, recorded_interface) = sizes(cx);
            assert!(recorded_code > code);
            assert!((recorded_code / code - recorded_interface / interface).abs() < 0.001);

            cx.dispatch_action(ToggleRecordMode);
            cx.run_until_parked();
            assert_eq!((sizes(cx), lines(cx)), before);
        }

        // Entering fullscreen while recording fits the lines to the new height.
        cx.dispatch_action(ToggleRecordMode);
        cx.simulate_resize(size(px(1600.), px(1000.)));
        cx.run_until_parked();
        assert_eq!(lines_of(&editor, cx), 28.);
    }

    fn lines_of(editor: &gpui::Entity<Editor>, cx: &mut VisualTestContext) -> f64 {
        editor.update(cx, |editor, _| editor.visible_line_count().unwrap().floor())
    }
}

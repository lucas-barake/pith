use gpui::{
    App, Context, Empty, EventEmitter, FontWeight, IntoElement, ParentElement, Render,
    SharedString, Window,
};
use settings::Settings;
use ui::{Tooltip, prelude::*};
use util::paths::PathStyle;

use crate::{
    HideStatusItem, StatusItemView, item::ItemHandle, workspace_settings::StatusBarSettings,
};

pub struct ActiveFileName {
    project_path: Option<SharedString>,
    full_path: Option<SharedString>,
}

impl ActiveFileName {
    pub fn new() -> Self {
        Self {
            project_path: None,
            full_path: None,
        }
    }
}

impl Render for ActiveFileName {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !StatusBarSettings::get_global(cx).show_active_file {
            return Empty.into_any_element();
        }

        let Some(project_path) = self.project_path.clone() else {
            return Empty.into_any_element();
        };

        let tooltip_text = self
            .full_path
            .clone()
            .unwrap_or_else(|| project_path.clone());

        let (directory, file_name) =
            match project_path.rsplit_once(PathStyle::local().primary_separator()) {
                Some((directory, file_name)) => (
                    Some(format!(
                        "{directory}{}",
                        PathStyle::local().primary_separator()
                    )),
                    file_name.to_string(),
                ),
                None => (None, project_path.to_string()),
            };

        h_flex()
            .id("active-file-name")
            .min_w_0()
            .children(directory.map(|directory| {
                Label::new(directory)
                    .size(LabelSize::Small)
                    .color(Color::Muted)
                    .truncate()
            }))
            .child(
                Label::new(file_name)
                    .size(LabelSize::Small)
                    .weight(FontWeight::MEDIUM),
            )
            .tooltip(Tooltip::text(tooltip_text))
            .into_any_element()
    }
}

impl EventEmitter<crate::ToolbarItemEvent> for ActiveFileName {}

impl StatusItemView for ActiveFileName {
    fn set_active_pane_item(
        &mut self,
        active_pane_item: Option<&dyn ItemHandle>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(item) = active_pane_item {
            self.project_path = item
                .project_path(cx)
                .map(|path| path.path.display(PathStyle::local()).into_owned().into());
            self.full_path = item.tab_tooltip_text(cx);
        } else {
            self.project_path = None;
            self.full_path = None;
        }
        cx.notify();
    }

    fn hide_setting(&self, _: &App) -> Option<HideStatusItem> {
        Some(HideStatusItem::new(|settings| {
            settings.status_bar.get_or_insert_default().show_active_file = Some(false);
        }))
    }
}

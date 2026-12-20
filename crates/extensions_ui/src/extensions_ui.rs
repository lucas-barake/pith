mod components;

use std::{any::TypeId, ops::Range, sync::Arc};

use cloud_api_types::ExtensionProvides;
use command_palette_hooks::CommandPaletteFilter;
use editor::{Editor, EditorElement, EditorStyle};
use extension_host::{ExtensionIndexEntry, ExtensionManifest, ExtensionStore, GitExtensionSource};
use fuzzy::{StringMatch, StringMatchCandidate, match_strings};
use git::{GitHostingProviderRegistry, parse_git_remote_url};
use gpui::{
    Action, App, Context, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable,
    InteractiveElement, KeyContext, ParentElement, Render, Styled, Task, TextStyle,
    UniformListScrollHandle, WeakEntity, Window, actions, point, uniform_list,
};

use picker::{Picker, PickerDelegate};
use project::DirectoryLister;

use schemars::JsonSchema;
use serde::Deserialize;
use settings::Settings;
use strum::IntoEnumIterator as _;
use theme_settings::ThemeSettings;
use ui::{
    Banner, CommonAnimationExt, ListItem, ListItemSpacing, ScrollableHandle, WithScrollbar,
    prelude::*,
};
use util::ResultExt;
use workspace::{
    ModalView, OpenPathPromptMode, Workspace,
    item::{Item, ItemEvent},
    workspace_error::{ErrorAction, ErrorSeverity, WorkspaceError},
};
use zed_actions::ExtensionCategoryFilter;

use crate::components::{ExtensionCard, extension_provides_label};

actions!(
    zed,
    [
        /// Installs an extension from a local directory for development.
        InstallDevExtension,
        /// Installs an extension from a public git repository, given its
        /// http(s) URL and optionally a branch or tag after `#`.
        InstallExtensionFromGitUrl,
        /// Pulls and rebuilds every extension installed from a git URL.
        UpdateGitExtensions,
    ]
);

/// Rebuilds an installed dev extension.
#[derive(Clone, Debug, Default, PartialEq, Deserialize, JsonSchema, gpui::Action)]
#[action(namespace = zed)]
#[serde(deny_unknown_fields)]
pub struct RebuildDevExtension {
    /// The ID of the dev extension to rebuild.
    ///
    /// Default: opens a picker if multiple dev extensions are installed.
    #[serde(default)]
    pub extension_id: Option<String>,
}

#[derive(Default)]
struct DevExtensionNotInstalledError {
    extension_id: Option<SharedString>,
}

impl WorkspaceError for DevExtensionNotInstalledError {
    fn primary_message(&self) -> SharedString {
        match &self.extension_id {
            Some(extension_id) => {
                format!("Dev extension '{extension_id}' is not installed.").into()
            }
            None => "No dev extensions are installed.".into(),
        }
    }

    fn primary_action(&self) -> ErrorAction {
        ErrorAction::new("Install Dev Extension", InstallDevExtension)
    }

    fn severity(&self) -> ErrorSeverity {
        ErrorSeverity::Warning
    }
}

fn update_action_visibility(store: &Entity<ExtensionStore>, cx: &mut App) {
    let store = store.read(cx);
    let has_dev_extensions = store.dev_extensions().next().is_some();
    let has_git_extensions = store.git_extensions().next().is_some();
    CommandPaletteFilter::update_global(cx, |filter, _cx| {
        for (action, visible) in [
            (TypeId::of::<RebuildDevExtension>(), has_dev_extensions),
            (TypeId::of::<UpdateGitExtensions>(), has_git_extensions),
        ] {
            if visible {
                filter.show_action_types(&[action]);
            } else {
                filter.hide_action_types(&[action]);
            }
        }
    });
}

pub fn init(cx: &mut App) {
    let store = ExtensionStore::global(cx);
    update_action_visibility(&store, cx);
    cx.observe(&store, |store, cx| {
        update_action_visibility(&store, cx);
    })
    .detach();

    cx.observe_new(move |workspace: &mut Workspace, window, _cx| {
        if window.is_none() {
            return;
        }
        workspace
            .register_action(
                move |workspace, action: &zed_actions::Extensions, window, cx| {
                    let provides_filter = action.category_filter.map(|category| match category {
                        ExtensionCategoryFilter::Themes => ExtensionProvides::Themes,
                        ExtensionCategoryFilter::IconThemes => ExtensionProvides::IconThemes,
                        ExtensionCategoryFilter::Languages => ExtensionProvides::Languages,
                        ExtensionCategoryFilter::Grammars => ExtensionProvides::Grammars,
                        ExtensionCategoryFilter::LanguageServers => {
                            ExtensionProvides::LanguageServers
                        }
                        ExtensionCategoryFilter::ContextServers => {
                            ExtensionProvides::ContextServers
                        }
                        ExtensionCategoryFilter::Snippets => ExtensionProvides::Snippets,
                        ExtensionCategoryFilter::DebugAdapters => ExtensionProvides::DebugAdapters,
                    });

                    let existing = workspace
                        .active_pane()
                        .read(cx)
                        .items()
                        .find_map(|item| item.downcast::<ExtensionsPage>());

                    if let Some(existing) = existing {
                        existing.update(cx, |extensions_page, cx| {
                            if provides_filter.is_some() {
                                extensions_page.change_provides_filter(provides_filter, cx);
                            }
                            if let Some(id) = action.id.as_ref() {
                                extensions_page.focus_extension(id, window, cx);
                            }
                        });

                        workspace.activate_item(&existing, true, true, window, cx);
                    } else {
                        let extensions_page = ExtensionsPage::new(
                            workspace,
                            provides_filter,
                            action.id.as_deref(),
                            window,
                            cx,
                        );
                        workspace.add_item_to_active_pane(
                            Box::new(extensions_page),
                            None,
                            true,
                            window,
                            cx,
                        )
                    }
                },
            )
            .register_action(move |workspace, _: &InstallDevExtension, window, cx| {
                let store = ExtensionStore::global(cx);
                let prompt = workspace.prompt_for_open_path(
                    gpui::PathPromptOptions {
                        files: false,
                        directories: true,
                        multiple: false,
                        prompt: None,
                    },
                    DirectoryLister::Local(
                        workspace.project().clone(),
                        workspace.app_state().fs.clone(),
                    ),
                    OpenPathPromptMode::SelectPath,
                    window,
                    cx,
                );

                let workspace_handle = cx.entity().downgrade();
                window
                    .spawn(cx, async move |cx| {
                        let extension_path = match prompt.await.map_err(anyhow::Error::from) {
                            Ok(Some(mut result)) => result.paths.pop()?,
                            Ok(None) => return None,
                            Err(err) => {
                                workspace_handle
                                    .update(cx, |workspace, cx| {
                                        workspace.show_error(
                                            workspace::workspace_error::PortalError::new(
                                                err.to_string(),
                                            ),
                                            cx,
                                        );
                                    })
                                    .ok();
                                return None;
                            }
                        };

                        let install_task = store.update(cx, |store, cx| {
                            store.install_dev_extension(extension_path, cx)
                        });

                        match install_task.await {
                            Ok(_) => {}
                            Err(err) => {
                                log::error!("Failed to install dev extension: {:?}", err);
                                workspace_handle
                                    .update(cx, |workspace, cx| {
                                        // NOTE: using `anyhow::context` here ends up not printing
                                        // the error
                                        workspace.show_error(
                                            format!("Failed to install dev extension: {}", err),
                                            cx,
                                        );
                                    })
                                    .ok();
                            }
                        }

                        Some(())
                    })
                    .detach();
            })
            .register_action(|workspace, _: &InstallExtensionFromGitUrl, window, cx| {
                let workspace_handle = cx.entity().downgrade();
                workspace.toggle_modal(window, cx, |window, cx| {
                    InstallExtensionFromGitModal::new(workspace_handle, window, cx)
                });
            })
            .register_action(|_, _: &UpdateGitExtensions, _, cx| {
                let store = ExtensionStore::global(cx);
                let extension_ids = store
                    .read(cx)
                    .git_extensions()
                    .map(|manifest| manifest.id.clone())
                    .collect::<Vec<_>>();
                for extension_id in extension_ids {
                    let update = store.update(cx, |store, cx| {
                        store.update_git_extension(extension_id.clone(), cx)
                    });
                    cx.spawn(async move |workspace, cx| {
                        if let Err(err) = update.await {
                            log::error!("Failed to update extension {extension_id}: {err:?}");
                            workspace
                                .update(cx, |workspace, cx| {
                                    workspace.show_error(
                                        format!("Failed to update extension {extension_id}: {err}"),
                                        cx,
                                    );
                                })
                                .ok();
                        }
                    })
                    .detach();
                }
            })
            .register_action(move |workspace, action: &RebuildDevExtension, window, cx| {
                if let Some(target_id) = action.extension_id.as_deref() {
                    let extension_id = ExtensionStore::global(cx)
                        .read(cx)
                        .dev_extensions()
                        .find_map(|m| {
                            if m.id.as_ref() == target_id {
                                Some(m.id.clone())
                            } else {
                                None
                            }
                        });
                    if let Some(extension_id) = extension_id {
                        ExtensionStore::global(cx).update(cx, |store, cx| {
                            store.rebuild_dev_extension(extension_id, cx);
                        });
                    } else {
                        workspace.show_error(
                            DevExtensionNotInstalledError {
                                extension_id: Some(SharedString::from(target_id)),
                            },
                            cx,
                        );
                    }
                    return;
                }

                let dev_extensions = ExtensionStore::global(cx)
                    .read(cx)
                    .dev_extensions()
                    .cloned()
                    .collect::<Vec<_>>();

                match dev_extensions.len() {
                    0 => {
                        workspace.show_error(DevExtensionNotInstalledError::default(), cx);
                    }
                    1 => {
                        let extension_id = dev_extensions[0].id.clone();
                        ExtensionStore::global(cx).update(cx, |store, cx| {
                            store.rebuild_dev_extension(extension_id, cx);
                        });
                    }
                    _ => {
                        workspace.toggle_modal(window, cx, |window, cx| {
                            let delegate = DevExtensionRebuildPickerDelegate::new(dev_extensions);
                            Picker::uniform_list(delegate, window, cx)
                        });
                    }
                }
            });
    })
    .detach();
}

pub struct ExtensionsPage {
    extension_store: Entity<ExtensionStore>,
    provider_registry: Arc<GitHostingProviderRegistry>,
    list: UniformListScrollHandle,
    /// Installed extensions matching the current search.
    search_results: Vec<ExtensionIndexEntry>,
    /// Indices into `search_results` that pass the provides filter.
    displayed_extensions: Vec<usize>,
    query_editor: Entity<Editor>,
    provides_filter: Option<ExtensionProvides>,
    _subscriptions: [gpui::Subscription; 2],
    search_task: Option<Task<()>>,
}

impl ExtensionsPage {
    pub fn new(
        workspace: &Workspace,
        provides_filter: Option<ExtensionProvides>,
        focus_extension_id: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) -> Entity<Self> {
        cx.new(|cx| {
            let extension_store = ExtensionStore::global(cx);
            let workspace_handle = workspace.weak_handle();
            let subscriptions = [
                cx.observe(&extension_store, |_: &mut Self, _, cx| cx.notify()),
                cx.subscribe_in(
                    &extension_store,
                    window,
                    move |this, _, event, window, cx| match event {
                        extension_host::Event::ExtensionsUpdated => this.update_search_results(cx),
                        extension_host::Event::ExtensionInstalled(extension_id) => this
                            .on_extension_installed(
                                workspace_handle.clone(),
                                extension_id,
                                window,
                                cx,
                            ),
                        _ => {}
                    },
                ),
            ];

            let query_editor = cx.new(|cx| {
                let mut input = Editor::single_line(window, cx);
                input.set_placeholder_text("Search installed extensions...", window, cx);
                if let Some(id) = focus_extension_id {
                    input.set_text(format!("id:{id}"), window, cx);
                }
                input
            });
            cx.subscribe(&query_editor, Self::on_query_change).detach();

            let mut this = Self {
                extension_store,
                provider_registry: GitHostingProviderRegistry::default_global(cx),
                list: UniformListScrollHandle::new(),
                search_results: Vec::new(),
                displayed_extensions: Vec::new(),
                provides_filter,
                search_task: None,
                _subscriptions: subscriptions,
                query_editor,
            };
            this.update_search_results(cx);
            this
        })
    }

    fn get_repository_icon(&self, repository_url: &str) -> IconName {
        parse_git_remote_url(Arc::clone(&self.provider_registry), repository_url)
            .map(|(provider, _)| ui::git_hosting_provider_icon(provider.name().as_str()))
            .unwrap_or(IconName::Link)
    }

    fn on_extension_installed(
        &mut self,
        workspace: WeakEntity<Workspace>,
        extension_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let extension_store = self.extension_store.read(cx);
        let themes = extension_store
            .extension_themes(extension_id)
            .map(|name| name.to_string())
            .collect::<Vec<_>>();
        if !themes.is_empty() {
            workspace
                .update(cx, |_workspace, cx| {
                    window.dispatch_action(
                        zed_actions::theme_selector::Toggle {
                            themes_filter: Some(themes),
                        }
                        .boxed_clone(),
                        cx,
                    );
                })
                .ok();
            return;
        }

        let icon_themes = extension_store
            .extension_icon_themes(extension_id)
            .map(|name| name.to_string())
            .collect::<Vec<_>>();
        if !icon_themes.is_empty() {
            workspace
                .update(cx, |_workspace, cx| {
                    window.dispatch_action(
                        zed_actions::icon_theme_selector::Toggle {
                            themes_filter: Some(icon_themes),
                        }
                        .boxed_clone(),
                        cx,
                    );
                })
                .ok();
        }
    }

    fn update_search_results(&mut self, cx: &mut Context<Self>) {
        let search = self.search_query(cx);
        let mut installed_extensions = self
            .extension_store
            .read(cx)
            .installed_extensions()
            .values()
            .cloned()
            .collect::<Vec<_>>();

        self.search_task = Some(cx.spawn(async move |this, cx| {
            let results = match search.as_deref() {
                None => {
                    installed_extensions
                        .sort_by_cached_key(|extension| extension.manifest.name.to_lowercase());
                    installed_extensions
                }
                Some(search) => {
                    if let Some(extension_id) = search.strip_prefix("id:") {
                        installed_extensions
                            .into_iter()
                            .filter(|extension| extension.manifest.id.as_ref() == extension_id)
                            .collect()
                    } else {
                        let match_candidates = installed_extensions
                            .iter()
                            .enumerate()
                            .map(|(index, extension)| {
                                StringMatchCandidate::new(index, &extension.manifest.name)
                            })
                            .collect::<Vec<_>>();
                        let matches = match_strings(
                            &match_candidates,
                            search,
                            false,
                            true,
                            match_candidates.len(),
                            &Default::default(),
                            cx.background_executor().clone(),
                        )
                        .await;
                        matches
                            .into_iter()
                            .filter_map(|matched| {
                                installed_extensions.get(matched.candidate_id).cloned()
                            })
                            .collect()
                    }
                }
            };

            this.update(cx, |this, cx| {
                this.search_results = results;
                this.rebuild_displayed_extensions(cx);
            })
            .ok();
        }));
    }

    fn rebuild_displayed_extensions(&mut self, cx: &mut Context<Self>) {
        let provides_filter = self.provides_filter;
        self.displayed_extensions = self
            .search_results
            .iter()
            .enumerate()
            .filter(|(_, extension)| {
                provides_filter
                    .is_none_or(|provides| extension.manifest.provides().contains(&provides))
            })
            .map(|(index, _)| index)
            .collect();
        cx.notify();
    }

    fn scroll_to_top(&mut self, cx: &mut Context<Self>) {
        self.list.set_offset(point(px(0.), px(0.)));
        cx.notify();
    }

    fn render_extensions(
        &mut self,
        range: Range<usize>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<ExtensionCard> {
        let extension_store = self.extension_store.read(cx);
        range
            .filter_map(|index| {
                let extension = self
                    .search_results
                    .get(*self.displayed_extensions.get(index)?)?;
                let card = ExtensionCard::new(extension, extension_store);
                Some(match extension.manifest.repository.as_deref() {
                    Some(url) => card.repository_icon(self.get_repository_icon(url)),
                    None => card,
                })
            })
            .collect()
    }

    fn render_search(&self, cx: &mut Context<Self>) -> Div {
        let mut key_context = KeyContext::new_with_defaults(cx.platform_info().os);
        key_context.add("BufferSearchBar");

        h_flex()
            .key_context(key_context)
            .h_9()
            .min_w(rems_from_px(384_f32))
            .flex_1()
            .pl_2p5()
            .pr_2()
            .gap_2()
            .rounded_lg()
            .bg(cx.theme().colors().element_background)
            .border_1()
            .border_color(cx.theme().colors().border_variant.opacity(0.5))
            .child(
                Icon::new(IconName::MagnifyingGlass)
                    .size(IconSize::Small)
                    .color(Color::Muted),
            )
            .child(
                div()
                    .flex_1()
                    .child(render_text_input(&self.query_editor, cx)),
            )
    }

    fn on_query_change(
        &mut self,
        _: Entity<Editor>,
        event: &editor::EditorEvent,
        cx: &mut Context<Self>,
    ) {
        if let editor::EditorEvent::Edited { .. } = event {
            self.refresh_search(cx);
        }
    }

    fn refresh_search(&mut self, cx: &mut Context<Self>) {
        self.update_search_results(cx);
        self.scroll_to_top(cx);
    }

    pub fn focus_extension(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.query_editor.update(cx, |editor, cx| {
            editor.set_text(format!("id:{id}"), window, cx)
        });
        self.refresh_search(cx);
    }

    pub fn change_provides_filter(
        &mut self,
        provides_filter: Option<ExtensionProvides>,
        cx: &mut Context<Self>,
    ) {
        self.provides_filter = provides_filter;
        self.rebuild_displayed_extensions(cx);
        self.scroll_to_top(cx);
    }

    pub fn search_query(&self, cx: &mut App) -> Option<String> {
        let search = self.query_editor.read(cx).text(cx);
        if search.trim().is_empty() {
            None
        } else {
            Some(search)
        }
    }

    fn render_empty_state(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let message = if self.search_query(cx).is_some() || self.provides_filter.is_some() {
            "No installed extensions match your search."
        } else {
            "No extensions installed. Install one from a git URL or a local directory."
        };

        v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .child(Label::new(message).color(Color::Muted))
    }

    fn render_pending_git_installs(&self, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex().children(
            self.extension_store
                .read(cx)
                .pending_git_installs()
                .map(|url| {
                    div().pt_4().px_4().child(
                        Banner::new().severity(Severity::Info).child(
                            h_flex()
                                .gap_1p5()
                                .mt_0p5()
                                .child(
                                    Icon::new(IconName::LoadCircle)
                                        .size(IconSize::Small)
                                        .color(Color::Muted)
                                        .with_rotate_animation(2),
                                )
                                .child(Label::new(format!("Installing extension from {url}…"))),
                        ),
                    )
                })
                .collect::<Vec<_>>(),
        )
    }
}

fn render_text_input(editor: &Entity<Editor>, cx: &App) -> impl IntoElement {
    let settings = ThemeSettings::get_global(cx);
    let text_style = TextStyle {
        color: if editor.read(cx).read_only(cx) {
            cx.theme().colors().text_disabled
        } else {
            cx.theme().colors().text
        },
        font_family: settings.ui_font.family.clone(),
        font_features: settings.ui_font.features.clone(),
        font_fallbacks: settings.ui_font.fallbacks.clone(),
        font_size: rems(0.875).into(),
        font_weight: settings.ui_font.weight,
        line_height: relative(1.3),
        ..Default::default()
    };

    EditorElement::new(
        editor,
        EditorStyle {
            background: cx.theme().colors().editor_background,
            local_player: cx.theme().players().local(),
            text: text_style,
            ..Default::default()
        },
    )
}

struct InstallExtensionFromGitModal {
    workspace: WeakEntity<Workspace>,
    url_editor: Entity<Editor>,
    error: Option<SharedString>,
}

impl InstallExtensionFromGitModal {
    fn new(workspace: WeakEntity<Workspace>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let url_editor = cx.new(|cx| {
            let mut editor = Editor::single_line(window, cx);
            editor.set_placeholder_text(
                "https://github.com/owner/extension#branch-or-tag",
                window,
                cx,
            );
            editor
        });
        cx.subscribe(&url_editor, |this: &mut Self, _, event, cx| {
            if let editor::EditorEvent::Edited { .. } = event
                && this.error.take().is_some()
            {
                cx.notify();
            }
        })
        .detach();
        window.focus(&url_editor.focus_handle(cx), cx);

        Self {
            workspace,
            url_editor,
            error: None,
        }
    }

    fn confirm(&mut self, _: &menu::Confirm, window: &mut Window, cx: &mut Context<Self>) {
        let source = match GitExtensionSource::parse(&self.url_editor.read(cx).text(cx)) {
            Ok(source) => source,
            Err(error) => {
                self.error = Some(error.to_string().into());
                cx.notify();
                return;
            }
        };

        let install = ExtensionStore::global(cx).update(cx, |store, cx| {
            store.install_extension_from_git(source.clone(), cx)
        });
        let workspace = self.workspace.clone();
        cx.spawn(async move |_, cx| {
            if let Err(error) = install.await {
                log::error!(
                    "Failed to install extension from {}: {error:?}",
                    source.url()
                );
                workspace
                    .update(cx, |workspace, cx| {
                        workspace.show_error(
                            format!(
                                "Failed to install extension from {}: {error:#}",
                                source.url()
                            ),
                            cx,
                        );
                    })
                    .ok();
            }
        })
        .detach();

        window.dispatch_action(zed_actions::Extensions::default().boxed_clone(), cx);
        cx.emit(DismissEvent);
    }

    fn cancel(&mut self, _: &menu::Cancel, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(DismissEvent);
    }
}

impl Focusable for InstallExtensionFromGitModal {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.url_editor.focus_handle(cx)
    }
}

impl EventEmitter<DismissEvent> for InstallExtensionFromGitModal {}

impl ModalView for InstallExtensionFromGitModal {}

impl Render for InstallExtensionFromGitModal {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .key_context("InstallExtensionFromGitModal")
            .on_action(cx.listener(Self::confirm))
            .on_action(cx.listener(Self::cancel))
            .elevation_3(cx)
            .w(rems(34.))
            .overflow_hidden()
            .child(
                div()
                    .p_2()
                    .border_b_1()
                    .border_color(cx.theme().colors().border_variant)
                    .child(self.url_editor.clone()),
            )
            .child(
                div()
                    .p_2()
                    .bg(cx.theme().colors().editor_background)
                    .child(match &self.error {
                        Some(error) => Label::new(error.clone())
                            .color(Color::Error)
                            .size(LabelSize::Small),
                        None => Label::new(
                            "Install an extension from a public git repository. It is cloned \
                            and built locally, like a dev extension.",
                        )
                        .color(Color::Muted)
                        .size(LabelSize::Small),
                    }),
            )
    }
}

struct DevExtensionRebuildPickerDelegate {
    entries: Vec<Arc<ExtensionManifest>>,
    matches: Vec<StringMatch>,
    selected_index: usize,
}

impl DevExtensionRebuildPickerDelegate {
    fn new(manifests: Vec<Arc<ExtensionManifest>>) -> Self {
        let matches = manifests
            .iter()
            .enumerate()
            .map(|(ix, manifest)| StringMatch {
                candidate_id: ix,
                score: 0.0,
                positions: Vec::new(),
                string: manifest.name.clone(),
            })
            .collect();

        Self {
            entries: manifests,
            matches,
            selected_index: 0,
        }
    }
}

impl PickerDelegate for DevExtensionRebuildPickerDelegate {
    type ListItem = ListItem;

    fn name() -> &'static str {
        "dev-extension-rebuild"
    }

    fn match_count(&self) -> usize {
        self.matches.len()
    }

    fn selected_index(&self) -> usize {
        self.selected_index
    }

    fn set_selected_index(
        &mut self,
        ix: usize,
        _window: &mut Window,
        _cx: &mut Context<Picker<Self>>,
    ) {
        self.selected_index = ix;
    }

    fn selected_index_changed(
        &self,
        _ix: usize,
        _window: &mut Window,
        _cx: &mut Context<Picker<Self>>,
    ) -> Option<Box<dyn Fn(&mut Window, &mut App) + 'static>> {
        None
    }

    fn update_matches(
        &mut self,
        query: String,
        window: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) -> Task<()> {
        let background = cx.background_executor().clone();
        let candidates = self
            .entries
            .iter()
            .enumerate()
            .map(|(ix, manifest)| StringMatchCandidate::new(ix, manifest.name.as_ref()))
            .collect::<Vec<_>>();

        cx.spawn_in(window, async move |this, cx| {
            let matches = if query.is_empty() {
                candidates
                    .into_iter()
                    .enumerate()
                    .map(|(index, candidate)| StringMatch {
                        candidate_id: index,
                        string: candidate.string,
                        positions: Vec::new(),
                        score: 0.0,
                    })
                    .collect()
            } else {
                match_strings(
                    &candidates,
                    &query,
                    false,
                    true,
                    100,
                    &Default::default(),
                    background,
                )
                .await
            };

            this.update(cx, |this, _cx| {
                this.delegate.matches = matches;
                this.delegate.selected_index = this
                    .delegate
                    .selected_index
                    .min(this.delegate.matches.len().saturating_sub(1));
            })
            .log_err();
        })
    }

    fn confirm(&mut self, _secondary: bool, _window: &mut Window, cx: &mut Context<Picker<Self>>) {
        let Some(mat) = self.matches.get(self.selected_index) else {
            return;
        };

        let extension_id = self.entries[mat.candidate_id].id.clone();
        ExtensionStore::global(cx).update(cx, |store, cx| {
            store.rebuild_dev_extension(extension_id, cx);
        });

        cx.emit(DismissEvent);
    }

    fn dismissed(&mut self, _window: &mut Window, _cx: &mut Context<Picker<Self>>) {}

    fn placeholder_text(&self, _window: &mut Window, _cx: &mut App) -> Arc<str> {
        Arc::from("Rebuild dev extension…")
    }

    fn render_match(
        &self,
        ix: usize,
        selected: bool,
        _window: &mut Window,
        _cx: &mut Context<Picker<Self>>,
    ) -> Option<Self::ListItem> {
        let mat = self.matches.get(ix)?;
        let entry = self.entries.get(mat.candidate_id)?;

        let item = ListItem::new(("dev-extension-list-item", mat.candidate_id))
            .inset(true)
            .spacing(ListItemSpacing::Sparse)
            .toggle_state(selected)
            .child(
                h_flex()
                    .w_full()
                    .py_px()
                    .justify_between()
                    .gap_2()
                    .child(Label::new(entry.name.clone()))
                    .child(
                        Label::new(format!("{} • v{}", entry.id, entry.version))
                            .size(LabelSize::Small)
                            .color(Color::Muted),
                    ),
            );

        Some(item)
    }

    fn no_matches_text(&self, _window: &mut Window, _cx: &mut App) -> Option<SharedString> {
        Some("No dev extensions found".into())
    }
}

impl Render for ExtensionsPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let page = v_flex()
            .size_full()
            .max_w(rems(64.))
            .child(
                v_flex()
                    .gap_5()
                    .pt_10()
                    .px_6()
                    .child(
                        h_flex()
                            .w_full()
                            .gap_1p5()
                            .justify_between()
                            .child(
                                v_flex()
                                    .gap_1()
                                    .child(Headline::new("Extensions").size(HeadlineSize::Large))
                                    .child(
                                        Label::new("Installed from git URLs and local folders")
                                            .size(LabelSize::Small)
                                            .color(Color::Muted),
                                    ),
                            )
                            .child(
                                h_flex()
                                    .gap_1p5()
                                    .child(
                                        Button::new(
                                            "install-extension-from-git-url",
                                            "Install Extension from Git URL",
                                        )
                                        .style(ButtonStyle::Filled)
                                        .size(ButtonSize::Medium)
                                        .start_icon(
                                            Icon::new(IconName::Plus)
                                                .size(IconSize::Small)
                                                .color(Color::Muted),
                                        )
                                        .on_click(
                                            |_event, window, cx| {
                                                window.dispatch_action(
                                                    Box::new(InstallExtensionFromGitUrl),
                                                    cx,
                                                )
                                            },
                                        ),
                                    )
                                    .child(
                                        Button::new(
                                            "install-dev-extension",
                                            "Install Dev Extension",
                                        )
                                        .style(ButtonStyle::Subtle)
                                        .size(ButtonSize::Medium)
                                        .start_icon(
                                            Icon::new(IconName::Folder)
                                                .size(IconSize::Small)
                                                .color(Color::Muted),
                                        )
                                        .on_click(
                                            |_event, window, cx| {
                                                window.dispatch_action(
                                                    Box::new(InstallDevExtension),
                                                    cx,
                                                )
                                            },
                                        ),
                                    ),
                            ),
                    )
                    .child(h_flex().w_full().child(self.render_search(cx))),
            )
            .child(
                h_flex()
                    .id("filter-row")
                    .gap_1()
                    .pt_3()
                    .pb_2()
                    .px_6()
                    .overflow_x_scroll()
                    .child(
                        Button::new("filter-all-categories", "All")
                            .when(self.provides_filter.is_none(), |button| {
                                button.style(ButtonStyle::Filled)
                            })
                            .when(self.provides_filter.is_some(), |button| {
                                button.style(ButtonStyle::Subtle)
                            })
                            .toggle_state(self.provides_filter.is_none())
                            .on_click(cx.listener(|this, _event, _, cx| {
                                this.change_provides_filter(None, cx);
                            })),
                    )
                    .children(
                        ExtensionProvides::iter()
                            .filter(|provides| match provides {
                                ExtensionProvides::AgentServers
                                | ExtensionProvides::Grammars // grammars do not add anything of value to users currently
                                | ExtensionProvides::IndexedDocsProviders
                                | ExtensionProvides::SlashCommands => false,
                                _ => true,
                            })
                            .map(|provides| {
                                let label = extension_provides_label(provides);
                                let button_id =
                                    SharedString::from(format!("filter-category-{}", label));

                                Button::new(button_id, label)
                                    .style(if self.provides_filter == Some(provides) {
                                        ButtonStyle::Filled
                                    } else {
                                        ButtonStyle::Subtle
                                    })
                                    .toggle_state(self.provides_filter == Some(provides))
                                    .on_click({
                                        cx.listener(move |this, _event, _, cx| {
                                            this.change_provides_filter(Some(provides), cx);
                                        })
                                    })
                            }),
                    ),
            )
            .child(self.render_pending_git_installs(cx))
            .child(v_flex().px_6().size_full().overflow_y_hidden().map(|this| {
                let count = self.displayed_extensions.len();

                if count == 0 {
                    this.child(self.render_empty_state(cx)).into_any_element()
                } else {
                    let scroll_handle = &self.list;
                    this.child(
                        uniform_list("entries", count, cx.processor(Self::render_extensions))
                            .flex_grow_1()
                            .pb_4()
                            .track_scroll(scroll_handle),
                    )
                    .vertical_scrollbar_for(scroll_handle, window, cx)
                    .into_any_element()
                }
            }));

        h_flex()
            .size_full()
            .justify_center()
            .bg(cx.theme().colors().editor_background)
            .child(page)
    }
}

impl EventEmitter<ItemEvent> for ExtensionsPage {}

impl Focusable for ExtensionsPage {
    fn focus_handle(&self, cx: &App) -> gpui::FocusHandle {
        self.query_editor.read(cx).focus_handle(cx)
    }
}

impl Item for ExtensionsPage {
    type Event = ItemEvent;

    fn tab_content_text(&self, _detail: usize, _cx: &App) -> SharedString {
        "Extensions".into()
    }

    fn telemetry_event_text(&self) -> Option<&'static str> {
        Some("Extensions Page Opened")
    }

    fn show_toolbar(&self) -> bool {
        false
    }

    fn to_item_events(event: &Self::Event, f: &mut dyn FnMut(workspace::item::ItemEvent)) {
        f(*event)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{TestAppContext, VisualTestContext};
    use project::Project;
    use workspace::{AppState, MultiWorkspace};

    async fn open_git_url_modal(
        cx: &mut TestAppContext,
    ) -> (Entity<Workspace>, &mut VisualTestContext) {
        let app_state = cx.update(|cx| {
            let app_state = AppState::test(cx);
            editor::init(cx);
            app_state
        });
        let project = Project::test(app_state.fs.clone(), [], cx).await;
        let (multi_workspace, cx) =
            cx.add_window_view(|window, cx| MultiWorkspace::test_new(project, window, cx));
        let workspace =
            multi_workspace.read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone());
        workspace.update_in(cx, |workspace, window, cx| {
            let workspace_handle = cx.entity().downgrade();
            workspace.toggle_modal(window, cx, |window, cx| {
                InstallExtensionFromGitModal::new(workspace_handle, window, cx)
            });
        });
        cx.run_until_parked();
        (workspace, cx)
    }

    fn modal_error(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> Option<String> {
        workspace.update(cx, |workspace, cx| {
            workspace
                .active_modal::<InstallExtensionFromGitModal>(cx)
                .expect("the modal should stay open")
                .read(cx)
                .error
                .as_ref()
                .map(|error| error.to_string())
        })
    }

    #[gpui::test]
    async fn test_git_url_modal_rejects_non_http_urls(cx: &mut TestAppContext) {
        let (workspace, cx) = open_git_url_modal(cx).await;

        cx.simulate_input("git@github.com:owner/theme.git");
        cx.dispatch_action(menu::Confirm);
        cx.run_until_parked();
        let error = modal_error(&workspace, cx).expect("an error should be shown");
        assert!(
            error.contains("only http:// and https://"),
            "unexpected error: {error}"
        );

        cx.simulate_input("x");
        cx.run_until_parked();
        assert_eq!(modal_error(&workspace, cx), None);

        cx.dispatch_action(menu::Cancel);
        cx.run_until_parked();
        workspace.update(cx, |workspace, cx| {
            assert!(
                workspace
                    .active_modal::<InstallExtensionFromGitModal>(cx)
                    .is_none()
            );
        });
    }
}

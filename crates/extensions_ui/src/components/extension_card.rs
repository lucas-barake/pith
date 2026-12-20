use std::sync::Arc;

use cloud_api_types::ExtensionProvides;
use extension::{ExtensionManifest, SchemaVersion};
use extension_host::{ExtensionIndexEntry, ExtensionOperation, ExtensionStatus, ExtensionStore};
use gpui::{ElementId, SharedString, prelude::*};
use ui::{Chip, Tooltip, prelude::*};

type ExtensionCardActions = [Option<Button>; 3];

#[derive(Clone, Copy, PartialEq, Eq)]
enum ExtensionKind {
    /// Built from a local directory picked with "Install Dev Extension".
    Dev,
    /// Built from a clone made by "Install Extension from Git URL".
    Git,
    /// Unpacked into the installed extensions directory by an earlier release.
    Installed,
}

impl ExtensionKind {
    fn of(entry: &ExtensionIndexEntry) -> Self {
        if entry.from_git {
            Self::Git
        } else if entry.dev {
            Self::Dev
        } else {
            Self::Installed
        }
    }
}

struct ExtensionCardDetails {
    id: Arc<str>,
    name: SharedString,
    version: Arc<str>,
    description: Option<SharedString>,
    authors: SharedString,
    repository_url: Option<SharedString>,
    repository_icon: IconName,
    provided_features: Vec<&'static str>,
    kind: ExtensionKind,
}

#[derive(IntoElement, RegisterComponent)]
pub struct ExtensionCard {
    details: ExtensionCardDetails,
    actions: ExtensionCardActions,
}

impl ExtensionCard {
    pub fn new(entry: &ExtensionIndexEntry, extension_store: &ExtensionStore) -> Self {
        let status = extension_store.extension_status(&entry.manifest.id);
        Self::manifest(entry.manifest.clone(), status, ExtensionKind::of(entry))
    }

    fn manifest(
        extension: Arc<ExtensionManifest>,
        status: ExtensionStatus,
        kind: ExtensionKind,
    ) -> Self {
        let actions = Self::actions(&extension, &status, kind);
        let details = ExtensionCardDetails {
            id: extension.id.clone(),
            name: extension.name.clone().into(),
            version: extension.version.clone(),
            description: extension.description.clone().map(Into::into),
            authors: extension.authors.join(", ").into(),
            repository_url: extension.repository.clone().map(Into::into),
            repository_icon: IconName::Link,
            provided_features: provided_feature_labels(extension.provides()),
            kind,
        };

        Self { details, actions }
    }

    fn disables_actions(status: &ExtensionStatus) -> bool {
        match status {
            ExtensionStatus::Installing
            | ExtensionStatus::Upgrading
            | ExtensionStatus::Removing => true,
            ExtensionStatus::NotInstalled | ExtensionStatus::Installed(_) => false,
        }
    }

    fn button_id(extension_id: &Arc<str>, operation: ExtensionOperation) -> ElementId {
        (SharedString::from(extension_id.clone()), operation as usize).into()
    }

    fn uninstall_button(extension_id: &Arc<str>, is_dev: bool) -> Button {
        Button::new(
            Self::button_id(extension_id, ExtensionOperation::Remove),
            "Uninstall",
        )
        .on_click({
            let extension_id = extension_id.clone();
            move |_, _, cx| {
                if !is_dev {
                    telemetry::event!("Extension Uninstalled", extension_id);
                }
                ExtensionStore::global(cx).update(cx, |store, cx| {
                    store
                        .uninstall_extension(extension_id.clone(), cx)
                        .detach_and_log_err(cx);
                });
            }
        })
    }

    fn configure_button(extension: &Arc<ExtensionManifest>) -> Button {
        Button::new(
            SharedString::from(format!("configure-{}", extension.id)),
            "Configure",
        )
        .on_click({
            let manifest = extension.clone();
            move |_, _, cx| {
                if let Some(events) = extension::ExtensionEvents::try_global(cx) {
                    events.update(cx, |this, cx| {
                        this.emit(
                            extension::Event::ConfigureExtensionRequested(manifest.clone()),
                            cx,
                        )
                    });
                }
            }
        })
    }

    fn actions(
        extension: &Arc<ExtensionManifest>,
        status: &ExtensionStatus,
        kind: ExtensionKind,
    ) -> ExtensionCardActions {
        let is_dev = kind == ExtensionKind::Dev;
        let disabled = Self::disables_actions(status);
        let style_secondary = |button: Button| {
            if is_dev {
                button.color(Color::Accent)
            } else {
                button.style(ButtonStyle::OutlinedGhost)
            }
        };

        let rebuild_or_update = match kind {
            ExtensionKind::Dev => Some(
                Button::new(
                    SharedString::from(format!("rebuild-{}", extension.id)),
                    "Rebuild",
                )
                .color(Color::Accent)
                .on_click({
                    let extension_id = extension.id.clone();
                    move |_, _, cx| {
                        ExtensionStore::global(cx).update(cx, |store, cx| {
                            store.rebuild_dev_extension(extension_id.clone(), cx)
                        });
                    }
                }),
            ),
            ExtensionKind::Git => Some(
                Button::new(
                    Self::button_id(&extension.id, ExtensionOperation::Upgrade),
                    "Update",
                )
                .style(ButtonStyle::OutlinedGhost)
                .tooltip(Tooltip::text(
                    "Pull the latest commit of the repository and rebuild",
                ))
                .on_click({
                    let extension_id = extension.id.clone();
                    move |_, _, cx| {
                        ExtensionStore::global(cx).update(cx, |store, cx| {
                            store
                                .update_git_extension(extension_id.clone(), cx)
                                .detach_and_log_err(cx)
                        });
                    }
                }),
            ),
            ExtensionKind::Installed => None,
        }
        .map(|button| button.disabled(disabled));
        let uninstall =
            style_secondary(Self::uninstall_button(&extension.id, is_dev)).disabled(disabled);
        let configure = (!extension.context_servers.is_empty())
            .then(|| style_secondary(Self::configure_button(extension)).disabled(disabled));

        if is_dev {
            [rebuild_or_update, Some(uninstall), configure]
        } else {
            [rebuild_or_update, configure, Some(uninstall)]
        }
    }

    pub fn repository_icon(mut self, icon: IconName) -> Self {
        self.details.repository_icon = icon;
        self
    }
}

fn provided_feature_labels(
    provides: impl IntoIterator<Item = ExtensionProvides>,
) -> Vec<&'static str> {
    provides
        .into_iter()
        .filter(|provides| !provides.is_deprecated())
        .map(extension_provides_label)
        .collect()
}

pub(crate) fn extension_provides_label(provides: ExtensionProvides) -> &'static str {
    match provides {
        ExtensionProvides::Themes => "Themes",
        ExtensionProvides::IconThemes => "Icon Themes",
        ExtensionProvides::Languages => "Languages",
        ExtensionProvides::Grammars => "Grammars",
        ExtensionProvides::LanguageServers => "Language Servers",
        ExtensionProvides::ContextServers => "MCP Servers",
        ExtensionProvides::AgentServers => "Agent Servers",
        ExtensionProvides::SlashCommands => "Slash Commands",
        ExtensionProvides::IndexedDocsProviders => "Indexed Docs Providers",
        ExtensionProvides::Snippets => "Snippets",
        ExtensionProvides::DebugAdapters => "Debug Adapters",
    }
}

impl Component for ExtensionCard {
    fn scope() -> ComponentScope {
        ComponentScope::DataDisplay
    }

    fn description() -> &'static str {
        "A card that displays an installed extension's details, state, and available actions."
    }

    fn preview(_window: &mut Window, _cx: &mut App) -> AnyElement {
        fn extension(
            id: &'static str,
            name: &'static str,
            description: &'static str,
        ) -> Arc<ExtensionManifest> {
            Arc::new(ExtensionManifest {
                id: id.into(),
                name: name.to_owned(),
                version: "0.1.0".into(),
                schema_version: SchemaVersion::ZERO,
                description: Some(description.to_owned()),
                repository: Some("https://github.com/zed-industries/zed".to_owned()),
                authors: vec!["Extension Developer".to_owned()],
                lib: Default::default(),
                themes: Vec::new(),
                icon_themes: Vec::new(),
                languages: Vec::new(),
                grammars: Default::default(),
                language_servers: Default::default(),
                context_servers: Default::default(),
                slash_commands: Default::default(),
                snippets: None,
                capabilities: Vec::new(),
                debug_adapters: Default::default(),
                debug_locators: Default::default(),
                language_model_providers: Default::default(),
            })
        }

        let installed = ExtensionStatus::Installed("0.1.0".into());
        let examples = vec![
            single_example(
                "Installed from Git",
                ExtensionCard::manifest(
                    extension(
                        "preview-git-theme",
                        "Git Theme",
                        "A theme installed from a git repository.",
                    ),
                    installed.clone(),
                    ExtensionKind::Git,
                )
                .into_any_element(),
            ),
            single_example(
                "Updating",
                ExtensionCard::manifest(
                    extension(
                        "preview-updating-theme",
                        "Updating Theme",
                        "A git extension whose update is in progress.",
                    ),
                    ExtensionStatus::Upgrading,
                    ExtensionKind::Git,
                )
                .into_any_element(),
            ),
            single_example(
                "Development Extension",
                ExtensionCard::manifest(
                    extension(
                        "preview-dev-theme",
                        "Local Theme",
                        "A locally installed extension under development.",
                    ),
                    installed,
                    ExtensionKind::Dev,
                )
                .into_any_element(),
            ),
        ];

        div()
            .w_128()
            .child(example_group(examples))
            .into_any_element()
    }
}

impl RenderOnce for ExtensionCard {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let Self { details, actions } = self;
        let ExtensionCardDetails {
            id,
            name,
            version,
            description,
            authors,
            repository_url,
            repository_icon,
            provided_features,
            kind,
        } = details;
        let repository_button_id = SharedString::from(format!("repository-{id}"));

        div().w_full().child(
            v_flex()
                .mt_4()
                .w_full()
                .h(rems_from_px(110_f32))
                .p_3()
                .gap_2()
                .bg(cx.theme().colors().elevated_surface_background.opacity(0.5))
                .border_1()
                .border_color(cx.theme().colors().border_variant)
                .rounded_md()
                .child(
                    h_flex()
                        .gap_2()
                        .justify_between()
                        .child(
                            h_flex()
                                .flex_shrink_1()
                                .min_w_0()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .gap_2()
                                .child(Headline::new(name).size(HeadlineSize::Small))
                                .child(
                                    Headline::new(match kind {
                                        ExtensionKind::Dev => format!("v{version} (dev)"),
                                        ExtensionKind::Git => format!("v{version} (git)"),
                                        ExtensionKind::Installed => format!("v{version}"),
                                    })
                                    .size(HeadlineSize::XSmall)
                                    .color(Color::Muted),
                                )
                                .when(!provided_features.is_empty(), |parent| {
                                    parent.child(
                                        h_flex()
                                            .gap_1()
                                            .children(provided_features.into_iter().map(Chip::new)),
                                    )
                                }),
                        )
                        .child(
                            h_flex()
                                .flex_shrink_0()
                                .gap_1()
                                .children(actions.into_iter().flatten()),
                        ),
                )
                .child(h_flex().gap_2().children(description.map(|description| {
                    Label::new(description)
                        .size(LabelSize::Small)
                        .color(Color::Default)
                        .truncate()
                })))
                .child(
                    h_flex()
                        .min_w_0()
                        .w_full()
                        .justify_between()
                        .child(
                            h_flex()
                                .min_w_0()
                                .gap_1()
                                .child(
                                    Icon::new(IconName::Person)
                                        .size(IconSize::XSmall)
                                        .color(Color::Muted),
                                )
                                .child(
                                    Label::new(authors)
                                        .size(LabelSize::Small)
                                        .color(Color::Muted)
                                        .truncate(),
                                ),
                        )
                        .child(h_flex().gap_1().flex_shrink_0().when_some(
                            repository_url,
                            |this, repository_url| {
                                let repository_url_for_tooltip = repository_url.clone();
                                this.child(
                                    IconButton::new(repository_button_id, repository_icon)
                                        .icon_size(IconSize::Small)
                                        .tooltip(move |_, cx| {
                                            Tooltip::with_meta(
                                                "Visit Extension Repository",
                                                None,
                                                repository_url_for_tooltip.clone(),
                                                cx,
                                            )
                                        })
                                        .on_click(move |_, _, cx| {
                                            cx.open_url(&repository_url);
                                        }),
                                )
                            },
                        )),
                ),
        )
    }
}

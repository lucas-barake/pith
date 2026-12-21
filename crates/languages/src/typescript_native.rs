use anyhow::{Context as _, Result};
use async_trait::async_trait;
use collections::HashMap;
use gpui::{AsyncApp, Entity};
use language::{LanguageName, LspAdapter, LspAdapterDelegate, LspInstaller, Toolchain};
use lsp::{LanguageServerBinary, LanguageServerName, Uri};
use managed_resources::ManagedResourceStore;
use project::{Fs, lsp_store::language_server_settings};
use semver::{Version, VersionReq};
use serde_json::{Value, json};
use std::{
    future::Future,
    path::{Path, PathBuf},
    sync::{Arc, LazyLock},
};
use util::merge_json_value_into;

/// The compiler answers editors itself since TypeScript 7.
static VERSION_REQ: LazyLock<VersionReq> =
    LazyLock::new(|| VersionReq::parse(">=7").expect("valid version requirement"));

/// The language server built into TypeScript 7. It has the name that the `tsgo` extension uses, so
/// settings written for the extension work without it. The extension wins when it is installed.
pub struct NativeTypeScriptLspAdapter {
    node: Entity<ManagedResourceStore>,
    fs: Arc<dyn Fs>,
}

impl NativeTypeScriptLspAdapter {
    pub const SERVER_NAME: LanguageServerName = LanguageServerName::new_static("typescript-ls");
    const PACKAGE_NAME: &str = "typescript";

    pub fn new(node: Entity<ManagedResourceStore>, fs: Arc<dyn Fs>) -> Self {
        Self { node, fs }
    }

    /// The compiler that Node would find for a file in `root`, which can belong to a parent folder.
    async fn project_compiler(&self, root: &Path) -> Option<PathBuf> {
        for folder in root.ancestors() {
            let package = folder.join("node_modules").join(Self::PACKAGE_NAME);
            let Ok(manifest) = self.fs.load(&package.join("package.json")).await else {
                continue;
            };
            let version = serde_json::from_str::<Value>(&manifest)
                .ok()
                .and_then(|manifest| Version::parse(manifest.get("version")?.as_str()?).ok())?;
            if version.major < 7 {
                return None;
            }
            // pnpm links to a store folder, which has the platform package next to it.
            let real_package = self.fs.canonicalize(&package).await.ok()?;
            for start in [real_package.as_path(), package.as_path()] {
                for folder in start.ancestors() {
                    let compiler = folder.join(compiler_path()?);
                    if self.fs.is_file(&compiler).await {
                        return Some(compiler);
                    }
                }
            }
            return None;
        }
        None
    }
}

/// Where npm puts the compiler for this platform.
fn compiler_path() -> Option<PathBuf> {
    let os = match std::env::consts::OS {
        "macos" => "darwin",
        "windows" => "win32",
        os => os,
    };
    let arch = match std::env::consts::ARCH {
        "aarch64" => "arm64",
        "x86_64" => "x64",
        _ => return None,
    };
    Some(
        Path::new("node_modules/@typescript")
            .join(format!("typescript-{os}-{arch}"))
            .join("lib")
            .join(format!("tsc{}", std::env::consts::EXE_SUFFIX)),
    )
}

fn server_binary(compiler: PathBuf) -> LanguageServerBinary {
    LanguageServerBinary {
        path: compiler,
        arguments: vec!["--lsp".into(), "--stdio".into()],
        env: None,
    }
}

fn downloaded_compiler(container_dir: &Path) -> Option<PathBuf> {
    let compiler = container_dir.join(compiler_path()?);
    compiler.is_file().then_some(compiler)
}

impl LspInstaller for NativeTypeScriptLspAdapter {
    type BinaryVersion = Version;

    async fn check_if_user_installed(
        &self,
        delegate: &Arc<dyn LspAdapterDelegate>,
        _: Option<Toolchain>,
        _: &AsyncApp,
    ) -> Option<LanguageServerBinary> {
        let compiler = self.project_compiler(delegate.worktree_root_path()).await?;
        Some(LanguageServerBinary {
            env: Some(delegate.shell_env().await),
            ..server_binary(compiler)
        })
    }

    async fn fetch_latest_server_version(
        &self,
        delegate: &Arc<dyn LspAdapterDelegate>,
        _: bool,
        cx: &mut AsyncApp,
    ) -> Result<Version> {
        crate::npm::NpmInstaller::new(&self.node, self, delegate.status_source_id(), cx.clone())
            .npm_package_latest_version_with_requirement(Self::PACKAGE_NAME, Some(&VERSION_REQ))
            .await
    }

    fn check_if_version_installed(
        &self,
        version: &Version,
        container_dir: &PathBuf,
        delegate: &Arc<dyn LspAdapterDelegate>,
        cx: AsyncApp,
    ) -> impl Future<Output = Result<Option<LanguageServerBinary>>> + use<> {
        let node = crate::npm::NpmInstaller::new(&self.node, self, delegate.status_source_id(), cx);
        let version = version.clone();
        let container_dir = container_dir.clone();
        async move {
            let Some(compiler) = downloaded_compiler(&container_dir) else {
                return Ok(None);
            };
            let is_outdated = node
                .should_install_npm_package(
                    Self::PACKAGE_NAME,
                    &compiler,
                    &container_dir,
                    node_runtime::VersionStrategy::Latest(&version),
                )
                .await?;
            Ok((!is_outdated).then(|| server_binary(compiler)))
        }
    }

    fn fetch_server_binary(
        &self,
        version: Version,
        container_dir: PathBuf,
        delegate: &Arc<dyn LspAdapterDelegate>,
        cx: AsyncApp,
    ) -> impl Future<Output = Result<LanguageServerBinary>> + use<> {
        let node = crate::npm::NpmInstaller::new(&self.node, self, delegate.status_source_id(), cx);
        async move {
            node.npm_install_packages(
                &container_dir,
                &[(Self::PACKAGE_NAME, version.to_string().as_str())],
            )
            .await?;
            downloaded_compiler(&container_dir)
                .map(server_binary)
                .with_context(|| format!("TypeScript {version} has no compiler for this platform"))
        }
    }

    async fn cached_server_binary(
        &self,
        container_dir: PathBuf,
        _: &dyn LspAdapterDelegate,
        _: AsyncApp,
    ) -> Option<LanguageServerBinary> {
        downloaded_compiler(&container_dir).map(server_binary)
    }
}

#[async_trait(?Send)]
impl LspAdapter for NativeTypeScriptLspAdapter {
    fn name(&self) -> LanguageServerName {
        Self::SERVER_NAME
    }

    async fn initialization_options(
        self: Arc<Self>,
        _: &Arc<dyn LspAdapterDelegate>,
        _: &mut AsyncApp,
    ) -> Result<Option<Value>> {
        Ok(Some(json!({
            "codeLensShowLocationsCommandName": "editor.action.showReferences"
        })))
    }

    async fn workspace_configuration(
        self: Arc<Self>,
        delegate: &Arc<dyn LspAdapterDelegate>,
        _: Option<Toolchain>,
        _: Option<Uri>,
        cx: &mut AsyncApp,
    ) -> Result<Value> {
        let language_config = json!({
            "inlayHints": {
                "parameterNames": {
                    "enabled": "all",
                    "suppressWhenArgumentMatchesName": false
                },
                "parameterTypes": { "enabled": true },
                "variableTypes": {
                    "enabled": true,
                    "suppressWhenTypeMatchesName": false
                },
                "propertyDeclarationTypes": { "enabled": true },
                "functionLikeReturnTypes": { "enabled": true },
                "enumMemberValues": { "enabled": true }
            },
            "implementationsCodeLens": {
                "enabled": true,
                "showOnAllClassMethods": true,
                "showOnInterfaceMethods": true
            },
            "referencesCodeLens": {
                "enabled": true,
                "showOnAllFunctions": true
            }
        });
        let mut config = json!({
            "typescript": language_config,
            "javascript": language_config
        });
        let user_config = cx.update(|cx| {
            language_server_settings(delegate.as_ref(), &Self::SERVER_NAME, cx)
                .and_then(|settings| settings.settings.clone())
        });
        if let Some(user_config) = user_config {
            merge_json_value_into(user_config, &mut config);
        }
        Ok(config)
    }

    fn language_ids(&self) -> HashMap<LanguageName, String> {
        HashMap::from_iter([
            (LanguageName::new_static("TypeScript"), "typescript".into()),
            (LanguageName::new_static("JavaScript"), "javascript".into()),
            (LanguageName::new_static("TSX"), "typescriptreact".into()),
        ])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fs::FakeFs;
    use gpui::{AppContext as _, TestAppContext};
    use util::path;

    async fn compiler_for(
        root: &str,
        fs: &Arc<FakeFs>,
        cx: &mut TestAppContext,
    ) -> Option<PathBuf> {
        let node = cx.new(|_| {
            ManagedResourceStore::new(Default::default(), |_, _| {
                panic!("looking for the project's compiler needs no permission")
            })
        });
        NativeTypeScriptLspAdapter::new(node, fs.clone())
            .project_compiler(Path::new(root))
            .await
    }

    fn package(version: &str) -> Value {
        json!({ "package.json": json!({ "version": version }).to_string() })
    }

    async fn insert_compiler(fs: &FakeFs, folder: &str) -> PathBuf {
        let compiler = Path::new(folder).join(compiler_path().unwrap());
        fs.create_dir(compiler.parent().unwrap()).await.unwrap();
        fs.insert_file(&compiler, Vec::new()).await;
        compiler
    }

    #[gpui::test]
    async fn test_finds_the_compiler_of_a_parent_folder(cx: &mut TestAppContext) {
        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(
            path!("/work"),
            json!({
                "node_modules": { "typescript": package("7.2.0-dev.20261217.1") },
                "config": { "main.ts": "" },
            }),
        )
        .await;
        let compiler = insert_compiler(&fs, path!("/work")).await;
        assert_eq!(
            compiler_for(path!("/work/config"), &fs, cx).await,
            Some(compiler)
        );
    }

    #[gpui::test]
    async fn test_nearest_typescript_decides(cx: &mut TestAppContext) {
        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(
            path!("/work"),
            json!({
                "node_modules": { "typescript": package("7.0.0") },
                "old": { "node_modules": { "typescript": package("5.9.0") } },
            }),
        )
        .await;
        insert_compiler(&fs, path!("/work")).await;
        assert_eq!(compiler_for(path!("/work/old"), &fs, cx).await, None);
    }

    #[gpui::test]
    async fn test_finds_the_compiler_in_a_pnpm_store(cx: &mut TestAppContext) {
        let fs = FakeFs::new(cx.executor());
        let store = path!("/work/node_modules/.pnpm/typescript@7.0.0");
        fs.insert_tree(
            store,
            json!({ "node_modules": { "typescript": package("7.0.0") } }),
        )
        .await;
        let compiler = insert_compiler(&fs, store).await;
        fs.insert_symlink(
            path!("/work/node_modules/typescript"),
            Path::new(store).join("node_modules/typescript"),
        )
        .await;
        assert_eq!(compiler_for(path!("/work"), &fs, cx).await, Some(compiler));
    }
}

use super::Manifest;
use crate::{
    config::{ModuleRuntime, Sdk},
    modules::{LocalModule, ModuleSource},
};
use anyhow::{Context, Result, ensure};
use fluentci_engine::components::{
    composition::{self, DependencyInterface},
    module_dependencies,
};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

#[derive(Default)]
pub struct Prepared {
    pub runtime: Option<ModuleRuntime>,
    pub artifacts: BTreeMap<String, PathBuf>,
    pub interfaces: BTreeMap<String, (PathBuf, DependencyInterface)>,
}

pub async fn prepare(
    source: &Path,
    root: &Path,
    frozen: bool,
    stack: &mut Vec<PathBuf>,
) -> Result<Prepared> {
    let Some(manifest) = Manifest::read(source)? else {
        return Ok(Prepared::default());
    };
    crate::lockfile::ensure_declarations(root, frozen).await?;
    let source = source.canonicalize()?;
    ensure!(
        stack.len() < 64 && !stack.contains(&source),
        "Cyclic or excessively deep module dependencies: {}",
        source.display()
    );
    stack.push(source.clone());
    let result = prepare_inner(&source, root, frozen, stack, &manifest).await;
    stack.pop();
    result
}

async fn prepare_inner(
    source: &Path,
    root: &Path,
    frozen: bool,
    stack: &mut Vec<PathBuf>,
    manifest: &Manifest,
) -> Result<Prepared> {
    let mut prepared = Prepared {
        runtime: Some(manifest.module.runtime),
        ..Default::default()
    };
    // Fetch independent remote dependencies concurrently. Local source builds
    // remain in dependency order, preserving cycle detection and compiler safety.
    let tasks = manifest
        .dependencies
        .iter()
        .map(
            |(alias, dependency)| -> futures_util::future::BoxFuture<'_, Result<_>> {
                Box::pin(async move {
                    let definition = dependency.definition(alias)?;
                    let local = LocalModule::resolve(&source.join(super::FILE), &definition)?;
                    let path = match &local.source {
                        ModuleSource::Registry(reference) => {
                            let package =
                                crate::plugin_metadata::resolve(root, reference, frozen).await?;
                            Some(crate::plugin_metadata::prepare_package(&package).await?)
                        }
                        ModuleSource::Url(url) => {
                            Some(crate::lockfile::url_source(root, url.as_str(), frozen).await?)
                        }
                        ModuleSource::Git(_) => Some(
                            crate::lockfile::git_source(root, &definition, frozen, false).await?,
                        ),
                        ModuleSource::Path(_) => None,
                    };
                    Ok((alias.clone(), path))
                })
            },
        )
        .collect::<Vec<_>>();
    let remote = crate::dependency_cache::parallel(tasks)
        .await?
        .into_iter()
        .collect::<BTreeMap<_, _>>();
    let mut typescript = String::new();
    let mut pipeline_sources = BTreeMap::new();
    for (alias, dependency) in &manifest.dependencies {
        let definition = dependency.definition(alias)?;
        let local = LocalModule::resolve(&source.join(super::FILE), &definition)?;
        let artifact = match &local.source {
            ModuleSource::Path(_) => Box::pin(local.prepare_local(root, frozen, stack)).await?,
            ModuleSource::Git(_) => {
                let directory = remote[alias]
                    .as_ref()
                    .context("Git dependency was not prepared")?;
                let local = LocalModule::resolve(
                    &directory.join(super::FILE),
                    &crate::config::Module {
                        path: Some(".".into()),
                        git: None,
                        rev: None,
                        subdir: None,
                        ..definition
                    },
                )?;
                Box::pin(local.prepare_local(root, frozen, stack)).await?
            }
            ModuleSource::Registry(_) | ModuleSource::Url(_) => remote[alias]
                .clone()
                .context("Remote dependency was not prepared")?,
        };
        let artifact = install_artifact(source, alias, dependency, &artifact)?;
        if manifest.module.runtime == ModuleRuntime::Component {
            let bytes = std::fs::read(&artifact)?;
            let interface = composition::interface(alias, &bytes)?;
            pipeline_sources.extend(fluentci_engine::components::pipeline_bindings::sources(
                alias,
                &bytes,
                manifest.module.sdk.name(),
            )?);
            if manifest.module.sdk == crate::config::Sdk::Typescript {
                typescript.push_str(&composition::typescript(alias, &bytes)?);
            }
            prepared
                .interfaces
                .insert(alias.clone(), (artifact.clone(), interface));
        }
        prepared.artifacts.insert(alias.clone(), artifact);
    }
    let directory = source.join(".fluentci/dependencies");
    std::fs::create_dir_all(&directory)?;
    let interfaces = prepared
        .interfaces
        .values()
        .map(|(_, interface)| interface)
        .collect::<Vec<_>>();
    crate::modules::write_if_changed(
        &directory.join("interfaces.json"),
        &serde_json::to_vec_pretty(&interfaces)?,
    )?;
    let installed = source.join("fluentci_modules");
    std::fs::create_dir_all(&installed)?;
    crate::modules::write_if_changed(&installed.join("imports.d.ts"), typescript.as_bytes())?;
    if manifest.module.runtime == ModuleRuntime::Component {
        pipeline_sources.extend(crate::scaffold::pipeline_support(manifest.module.sdk)?);
        install_pipeline_sources(source, manifest.module.sdk, pipeline_sources)?;
    }
    Ok(prepared)
}

pub async fn finish(artifact: &Path, dependencies: &Prepared) -> Result<PathBuf> {
    if dependencies.artifacts.is_empty() {
        return Ok(artifact.to_owned());
    }
    let bytes = if dependencies.runtime == Some(ModuleRuntime::Component) {
        // Composition nests the original component and its custom sections.
        // Keep only the root export metadata at the new outer boundary and
        // validate it against the composed WIT before help or publishing uses it.
        let functions = crate::plugin_metadata::inspect(&std::fs::read(artifact)?, None)?;
        let composed = composition::compose(artifact, &dependencies.interfaces)?;
        crate::plugin_metadata::embed(&composed, functions)?
    } else {
        let artifacts = dependencies
            .artifacts
            .iter()
            .map(|(alias, path)| Ok((alias.clone(), std::fs::read(path)?)))
            .collect::<Result<BTreeMap<_, _>>>()?;
        module_dependencies::embed(&std::fs::read(artifact)?, &artifacts)?
    };
    let hash = sha256::digest(&bytes);
    let directory = dirs::cache_dir()
        .context("No cache directory")?
        .join("fluentci/composed");
    tokio::fs::create_dir_all(&directory).await?;
    let output = directory.join(format!("{hash}.wasm"));
    crate::modules::write_if_changed(&output, &bytes)?;
    Ok(output)
}

pub(crate) fn install_artifact(
    source: &Path,
    alias: &str,
    dependency: &super::Dependency,
    artifact: &Path,
) -> Result<PathBuf> {
    crate::config::validate_module_name(alias)?;
    let bytes = std::fs::read(artifact)?;
    let digest = sha256::digest(&bytes);
    let directory = source.join("fluentci_modules").join(alias);
    std::fs::create_dir_all(&directory)?;
    let artifact = directory.join(format!("{digest}.wasm"));
    crate::modules::write_if_changed(&artifact, &bytes)?;
    crate::modules::write_if_changed(
        &directory.join("module.json"),
        &serde_json::to_vec_pretty(
            &serde_json::json!({"source":dependency,"artifact":format!("{digest}.wasm"),"sha256":digest}),
        )?,
    )?;
    super::ignore_install_directory(source)?;
    Ok(artifact)
}

fn is_javascript_binding(path: &str) -> bool {
    matches!(
        Path::new(path).extension().and_then(|ext| ext.to_str()),
        Some("ts" | "mts" | "cts" | "js" | "mjs" | "cjs")
    )
}

/// Module specifier for `target` relative to `from_dir`, both relative to the
/// module source root. Always POSIX separators so the result is a valid
/// JavaScript specifier on every platform.
fn relative_module_specifier(from_dir: &Path, target: &Path) -> String {
    let normal = |path: &Path| {
        path.components()
            .filter_map(|component| match component {
                std::path::Component::Normal(part) => Some(part.to_string_lossy().into_owned()),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    let from = normal(from_dir);
    let target = normal(target);
    let common = from
        .iter()
        .zip(&target)
        .take_while(|(left, right)| left == right)
        .count();
    let mut parts = vec!["..".to_string(); from.len() - common];
    parts.extend(target[common..].iter().cloned());
    if parts.first().is_some_and(|part| part != "..") {
        parts.insert(0, ".".to_string());
    }
    parts.join("/")
}

fn install_pipeline_sources(
    source: &Path,
    sdk: Sdk,
    files: BTreeMap<String, String>,
) -> Result<()> {
    let inventory = source.join(".fluentci/dependencies/pipeline-files.json");
    let previous: BTreeMap<String, String> = if inventory.exists() {
        serde_json::from_slice(&std::fs::read(&inventory)?)?
    } else {
        BTreeMap::new()
    };
    let raw_files = files.clone();
    let mut files = files;
    // TypeScript consumes bindings in place. Other compilers may move their
    // JS or inline imports into consumers. The component bundler resolves the
    // virtual runtime module from any emitted location.
    if sdk == Sdk::Typescript {
        for (path, content) in &mut files {
            if is_javascript_binding(path) {
                let runtime = relative_module_specifier(
                    Path::new(path).parent().unwrap_or_else(|| Path::new("")),
                    Path::new(".sdk/inspection/composition-runtime.mjs"),
                );
                let runtime = serde_json::to_string(&runtime)?;
                *content = content
                    .replace("'fluentci:pipeline'", &runtime)
                    .replace("\"fluentci:pipeline\"", &runtime);
            }
        }
    }
    for path in previous.keys().chain(files.keys()) {
        ensure!(
            !Path::new(path).is_absolute()
                && !Path::new(path)
                    .components()
                    .any(|part| matches!(part, std::path::Component::ParentDir)),
            "Unsafe generated pipeline path"
        );
        let destination = source.join(path);
        if destination.exists() {
            let bytes = std::fs::read(&destination)?;
            let unchanged = previous
                .get(path)
                .is_some_and(|digest| *digest == sha256::digest(&bytes));
            let identical = files
                .get(path)
                .is_some_and(|content| content.as_bytes() == bytes)
                || raw_files
                    .get(path)
                    .is_some_and(|content| content.as_bytes() == bytes);
            let known_previous_sdk = [
                (
                    ".sdk/inspection/index.mjs",
                    "17612d72de15614f9e8a9d3fda666d427ec981b41f2b3c553225688d8be68e2a",
                ),
                (
                    ".sdk/clojurescript/src/fluentci/flow.cljs",
                    "8dfc68d1b7bf76b52bf4c0089604dda39f5d5d444026f3a59504df4df78b08fa",
                ),
                (
                    ".sdk/elixir/lib/fluentci/plugin/codegen.ex",
                    "34b7b44002d8afa266282cbc81450818860145dfafa30fd4a37e2c0b9f03e037",
                ),
                (
                    ".sdk/elixir/lib/mix/tasks/fluentci.plugin.build.ex",
                    "627ffe7e112e2ac84a1bb4162f629e172cc7157a4353f8fb734b5d68207cbbe2",
                ),
            ]
            .iter()
            .any(|(name, digest)| path == name && sha256::digest(&bytes) == *digest);
            ensure!(
                unchanged || identical || known_previous_sdk,
                "Refusing to replace edited or unowned pipeline binding: {}",
                destination.display()
            );
        }
    }
    let mut next = BTreeMap::new();
    for (path, content) in &files {
        let destination = source.join(path);
        if let Some(parent) = destination.parent() {
            std::fs::create_dir_all(parent)?;
        }
        crate::modules::write_if_changed(&destination, content.as_bytes())?;
        next.insert(path.clone(), sha256::digest(content.as_bytes()));
    }
    for path in previous.keys().filter(|path| !next.contains_key(*path)) {
        let file = source.join(path);
        if file.exists() {
            std::fs::remove_file(file)?;
        }
    }
    crate::modules::write_if_changed(&inventory, &serde_json::to_vec_pretty(&next)?)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relative_specifiers() {
        let target = Path::new(".sdk/inspection/composition-runtime.mjs");
        assert_eq!(
            relative_module_specifier(Path::new(".sdk/typescript/src"), target),
            "../../inspection/composition-runtime.mjs"
        );
        assert_eq!(
            relative_module_specifier(Path::new("fluentci_modules"), target),
            "../.sdk/inspection/composition-runtime.mjs"
        );
        assert_eq!(
            relative_module_specifier(Path::new("fluentci_modules/foo"), target),
            "../../.sdk/inspection/composition-runtime.mjs"
        );
        assert_eq!(
            relative_module_specifier(Path::new(".sdk/inspection"), target),
            "./composition-runtime.mjs"
        );
        assert_eq!(
            relative_module_specifier(Path::new(""), target),
            "./.sdk/inspection/composition-runtime.mjs"
        );
    }

    #[test]
    fn javascript_binding_extensions() {
        assert!(is_javascript_binding(".sdk/typescript/src/flow.ts"));
        assert!(is_javascript_binding("fluentci_modules/foo/bindings.mjs"));
        assert!(!is_javascript_binding("src/Flow.res"));
        assert!(!is_javascript_binding("src/fluentci/flow.cljs"));
        assert!(!is_javascript_binding("src/fluentci/flow.py"));
    }

    #[test]
    fn install_uses_relative_specifier_for_javascript_bindings() -> Result<()> {
        let source = tempfile::tempdir()?;
        let mut files = BTreeMap::new();
        files.insert(
            ".sdk/typescript/src/flow.ts".to_string(),
            "export {} from 'fluentci:pipeline';".to_string(),
        );
        install_pipeline_sources(source.path(), Sdk::Typescript, files.clone())?;
        let ts = std::fs::read_to_string(source.path().join(".sdk/typescript/src/flow.ts"))?;
        assert!(
            ts.contains("\"../../inspection/composition-runtime.mjs\""),
            "{ts}"
        );
        install_pipeline_sources(source.path(), Sdk::Typescript, files)?;
        Ok(())
    }

    #[test]
    fn reinstall_upgrades_recorded_absolute_binding_after_checkout_moves() -> Result<()> {
        let checkout = tempfile::tempdir()?;
        let path = ".sdk/rescript/src/Flow.res";
        let previous = r#"@module("/old/checkout/.sdk/inspection/composition-runtime.mjs")"#;
        let source = checkout.path();
        let inventory = source.join(".fluentci/dependencies/pipeline-files.json");
        std::fs::create_dir_all(source.join(".sdk/rescript/src"))?;
        std::fs::create_dir_all(source.join(".fluentci/dependencies"))?;
        std::fs::write(source.join(path), previous)?;
        std::fs::write(
            inventory,
            serde_json::to_vec(&BTreeMap::from([(path, sha256::digest(previous))]))?,
        )?;
        let files = crate::scaffold::pipeline_support(Sdk::Rescript)?;
        install_pipeline_sources(source, Sdk::Rescript, files.clone())?;
        assert_eq!(std::fs::read_to_string(source.join(path))?, files[path]);
        install_pipeline_sources(source, Sdk::Rescript, files.clone())?;
        std::fs::write(source.join(path), "// local edit")?;
        assert!(install_pipeline_sources(source, Sdk::Rescript, files).is_err());
        assert_eq!(std::fs::read_to_string(source.join(path))?, "// local edit");
        Ok(())
    }

    #[test]
    fn compiled_bindings_keep_the_bundler_runtime_import() -> Result<()> {
        for (sdk, path) in [
            (Sdk::Gleam, "src/flow_ffi.mjs"),
            (Sdk::Purescript, "src/FluentCI/Flow.js"),
            (Sdk::Rescript, "src/Flow.res"),
            (Sdk::Clojurescript, "src/fluentci/flow.cljs"),
        ] {
            let source = tempfile::tempdir()?;
            let files = crate::scaffold::pipeline_support(sdk)?;
            let path = format!(".sdk/{}/{path}", sdk.name());
            let expected = files[&path].clone();
            assert!(expected.contains("fluentci:pipeline"));
            install_pipeline_sources(source.path(), sdk, files)?;
            assert_eq!(std::fs::read_to_string(source.path().join(path))?, expected);
        }
        Ok(())
    }
}

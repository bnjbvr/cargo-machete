mod discover_manifest;
mod metadata_cache;
mod printers;
mod search_unused;

use crate::discover_manifest::{
    CollectPathOptions, ResolveSkipPaths, collect_paths, resolve_skip_paths,
};
use crate::metadata_cache::MetadataCache;
use crate::printers::json::JsonPrinter;
use crate::printers::stdout::StdoutPrinter;
use crate::printers::{AnalyzedPaths, Printer};
use crate::search_unused::{DepKind, UnusedDep, find_unused};
use anyhow::{Context, bail};
use rayon::prelude::*;
use std::env::current_dir;
use std::str::FromStr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::{fs, path::PathBuf};
use toml_edit::{KeyMut, TableLike};

/// Use jemalloc on 64-bit musl since musl's default allocator is very slow when used from multiple
/// threads (e.g. when using rayon).
///
/// See https://github.com/BurntSushi/ripgrep/issues/1268#issuecomment-486432534
#[cfg(all(target_env = "musl", target_pointer_width = "64"))]
#[global_allocator]
static ALLOC: tikv_jemallocator::Jemalloc = tikv_jemallocator::Jemalloc;

#[derive(argh::FromArgs)]
#[argh(description = r#"
cargo-machete: Helps find unused dependencies in a fast yet imprecise way.

Exit code:
    0:  when no unused dependencies are found
    1:  when at least one unused (non-ignored) dependency is found
    2:  on error
"#)]
struct MacheteArgs {
    /// uses cargo-metadata to figure out the dependencies' names. May be useful if some
    /// dependencies are renamed from their own Cargo.toml file (e.g. xml-rs which gets renamed
    /// xml). Try it if you get false positives!
    #[argh(switch)]
    with_metadata: bool,

    /// when used with `--with-metadata`, fail if a Cargo.lock file is missing or outdated, instead of
    /// modifying it.
    #[argh(switch)]
    locked: bool,

    /// don't analyze anything contained in *any* target/ directories encountered.
    ///
    /// Equivalent to `--skip-patterns target`.
    #[argh(switch)]
    skip_target_dir: bool,

    /// don't analyze anything under directories which paths *end* with the passed path component. For
    /// instance, passing "target" will ignore any found paths called "target", but not a path
    /// called e.g. "suffix-target".
    ///
    /// Absolute or relative paths are ignored here; use `--skip` for these instead instead.
    ///
    /// May be passed multiple times.
    #[argh(option)]
    skip_patterns: Vec<PathBuf>,

    /// don't analyze anything under the directories specified by this path.
    ///
    /// As opposed to `--skip-patterns`, this skips the exact directories specified with this flag.
    ///
    /// Relative paths are resolved against the current directory. A path without a prefix will be considered relative to the working directory, as if starting with `./`.
    ///
    /// May be passed multiple times.
    #[argh(option)]
    skip: Vec<PathBuf>,

    /// rewrite the Cargo.toml files to automatically remove unused dependencies.
    /// Note: all dependencies flagged by cargo-machete will be removed, including false positives.
    #[argh(switch)]
    fix: bool,

    /// also search in ignored files (.gitignore, .ignore, etc.) when searching for files.
    #[argh(switch)]
    no_ignore: bool,

    /// print version.
    #[argh(switch)]
    version: bool,

    /// suppress progress and informational output (inactive when --json is passed).
    #[argh(switch, short = 'q')]
    quiet: bool,

    /// output results as JSON for tooling integration.
    #[argh(switch)]
    json: bool,

    /// paths to directories that must be scanned.
    #[argh(positional, greedy)]
    paths: Vec<PathBuf>,
}

/// Return true if this is run as `cargo machete`, false otherwise (`cargo-machete`, `cargo run -- ...`)
fn running_as_cargo_cmd() -> bool {
    // If run under Cargo in general, a `CARGO` environment variable is set.
    //
    // But this is also set when running with `cargo run`, which we don't want to break! In that
    // latter case, another set of cargo variables are defined, which aren't defined when just
    // running as `cargo machete`. Picked `CARGO_PKG_NAME` as one of those variables.
    //
    // So we're running under cargo if `CARGO` is defined, but not `CARGO_PKG_NAME`.
    std::env::var("CARGO").is_ok() && std::env::var("CARGO_PKG_NAME").is_err()
}

/// Runs `cargo-machete`.
/// Returns Ok with a bool whether any unused dependencies were found, or Err on errors.
fn run_machete() -> anyhow::Result<bool> {
    pretty_env_logger::init();

    let mut args: MacheteArgs = if running_as_cargo_cmd() {
        argh::cargo_from_env()
    } else {
        argh::from_env()
    };

    let printer: Box<dyn Printer> = if args.json {
        Box::new(JsonPrinter)
    } else {
        Box::new(StdoutPrinter {
            quiet: args.quiet,
            with_metadata: args.with_metadata,
        })
    };

    if args.version {
        printer.print_version(env!("CARGO_PKG_VERSION"))?;
        std::process::exit(0);
    }

    if args.paths.is_empty() {
        printer.print_paths(AnalyzedPaths::CurrentDir);
    } else {
        printer.print_paths(AnalyzedPaths::Paths(&args.paths));
    }

    if args.paths.is_empty() {
        args.paths.push(PathBuf::from("."));
    }

    resolve_skip_paths(
        &current_dir().context("couldn't read the current directory")?,
        ResolveSkipPaths {
            skip_target_dir: args.skip_target_dir,
            skip_patterns: &mut args.skip_patterns,
            skip: &mut args.skip,
        },
    )?;

    // Shared across all the analyzed paths, so each workspace is resolved by cargo only once.
    let metadata_cache = MetadataCache::new(args.locked);
    let metadata_cache = args.with_metadata.then_some(&metadata_cache);

    let mut has_unused_dependencies = false;
    let has_analysis_errors = AtomicBool::new(false);

    // Be resilient in case we can't collect some paths due to errors: don't abort execution, so we
    // can run analysis for paths which didn't cause errors.
    let mut path_collection_errors = Vec::new();

    for path in args.paths {
        let manifest_path_entries = match collect_paths(
            &path,
            CollectPathOptions {
                exact_skip_paths: args.skip.clone(),
                skip_patterns: args.skip_patterns.clone(),
                respect_ignore_files: !args.no_ignore,
                override_respect_git_ignore: None,
            },
        ) {
            Ok(entries) => entries,
            Err(err) => {
                path_collection_errors.push(err);
                continue;
            }
        };

        // Run analysis in parallel. This will spawn new rayon tasks when dependencies are effectively
        // used by any Rust crate.
        let results = manifest_path_entries
            .par_iter()
            .filter_map(
                |manifest_path| match find_unused(manifest_path, metadata_cache) {
                    Ok(Some(analysis)) => {
                        if analysis.unused.is_empty() {
                            None
                        } else {
                            Some((analysis, manifest_path))
                        }
                    }

                    Ok(None) => {
                        log::info!(
                            "{} is a virtual manifest for a workspace",
                            manifest_path.to_string_lossy()
                        );
                        None
                    }

                    Err(err) => {
                        eprintln!("error when handling {}: {:#}", manifest_path.display(), err);
                        has_analysis_errors.store(true, Ordering::Relaxed);
                        None
                    }
                },
            )
            .collect::<Vec<_>>();

        has_unused_dependencies = has_unused_dependencies || !results.is_empty();

        // Display all the results.
        printer.print_results(&path, &results)?;

        if args.fix {
            for (analysis, path) in &results {
                let fixed = remove_dependencies(&fs::read_to_string(path)?, &analysis.unused)?;
                fs::write(path, fixed).expect("Cargo.toml write error");
            }
        }
    }

    printer.print_tail(has_unused_dependencies);

    // Report errors, if some happened during path collections.
    if !path_collection_errors.is_empty() {
        anyhow::bail!(
            "Errors when walking over directories:\n{}",
            path_collection_errors
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join("\n")
        );
    }

    if has_analysis_errors.into_inner() {
        bail!("some crates couldn't be analyzed");
    }

    Ok(has_unused_dependencies)
}

/// Returns dependency tables from top level and target sources.
fn get_dependency_tables(
    kv_iter: toml_edit::IterMut<'_>,
    top_level: bool,
) -> anyhow::Result<Vec<(KeyMut<'_>, &mut dyn TableLike)>> {
    let mut matched_tables = Vec::new();
    for (k, v) in kv_iter {
        match k.get() {
            "dependencies" | "build-dependencies" | "dev-dependencies" => {
                let table = v.as_table_like_mut().context(k.to_string())?;
                matched_tables.push((k, table));
            }
            // Handle dependency tables for a specific target, whether it is selected with a
            // `cfg(...)` expression or named by its target triple.
            // ex: `target.'cfg(unix)'.dependencies`
            // ex: `target.x86_64-unknown-linux-gnu.dependencies`
            "target" if top_level => {
                let target_table = v.as_table_like_mut().context("target")?;
                for (_, triple_table) in target_table.iter_mut() {
                    if let Some(t) = triple_table.as_table_like_mut() {
                        let mut triple_deps = get_dependency_tables(t.iter_mut(), false)?;
                        matched_tables.append(&mut triple_deps);
                    }
                }
            }
            _ => {}
        }
    }
    Ok(matched_tables)
}

fn remove_dependencies(manifest: &str, dependency_list: &[UnusedDep]) -> anyhow::Result<String> {
    let mut manifest = toml_edit::DocumentMut::from_str(manifest)?;

    let mut matched_tables = get_dependency_tables(manifest.iter_mut(), true)?;

    let table_kind = |name: &KeyMut<'_>| match name.get() {
        "build-dependencies" => DepKind::Build,
        _ => DepKind::Normal,
    };

    for UnusedDep { name: dep, kind } in dependency_list {
        let mut removed_one = false;
        for (name, table) in &mut matched_tables {
            if table_kind(name) != *kind {
                continue;
            }
            if table.remove(dep).is_some() {
                removed_one = true;
                log::debug!("removed {name}.{dep}");
            } else {
                log::trace!("no match for {name}.{dep}");
            }
        }
        if !removed_one {
            let tables = matched_tables
                .iter()
                .filter(|(name, _)| table_kind(name) == *kind)
                .map(|(k, _)| k.to_string())
                .collect::<Vec<String>>()
                .join(", ");
            bail!("{dep} not found in tables:\n\t{tables}");
        }
    }

    let serialized = manifest.to_string();
    Ok(serialized)
}

fn main() {
    let exit_code = match run_machete() {
        Ok(false) => 0,
        Ok(true) => 1,
        Err(err) => {
            eprintln!("Error: {err}");
            2
        }
    };

    std::process::exit(exit_code);
}

#[cfg(test)]
const TOP_LEVEL: &str = concat!(env!("CARGO_MANIFEST_DIR"));

#[test]
fn test_remove_dependencies() {
    let manifest = PathBuf::from(TOP_LEVEL).join("./integration-tests/multi-key-dep/Cargo.toml");
    let stripped_manifest = remove_dependencies(
        &std::fs::read_to_string(manifest).unwrap(),
        &[
            UnusedDep {
                name: "cc".to_string(),
                kind: DepKind::Normal,
            },
            UnusedDep {
                name: "log-once".to_string(),
                kind: DepKind::Normal,
            },
            UnusedDep {
                name: "rand".to_string(),
                kind: DepKind::Build,
            },
        ],
    )
    .unwrap();
    assert_eq!(
        stripped_manifest,
        r#"[package]
name = "multi-key-dep"
version = "0.1.0"
edition = "2021"

[dependencies]
log = "0.4.14"

[target.'cfg(unix)'.dependencies]

[dev-dependencies]

[build-dependencies]
"#
    );
}

// Extract keys from the given toml array.
#[cfg(test)]
fn toml_array_keys(table: &toml_edit::Item) -> Vec<&str> {
    table
        .as_table()
        .unwrap()
        .iter()
        .map(|(key, _)| key)
        .collect()
}

#[test]
fn test_remove_dependencies_only_from_matching_tables() {
    let manifest =
        PathBuf::from(TOP_LEVEL).join("./integration-tests/build-and-normal-dep/Cargo.toml");
    let unused = |name: &str, kind| UnusedDep {
        name: name.to_string(),
        kind,
    };

    // `cfg-if` is listed twice, once per kind: removing it from the first kind of tables must
    // not make the second removal fail.
    let stripped_manifest = remove_dependencies(
        &std::fs::read_to_string(manifest).unwrap(),
        &[
            unused("cfg-if", DepKind::Normal),
            unused("rand", DepKind::Normal),
            unused("cfg-if", DepKind::Build),
            unused("log", DepKind::Build),
        ],
    )
    .unwrap();

    let stripped_manifest = toml_edit::DocumentMut::from_str(&stripped_manifest).unwrap();
    assert_eq!(toml_array_keys(&stripped_manifest["dependencies"]), ["log"]);
    assert_eq!(
        toml_array_keys(&stripped_manifest["build-dependencies"]),
        ["rand"]
    );
}

#[test]
fn test_remove_dependencies_from_target_specific_build_tables() {
    let manifest = r#"
[dependencies]
log = "0.4.14"

[target.'cfg(unix)'.dependencies]
log = "0.4.14"

[target.'cfg(unix)'.build-dependencies]
log = "0.4.14"
rand = "0.8.5"
"#;

    let stripped_manifest = remove_dependencies(
        manifest,
        &[UnusedDep {
            name: "log".to_string(),
            kind: DepKind::Build,
        }],
    )
    .unwrap();

    let stripped_manifest = toml_edit::DocumentMut::from_str(&stripped_manifest).unwrap();
    let unix = &stripped_manifest["target"]["cfg(unix)"];
    assert_eq!(toml_array_keys(&stripped_manifest["dependencies"]), ["log"]);
    assert_eq!(toml_array_keys(&unix["dependencies"]), ["log"]);
    assert_eq!(toml_array_keys(&unix["build-dependencies"]), ["rand"]);
}

#[test]
fn test_remove_dependencies_from_target_triple_tables() {
    // Dependencies can be declared for a target named by its triple, not only through a
    // `cfg(...)` expression: `--fix` must be able to remove those too.
    let manifest = r#"
[dependencies]
log = "0.4.14"

[target.x86_64-unknown-linux-gnu.dependencies]
log = "0.4.14"
rand = "0.8.5"

[target.x86_64-unknown-linux-gnu.build-dependencies]
log = "0.4.14"
rand = "0.8.5"

[target.x86_64-unknown-linux-gnu.dev-dependencies]
log = "0.4.14"
rand = "0.8.5"
"#;

    let stripped_manifest = remove_dependencies(
        manifest,
        &[
            UnusedDep {
                name: "log".to_string(),
                kind: DepKind::Normal,
            },
            UnusedDep {
                name: "rand".to_string(),
                kind: DepKind::Build,
            },
        ],
    )
    .unwrap();

    let stripped_manifest = toml_edit::DocumentMut::from_str(&stripped_manifest).unwrap();
    let target = &stripped_manifest["target"]["x86_64-unknown-linux-gnu"];
    assert!(toml_array_keys(&stripped_manifest["dependencies"]).is_empty());
    assert_eq!(toml_array_keys(&target["dependencies"]), ["rand"]);
    assert_eq!(toml_array_keys(&target["build-dependencies"]), ["log"]);
    assert_eq!(toml_array_keys(&target["dev-dependencies"]), ["rand"]);
}
